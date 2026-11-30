use crate::checkpoint::Storage;
use anyhow::{Result, ensure};
use futures::{StreamExt, stream};
use inferic_protocol::{GpuCheckpoint, GpuFile, Transfer, WORKER_MESSAGE_LIMIT};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    fs,
    time::{Instant, sleep, timeout_at},
};
use uuid::Uuid;

const CONNECTOR: &str = include_str!("../inferic_kv.py");
pub const MOUNT: &str = "/inferic-kv";
pub const TRANSFER: &str = r#"{"kv_connector":"InfericOffloadingConnector","kv_connector_module_path":"inferic_kv","kv_role":"kv_both","kv_connector_extra_config":{"spec_name":"TieringOffloadingSpec","cpu_bytes_to_use":2147483648,"offload_prompt_only":false,"secondary_tiers":[{"type":"fs","root_dir":"/inferic-kv/blocks"}]}}"#;

pub async fn prepare(root: &Path) -> Result<PathBuf> {
    let root = root.join("handoff-kv");
    fs::create_dir_all(root.join("blocks")).await?;
    fs::write(root.join("inferic_kv.py"), CONNECTOR).await?;
    Ok(root)
}

pub async fn export(
    root: &Path,
    storage: &Storage,
    deadline: Instant,
    mut progress: impl FnMut(Transfer),
) -> Result<Option<GpuCheckpoint>> {
    fs::write(root.join("export"), []).await?;
    let blocks = root.join("blocks");
    let mut files = HashMap::new();
    let mut uploaded = 0;
    let mut last = Instant::now();
    // The filesystem tier publishes each block by renaming its completed file.
    while Instant::now() < deadline {
        let pending = match timeout_at(deadline, scan(&blocks)).await {
            Ok(result) => result?,
            Err(_) => break,
        };
        let pending: Vec<_> = pending
            .into_iter()
            .filter(|(path, _)| !files.contains_key(path))
            .collect();
        let mut saved = Vec::new();
        {
            let copies = stream::iter(pending)
                .map(|(path, source)| async move {
                    let bytes = fs::read(source).await?;
                    ensure!(bytes.len() <= WORKER_MESSAGE_LIMIT, "oversized cache block");
                    let object = storage.put_bytes(storage.attempt, bytes.into()).await?;
                    Ok::<_, anyhow::Error>(GpuFile { path, object })
                })
                .buffer_unordered(12);
            tokio::pin!(copies);
            while let Ok(Some(result)) = timeout_at(deadline, copies.next()).await {
                match result {
                    Ok(file) => {
                        uploaded += file.object.bytes as u64;
                        saved.push(file);
                        if last.elapsed() >= Duration::from_secs(2) {
                            progress(Transfer {
                                bytes: uploaded,
                                total_bytes: 0,
                                files: files.len() + saved.len(),
                                total_files: 0,
                            });
                            last = Instant::now();
                        }
                    }
                    Err(error) => tracing::debug!(%error, "cache block export failed"),
                }
            }
        }
        for file in saved {
            files.insert(file.path.clone(), file);
        }
        if Instant::now() < deadline {
            sleep(Duration::from_millis(100)).await;
        }
    }
    let files: Vec<_> = files.into_values().collect();
    let groups: HashSet<_> = files
        .iter()
        .filter_map(|file| {
            file.path
                .split('/')
                .nth(2)?
                .split_once("_g")
                .map(|(_, group)| group)
        })
        .collect();
    Ok((groups.len() >= 2).then_some(GpuCheckpoint {
        worker: storage.attempt,
        files,
    }))
}

pub async fn import(
    root: &Path,
    storage: &Storage,
    request: Uuid,
    checkpoint: &GpuCheckpoint,
    mut progress: impl FnMut(Transfer),
) -> Result<Transfer> {
    let blocks = root.join("blocks");
    let mut compatible = HashSet::new();
    let mut entries = fs::read_dir(&blocks).await?;
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().join("config.json").is_file() {
            compatible.insert(entry.file_name().to_string_lossy().into_owned());
        }
    }
    let allowed = checkpoint
        .files
        .iter()
        .filter(|file| {
            file.path
                .split('/')
                .next()
                .and_then(|rank| rank.rsplit_once("_r"))
                .is_some_and(|(config, _)| compatible.contains(config))
        })
        .cloned()
        .collect::<Vec<_>>();
    ensure!(
        !allowed.is_empty(),
        "cache layout does not match the replacement"
    );
    let mut transfer = Transfer {
        bytes: 0,
        total_bytes: allowed.iter().map(|file| file.object.bytes as u64).sum(),
        files: 0,
        total_files: allowed.len(),
    };
    let mut last = Instant::now();
    progress(transfer);
    let mut copies = stream::iter(allowed)
        .map(|file| {
            let blocks = blocks.clone();
            async move {
                ensure!(valid_path(&file.path), "invalid cache block path");
                let destination = blocks.join(&file.path);
                if let Ok(metadata) = fs::metadata(&destination).await
                    && metadata.len() == file.object.bytes as u64
                {
                    return Ok(file.object.bytes);
                }
                let parent = destination.parent().unwrap();
                fs::create_dir_all(parent).await?;
                let bytes = storage.get_bytes(request, &file.object).await?;
                let temporary = parent.join(format!(".{}.tmp", Uuid::new_v4()));
                fs::write(&temporary, bytes).await?;
                fs::rename(&temporary, &destination).await?;
                Ok::<_, anyhow::Error>(file.object.bytes)
            }
        })
        .buffer_unordered(12);
    while let Some(result) = copies.next().await {
        transfer.bytes += result? as u64;
        transfer.files += 1;
        if last.elapsed() >= Duration::from_secs(2) {
            progress(transfer);
            last = Instant::now();
        }
    }
    Ok(transfer)
}

async fn scan(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut directories = vec![root.to_owned()];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        let mut entries = fs::read_dir(directory).await?;
        while let Some(entry) = entries.next_entry().await? {
            let kind = entry.file_type().await?;
            let path = entry.path();
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file()
                && let Ok(relative) = path.strip_prefix(root)
                && let Some(relative) = relative.to_str()
                && valid_path(relative)
            {
                files.push((relative.to_owned(), path));
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

fn valid_path(path: &str) -> bool {
    path.ends_with(".bin")
        && path.split('/').count() == 4
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte))
        })
}
