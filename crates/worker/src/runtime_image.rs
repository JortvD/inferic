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

const RESPONSES_PATCH: &str = include_str!("../vllm-checkpoints.patch");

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
        "Pull pinned vLLM image from Docker Hub",
        None,
        None,
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(240), async {
        let first = pull_once(docker, image, &phase).await;
        match first {
            Err(error) if retryable_pull(&error.to_string()) => {
                phase.progress(Some(format!("{error}. Retrying the pinned pull.")), None);
                tokio::time::sleep(Duration::from_secs(3)).await;
                pull_once(docker, image, &phase).await
            }
            result => result,
        }
    })
    .await
    .context("Docker Hub pull timed out after 240 seconds")
    .and_then(|result| result);
    match &result {
        Ok(()) => {
            phase
                .done(
                    Some("Docker verified the pinned image and installed its layers.".into()),
                    None,
                )
                .await
        }
        Err(error) => phase.failed(error).await,
    }
    result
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
    let mut child = docker
        .command()
        .args(["pull", "--platform", "linux/amd64", image])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start Docker Hub pull")?;
    let mut stdout = BufReader::new(child.stdout.take().context("missing Docker output")?).lines();
    let mut stderr = BufReader::new(child.stderr.take().context("missing Docker errors")?).lines();
    let progress = async {
        let mut layers = HashMap::new();
        while let Some(line) = stdout.next_line().await? {
            let Some((id, status)) = line.split_once(": ") else {
                continue;
            };
            if id.len() != 12 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                continue;
            }
            let state = match status {
                "Pull complete" | "Already exists" => 2,
                "Download complete" => 1,
                status if status.starts_with("Extracting") => 1,
                _ => 0,
            };
            let old = layers.entry(id.to_owned()).or_insert(0);
            *old = (*old).max(state);
            let downloaded = layers.values().filter(|&&state| state >= 1).count();
            let installed = layers.values().filter(|&&state| state == 2).count();
            tracing::debug!(
                layer = id,
                status,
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
        Ok::<_, anyhow::Error>(())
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
    let ((), error) = tokio::try_join!(progress, errors)?;
    let status = child.wait().await?;
    ensure!(
        status.success(),
        "Docker Hub pull failed ({status}): {error}"
    );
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
        "Apply the pinned Inferic Responses patch",
        None,
        None,
    )
    .await;
    let result = patch(docker, image, root)
        .await
        .context("patch the pinned vLLM image");
    match &result {
        Ok(_) => {
            phase
                .done(
                    Some("Patched Python files will be mounted read-only.".into()),
                    None,
                )
                .await
        }
        Err(error) => phase.failed(error).await,
    }
    result
}

async fn patch(docker: &EngineDocker, image: &str, root: &Path) -> Result<Vec<String>> {
    let target = docker.output([
        "run", "--rm", "--network", "none", "--entrypoint", "sh", image, "-c",
        "find /usr/local /opt -path '*/vllm/entrypoints/openai/responses/serving.py' -print -quit",
    ]).await?;
    let target = target
        .strip_suffix("/serving.py")
        .context("vLLM Responses sources are missing")?;
    ensure!(
        target.starts_with('/') && !target.contains(['\n', ':', ',']),
        "invalid vLLM Python path"
    );
    let source = root.join("vllm-patched");
    fs::create_dir_all(&source).await?;
    let container = docker
        .output(["create", "--entrypoint", "sh", image])
        .await?;
    let result = async {
        for file in ["protocol.py", "serving.py"] {
            docker
                .output([
                    "cp",
                    &format!("{container}:{target}/{file}"),
                    path(&source.join(file))?,
                ])
                .await?;
        }
        let patch = root.join("vllm-checkpoints.patch");
        fs::write(&patch, RESPONSES_PATCH).await?;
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
            "vLLM image did not match the Inferic patch: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let mut mounts = Vec::new();
        for file in ["protocol.py", "serving.py", "inferic_checkpoint.py"] {
            mounts.push(format!("{}:{target}/{file}:ro", path(&source.join(file))?));
        }
        Ok(mounts)
    }
    .await;
    let cleanup = docker.output(["rm", "-f", &container]).await;
    let mounts = result?;
    cleanup?;
    Ok(mounts)
}
