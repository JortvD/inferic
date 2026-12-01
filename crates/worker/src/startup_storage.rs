use crate::docker::EngineDocker;
use anyhow::{Context, Result, ensure};
use inferic_artifacts::Artifact;
use std::path::Path;
use tokio::{fs, process::Command};

const MIB: u64 = 1024 * 1024;
const HEADROOM: u64 = 32 * 1024 * MIB;
const MODEL_PADDING: u64 = 64 * MIB;
const DOCKER_PADDING: u64 = 512 * MIB;
// Recompressing the image reduces transfer bytes but leaves its snapshots unchanged.
const DOCKER_SNAPSHOT_BUDGET: u64 = 30 * 1024 * MIB;

#[derive(Debug, PartialEq, Eq)]
struct Budget {
    model: Option<u64>,
    layers: Option<u64>,
}

impl Budget {
    fn plan(available: u64, model_bytes: u64, image_bytes: u64) -> Self {
        let usable = available.saturating_sub(HEADROOM);
        let model = model_bytes
            .checked_add(MODEL_PADDING)
            .filter(|size| *size <= usable);
        let remainder = usable.saturating_sub(model.unwrap_or_default());
        // Docker can hold both compressed downloads and unpacked layers during a pull.
        let layers = image_bytes
            .checked_add(DOCKER_SNAPSHOT_BUDGET)
            .and_then(|bytes| bytes.checked_add(DOCKER_PADDING))
            .filter(|minimum| *minimum <= remainder)
            .map(|_| remainder);
        Self { model, layers }
    }
}

pub struct StartupStorage {
    pub model_in_ram: bool,
    pub layer_budget: Option<u64>,
    pub detail: String,
}

impl StartupStorage {
    pub async fn prepare(root: &Path, model_bytes: u64, image_bytes: u64) -> Self {
        let available = fs::read_to_string("/proc/meminfo")
            .await
            .ok()
            .as_deref()
            .and_then(memory_available);
        let budget = Budget::plan(available.unwrap_or_default(), model_bytes, image_bytes);
        let model_required = model_bytes.saturating_add(MODEL_PADDING);
        let layers_required = image_bytes
            .saturating_add(DOCKER_SNAPSHOT_BUDGET)
            .saturating_add(DOCKER_PADDING);
        tracing::info!(
            mem_available_bytes = ?available,
            headroom_bytes = HEADROOM,
            model_bytes,
            image_bytes,
            model_tmpfs_required_bytes = model_required,
            docker_tmpfs_required_bytes = layers_required,
            model_tmpfs_budget_bytes = ?budget.model,
            docker_tmpfs_budget_bytes = ?budget.layers,
            "planned worker startup storage"
        );
        let (model_in_ram, model_detail) = match budget.model {
            Some(size) => match mount_tmpfs(&root.join("model"), size, false).await {
                Ok(()) => (true, "Model weights will use RAM.".to_owned()),
                Err(error) => {
                    tracing::warn!(%error, "model tmpfs unavailable");
                    (false, format!("Model weights will use the boot disk because the tmpfs mount failed. {error:#}"))
                }
            },
            None if available.is_none() => (false, "Model weights will use the boot disk because MemAvailable could not be read.".into()),
            None => (false, "Model weights will use the boot disk because the RAM budget cannot fit the model plus headroom.".into()),
        };
        let available = available.map_or_else(|| "unavailable".into(), gib);
        let docker_budget = budget.layers.map_or_else(|| "ineligible".into(), gib);
        let detail = format!(
            "{model_detail} MemAvailable {available}.\nReserved headroom {} · Model tmpfs requires {}\nPinned image transfer estimate {} · Docker tmpfs requires at least {} after the model reservation · Docker tmpfs budget {docker_budget}",
            gib(HEADROOM),
            gib(model_required),
            gib(image_bytes),
            gib(layers_required),
        );
        Self {
            model_in_ram,
            layer_budget: budget.layers,
            detail,
        }
    }
}

