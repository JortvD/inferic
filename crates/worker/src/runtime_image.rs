use crate::{
    docker::{EngineDocker, path},
    telemetry::{Phase, transfer},
};
use anyhow::{Context, Result, ensure};
use inferic_protocol::Report;
use std::{collections::HashMap, path::Path, process::Stdio, time::Duration};
use tokio::{
    fs,
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::mpsc,
};

const RUST_FRONTEND: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vllm-rs"));
pub(crate) const RUST_FRONTEND_MOUNT: &str = "/inferic-vllm-rs";

const PATCHES: &[(&str, &str)] = &[
    (
        "vllm-checkpoints.patch",
        include_str!("../vllm-checkpoints.patch"),
    ),
    (
        "vllm-messages.patch",
        include_str!("../vllm-messages.patch"),
    ),
    (
        "vllm-sessions.patch",
        include_str!("../vllm-sessions.patch"),
    ),
    ("vllm-startup.patch", include_str!("../vllm-startup.patch")),
];

pub(crate) fn patch_fingerprint() -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for (name, contents) in PATCHES {
        hash.update(name);
        hash.update(contents);
    }
    hash.update(include_str!("../inferic_startup.py"));
    hash.update(include_str!("../inferic_kv.py"));
    hex::encode(hash.finalize())
}
const ORIGINALS: &[&str] = &[
    "entrypoints/anthropic/protocol.py",
    "entrypoints/anthropic/serving.py",
    "entrypoints/anthropic/api_router.py",
    "entrypoints/openai/chat_completion/protocol.py",
    "entrypoints/openai/chat_completion/serving.py",
    "v1/core/sched/scheduler.py",
    "v1/engine/__init__.py",
    "v1/engine/core.py",
    "v1/engine/async_llm.py",
    "v1/engine/output_processor.py",
    "v1/request.py",
    "entrypoints/openai/responses/protocol.py",
    "entrypoints/openai/responses/serving.py",
    "v1/worker/gpu_worker.py",
    "v1/worker/gpu/model_runner.py",
    "model_executor/model_loader/base_loader.py",
    "model_executor/model_loader/default_loader.py",
];
const CHECKPOINT_HELPER: &str = "entrypoints/openai/responses/inferic_checkpoint.py";

pub(crate) async fn pull(
    docker: &EngineDocker,
    reports: &mpsc::Sender<Report>,
    image: &str,
) -> Result<()> {
    let phase = Phase::start(
        reports,
        if docker.in_ram() {
            "pull_ram"
        } else {
            "pull_disk"
        },
        "Pull and unpack the pinned vLLM image",
        docker.image_store().map(|_| {
            format!(
                "Using the containerd Transfer Service with up to {} concurrent unpacks.",
                crate::image_store::UNPACKS
            )
        }),
        None,
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(240), async {
        if let Some(store) = docker.image_store() {
            let parallel = tokio::time::timeout(Duration::from_secs(150), async {
                let mut command = store.command()?;
                command.args([
                    "images",
                    "pull",
                    "--platform",
                    "linux/amd64",
                    "--snapshotter",
                    "overlayfs",
                    image,
                ]);
                track_pull(command, &phase, containerd_layer)
                    .await
                    .context("containerd image transfer failed")?;
                docker
                    .output(["image", "inspect", "--format", "{{.Id}}", image])
                    .await
                    .context("find the transferred image in Docker")?;
                Ok::<_, anyhow::Error>(())
            })
            .await
            .context("parallel pull timed out after 150 seconds")
            .and_then(|result| result);
            match parallel {
                Ok(()) => {
                    return Ok(
                        "Containerd verified the pinned image and unpacked its layers in parallel.",
                    );
                }
                Err(error) if out_of_space(&error) => return Err(error),
                Err(error) => {
                    phase.progress(
                        Some(format!(
                            "{error:#}. Retrying through Docker with the existing image store."
                        )),
                        None,
                    );
                }
            }
        }
        let first = pull_once(docker, image, &phase).await;
        let pulled = match first {
            Err(error) if retryable_pull(&format!("{error:#}")) => {
                phase.progress(Some(format!("{error:#}. Retrying the pinned pull.")), None);
                tokio::time::sleep(Duration::from_secs(3)).await;
                pull_once(docker, image, &phase).await
            }
            result => result,
        };
        pulled.map(|()| "Docker verified the pinned image and installed its layers.")
    })
    .await
    .context("Docker Hub pull timed out after 240 seconds")
    .and_then(|result| result);
    match &result {
        Ok(detail) => phase.done(Some((*detail).into()), None).await,
        Err(error) => phase.failed(error).await,
    }
    result.map(|_| ())
}