pub fn gib(bytes: u64) -> String {
    format!("{:.2} GiB", bytes as f64 / (1024 * MIB) as f64)
}

pub(crate) fn memory_available(meminfo: &str) -> Option<u64> {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

pub async fn mount_tmpfs(directory: &Path, size: u64, executable: bool) -> Result<()> {
    fs::create_dir_all(directory).await?;
    let mut options = format!("size={size},mode=0755,nosuid,nodev");
    if !executable {
        options.push_str(",noexec");
    }
    let output = Command::new("mount")
        .kill_on_drop(true)
        .args(["-t", "tmpfs", "-o", &options, "tmpfs"])
        .arg(directory)
        .output()
        .await?;
    ensure!(
        output.status.success(),
        "mount tmpfs at {}: {}",
        directory.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

pub async fn unmount(directory: &Path) -> Result<()> {
    let status = Command::new("umount")
        .kill_on_drop(true)
        .arg(directory)
        .status()
        .await?;
    ensure!(
        status.success(),
        "unmount {} exited with {status}",
        directory.display()
    );
    Ok(())
}

pub async fn reclaim_weights(
    docker: &EngineDocker,
    container: &str,
    root: &Path,
    files: &[&Artifact],
) -> Result<u64> {
    let processes = docker.output(["top", container, "-eo", "pid"]).await?;
    let mut lines = processes.lines();
    ensure!(
        lines.next().is_some_and(|line| line.trim() == "PID"),
        "unexpected Docker process list"
    );
    let mut pids = lines.map(|line| line.trim().parse::<u32>()).peekable();
    ensure!(pids.peek().is_some(), "no container processes to inspect");
    for pid in pids {
        let pid = pid.context("invalid Docker process ID")?;
        let process = Path::new("/proc").join(pid.to_string());
        let maps = fs::read_to_string(process.join("maps")).await?;
        ensure!(
            !maps.contains(".safetensors"),
            "vLLM still maps checkpoint shards"
        );
        let mut files = fs::read_dir(process.join("fd")).await?;
        while let Some(file) = files.next_entry().await? {
            let target = match fs::read_link(file.path()).await {
                Ok(target) => target,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            ensure!(
                !target.to_string_lossy().contains(".safetensors"),
                "vLLM still has checkpoint shards open"
            );
        }
    }

    let mut reclaimed = 0;
    for artifact in files.iter().filter(|file| is_weight_shard(&file.path)) {
        let path = root.join(&artifact.path);
        match fs::remove_file(&path).await {
            Ok(()) => reclaimed += artifact.bytes,
            Err(error) => {
                tracing::warn!(file = %artifact.path, %error, "could not reclaim checkpoint file")
            }
        }
    }
    Ok(reclaimed)
}

fn is_weight_shard(path: &str) -> bool {
    path.starts_with("model/") && path.ends_with(".safetensors")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmpfs_budget_prioritizes_weights_and_bounds_combined_ram_use() {
        let gib = 1024 * MIB;
        let budget = Budget::plan(128 * gib, 29 * gib, 10 * gib);
        assert_eq!(
            budget.model.unwrap() + budget.layers.unwrap() + HEADROOM,
            128 * gib
        );
        let small = Budget::plan(64 * gib, 29 * gib, 10 * gib);
        assert!(small.model.is_some());
        assert!(small.layers.is_none());
        assert!(Budget::plan(60 * gib, 29 * gib, 10 * gib).model.is_none());
        assert_eq!(
            memory_available("MemAvailable: 70000000 kB"),
            Some(70_000_000 * 1024)
        );
    }

    #[test]
    fn cleanup_only_selects_model_checkpoint_shards() {
        assert!(is_weight_shard("model/model-00001-of-00002.safetensors"));
        assert!(!is_weight_shard("model/model.safetensors.index.json"));
        assert!(!is_weight_shard("model/tokenizer.json"));
        assert!(!is_weight_shard("runtime.safetensors"));
    }
}