pub(crate) fn out_of_space(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains("no space left on device")
}

fn retryable_pull(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "timeout",
        "temporary",
        "reset",
        "unexpected eof",
        "bad gateway",
        "service unavailable",
    ]
    .iter()
    .any(|reason| message.contains(reason))
}

async fn pull_once(docker: &EngineDocker, image: &str, phase: &Phase<'_>) -> Result<()> {
    let mut command = docker.command();
    command.args(["pull", "--platform", "linux/amd64", image]);
    track_pull(command, phase, docker_layer)
        .await
        .context("Docker Hub pull failed")
}

fn docker_layer(line: &str) -> Option<(&str, u8)> {
    let (id, status) = line.split_once(": ")?;
    let state = match status {
        "Pull complete" | "Already exists" => 2,
        "Download complete" => 1,
        status if status.starts_with("Extracting") => 1,
        _ => 0,
    };
    Some((id, state))
}

fn containerd_layer(line: &str) -> Option<(&str, u8)> {
    let (_, layer) = line.rsplit_once("layer (")?;
    let (id, status) = layer.split_once(')')?;
    let state = match status.trim_start().split('\t').next()?.trim() {
        "extracted" => 2,
        "complete" | "extracting" | "already exists" => 1,
        _ => 0,
    };
    Some((id, state))
}

#[cfg(test)]
#[test]
fn recognizes_containerd_layer_download_and_unpack_progress() {
    assert_eq!(
        containerd_layer("   └──layer (308ad29b3d3c)  \tcomplete   \t|bar|"),
        Some(("308ad29b3d3c", 1))
    );
    assert_eq!(
        containerd_layer("   └──layer (308ad29b3d3c)  \textracted  \t|bar|"),
        Some(("308ad29b3d3c", 2))
    );
    assert_eq!(containerd_layer("Completed pull from Docker Hub"), None);
}

async fn track_pull(
    mut command: Command,
    phase: &Phase<'_>,
    parse: fn(&str) -> Option<(&str, u8)>,
) -> Result<()> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start image pull")?;
    let mut stdout = BufReader::new(child.stdout.take().context("missing pull output")?).lines();
    let mut stderr =
        BufReader::new(child.stderr.take().context("missing pull error output")?).lines();
    let progress = async {
        let mut layers = HashMap::new();
        while let Some(line) = stdout.next_line().await? {
            let Some((id, state)) = parse(&line) else {
                continue;
            };
            if id.len() != 12 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                continue;
            }
            if layers.get(id).is_some_and(|old| *old >= state) {
                continue;
            }
            layers.insert(id.to_owned(), state);
            let downloaded = layers.values().filter(|&&state| state >= 1).count();
            let installed = layers.values().filter(|&&state| state == 2).count();
            tracing::debug!(
                layer = id,
                state,
                downloaded,
                installed,
                "Docker layer progress"
            );
            phase.progress(
                Some(format!(
                    "{downloaded}/{} layers downloaded, {installed}/{} installed",
                    layers.len(),
                    layers.len()
                )),
                transfer(0, 0, installed, layers.len()),
            );
        }
        Ok::<_, anyhow::Error>(layers.len())
    };
    let errors = async {
        let mut last = String::new();
        while let Some(line) = stderr.next_line().await? {
            if !line.trim().is_empty() {
                last = line.chars().take(1000).collect();
            }
        }
        Ok::<_, anyhow::Error>(last)
    };
    let (layers, error) = tokio::try_join!(progress, errors)?;
    let status = child.wait().await?;
    ensure!(status.success(), "image pull exited with {status}: {error}");
    if layers > 0 {
        phase.progress(None, transfer(0, 0, layers, layers));
    }
    Ok(())
}

pub(crate) async fn prepare_patch(
    docker: &EngineDocker,
    reports: &mpsc::Sender<Report>,
    image: &str,
    root: &Path,
) -> Result<Vec<String>> {
    let phase = Phase::start(
        reports,
        "patch_runtime",
        "Apply the pinned Inferic vLLM patches",
        None,
        None,
    )
    .await;
    let result = patch(docker, image, root)
        .await
        .context("patch the pinned vLLM image");
    match &result {
        Ok(_) => phase
            .done(
                Some(
                    "The patched Rust frontend and Python engine files will be mounted read-only."
                        .into(),
                ),
                None,
            )
            .await,
        Err(error) => phase.failed(error).await,
    }
    result
}

async fn patch(docker: &EngineDocker, image: &str, root: &Path) -> Result<Vec<String>> {
    use std::os::unix::fs::PermissionsExt;

    ensure!(
        RUST_FRONTEND.starts_with(b"\x7fELF") && RUST_FRONTEND.get(18..20) == Some(&[0x3e, 0]),
        "patched Linux AMD64 vLLM Rust frontend is missing; rebuild the Compose image"
    );
    let frontend = root.join("vllm-rs");
    fs::write(&frontend, RUST_FRONTEND).await?;
    fs::set_permissions(&frontend, std::fs::Permissions::from_mode(0o700)).await?;
    let target = docker.output([
        "run", "--pull=never", "--rm", "--network", "none", "--entrypoint", "sh", image, "-c",
        "find /usr/local /opt -path '*/vllm/entrypoints/openai/responses/serving.py' -print -quit",
    ]).await?;
    let target = target
        .strip_suffix("/entrypoints/openai/responses/serving.py")
        .context("vLLM Responses sources are missing")?;
    ensure!(
        target.starts_with('/') && !target.contains(['\n', ':', ',']),
        "invalid vLLM Python path"
    );
    let source = root.join("vllm-patched");
    fs::create_dir_all(&source).await?;
    let container = docker
        .output(["create", "--pull=never", "--entrypoint", "sh", image])
        .await?;
    let result = async {
        for &file in ORIGINALS {
            let from_image = format!("{container}:{target}/{file}");
            let local = source.join(file);
            fs::create_dir_all(local.parent().context("missing local patch directory")?).await?;
            docker.output(["cp", &from_image, path(&local)?]).await?;
        }
        for (name, contents) in PATCHES {
            let patch = root.join(name);
            fs::write(&patch, contents).await?;
            let output = Command::new("patch")
                .kill_on_drop(true)
                .args([
                    "--batch",
                    "--forward",
                    "--fuzz=0",
                    "-p1",
                    "-i",
                    path(&patch)?,
                ])
                .current_dir(&source)
                .output()
                .await?;
            ensure!(
                output.status.success(),
                "vLLM image did not match {name}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
        let mut mounts = Vec::new();
        for &file in ORIGINALS.iter().chain([&CHECKPOINT_HELPER]) {
            mounts.push(format!("{}:{target}/{file}:ro", path(&source.join(file))?));
        }
        let startup = root.join("inferic_startup.py");
        fs::write(&startup, include_str!("../inferic_startup.py")).await?;
        mounts.push(format!(
            "{}:/inferic-startup/inferic_startup.py:ro",
            path(&startup)?
        ));
        mounts.push(format!("{}:{RUST_FRONTEND_MOUNT}:ro", path(&frontend)?));
        Ok(mounts)
    }
    .await;
    let cleanup = docker.output(["rm", "-f", &container]).await;
    let mounts = result?;
    cleanup?;
    Ok(mounts)
}
