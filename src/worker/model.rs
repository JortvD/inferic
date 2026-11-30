use super::{
    Config,
    storage::{self, Storage, checked, retry},
};
use crate::{
    artifacts::{Artifact, Manifest},
    protocol::{Report, StageStep, Transfer},
};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tokio::{fs, io::AsyncWriteExt, process::Command, sync::mpsc};

const IMAGE_TAG: &str = "inferic-vllm:0.34.0";
const PORT: u16 = 18765;
const KV_CACHE_BYTES: u64 = 34 * 1024 * 1024 * 1024;
const PATCH: &str = include_str!("../../worker/vllm-checkpoints.patch");
pub(super) const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAb0lEQVR4nO3PAQkAAAyEwO9feoshgnABdLep8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3IPanc8OLDQitxAAAAAElFTkSuQmCC";

pub fn responses_url() -> String {
    format!("http://127.0.0.1:{PORT}/v1/responses")
}

pub async fn stage(
    config: &Config,
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
) -> Result<Manifest> {
    let began = Instant::now();
    let image = root.join("runtime.tar");
    stage_progress(reports, StageStep::PrepareRuntime, None).await;
    prepare_image(config, root)
        .await
        .context("prepare the vLLM runtime image")?;
    docker(["save", "-o", path(&image)?, IMAGE_TAG]).await?;
    phase(
        reports,
        "save_image",
        began.elapsed(),
        Some(fs::metadata(&image).await?.len()),
    )
    .await;
    let began = Instant::now();
    stage_progress(reports, StageStep::DownloadModel, None).await;
    let mut files = stage_model(config, root, reports)
        .await
        .context("download and verify the model snapshot")?;
    files.push(artifact(root, image).await?);
    let bytes = files.iter().map(|file| file.bytes).sum();
    phase(reports, "stage_snapshot", began.elapsed(), Some(bytes)).await;
    let began = Instant::now();
    let mut transfer = Transfer {
        bytes: 0,
        total_bytes: bytes,
        files: 0,
        total_files: files.len(),
    };
    stage_progress(reports, StageStep::UploadArtifacts, Some(transfer)).await;
    for entry in &files {
        let copied = AtomicU64::new(transfer.bytes);
        storage
            .upload(root, entry, |bytes| {
                let copied_bytes = copied.fetch_add(bytes, Ordering::Relaxed) + bytes;
                let _ = reports.try_send(Report::StageProgress {
                    step: StageStep::UploadArtifacts,
                    transfer: Some(Transfer {
                        bytes: copied_bytes,
                        ..transfer
                    }),
                });
            })
            .await
            .with_context(|| format!("upload {}", entry.path))?;
        transfer.bytes = copied.load(Ordering::Relaxed);
        transfer.files += 1;
        stage_progress(reports, StageStep::UploadArtifacts, Some(transfer)).await;
    }
    stage_progress(reports, StageStep::VerifyRelease, None).await;
    let manifest = Manifest {
        release: config.release.clone(),
        revision: config.revision.clone(),
        image: config.image.clone(),
        files,
    };
    manifest.validate()?;
    storage
        .publish(&manifest)
        .await
        .context("publish the release manifest")?;
    phase(reports, "publish_artifacts", began.elapsed(), Some(bytes)).await;
    Ok(manifest)
}

async fn prepare_image(config: &Config, root: &Path) -> Result<()> {
    docker(["pull", "--platform", "linux/amd64", &config.image]).await?;
    let target = docker_output([
        "run",
        "--rm",
        "--entrypoint",
        "sh",
        &config.image,
        "-c",
        "find /usr/local /opt -path '*/vllm/entrypoints/openai/responses/serving.py' -print -quit",
    ])
    .await?;
    let target = target
        .strip_suffix("/serving.py")
        .context("could not locate vLLM Responses sources in the pinned image")?;
    let container = docker_output(["create", &config.image]).await?;
    let source = root.join("vllm-source");
    let result = async {
        fs::create_dir_all(&source).await?;
        for file in ["protocol.py", "serving.py"] {
            docker([
                "cp",
                &format!("{container}:{target}/{file}"),
                path(&source.join(file))?,
            ])
            .await?;
        }
        let patch = root.join("vllm-checkpoints.patch");
        fs::write(&patch, PATCH).await?;
        let status = Command::new("patch")
            .args([
                "--batch",
                "--forward",
                "--fuzz=0",
                "-p1",
                "-i",
                path(&patch)?,
            ])
            .current_dir(&source)
            .status()
            .await?;
        ensure!(
            status.success(),
            "the staged vLLM image did not match the checkpoint patch"
        );
        for file in ["protocol.py", "serving.py", "inferic_checkpoint.py"] {
            docker([
                "cp",
                path(&source.join(file))?,
                &format!("{container}:{target}/{file}"),
            ])
            .await?;
        }
        docker(["commit", &container, IMAGE_TAG]).await?;
        Ok(())
    }
    .await;
    let cleanup = docker(["rm", "-f", &container]).await;
    result.and(cleanup)
}

#[derive(Deserialize)]
struct Snapshot {
    sha: String,
    siblings: Vec<Sibling>,
}

#[derive(Deserialize)]
struct Sibling {
    rfilename: String,
    size: u64,
    lfs: Option<Lfs>,
}

#[derive(Deserialize)]
struct Lfs {
    sha256: String,
}

async fn stage_model(
    config: &Config,
    root: &Path,
    reports: &mpsc::Sender<Report>,
) -> Result<Vec<Artifact>> {
    let client = super::client(true)?;
    let url = format!(
        "https://huggingface.co/api/models/{}/revision/{}?blobs=true",
        config.model, config.revision
    );
    let snapshot: Snapshot = retry(|| async {
        Ok(checked(client.get(&url).send().await?)
            .await?
            .json()
            .await?)
    })
    .await?;
    ensure!(
        snapshot.sha == config.revision,
        "Hugging Face did not return the pinned revision"
    );
    let mut base = reqwest::Url::parse(&format!(
        "https://huggingface.co/{}/resolve/{}/",
        config.model, config.revision
    ))?;
    base.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("invalid checkpoint URL"))?
        .pop_if_empty();
    let entries: Vec<_> = snapshot
        .siblings
        .into_iter()
        .filter(|file| {
            !matches!(
                file.rfilename.as_str(),
                ".gitattributes" | "README.md" | "safetensors-md5sum.txt"
            )
        })
        .collect();
    let mut transfer = Transfer {
        bytes: 0,
        total_bytes: entries.iter().map(|entry| entry.size).sum(),
        files: 0,
        total_files: entries.len(),
    };
    stage_progress(reports, StageStep::DownloadModel, Some(transfer)).await;
    let mut downloads = stream::iter(entries)
        .map(|entry| {
            let mut url = base.clone();
            let client = &client;
            async move {
                ensure!(
                    crate::artifacts::valid_path(&entry.rfilename),
                    "invalid model snapshot path"
                );
                let mut segments = url
                    .path_segments_mut()
                    .map_err(|_| anyhow::anyhow!("invalid checkpoint URL"))?;
                segments.extend(entry.rfilename.split('/'));
                drop(segments);
                let destination = root.join("model").join(&entry.rfilename);
                fs::create_dir_all(destination.parent().context("model path has no parent")?)
                    .await?;
                retry(|| download(client, url.clone(), &destination, entry.size)).await?;
                let item = artifact(root, destination).await?;
                if let Some(lfs) = entry.lfs {
                    ensure!(
                        lfs.sha256 == item.sha256,
                        "pinned model shard digest differs"
                    );
                }
                Ok::<_, anyhow::Error>(item)
            }
        })
        .buffer_unordered(6);
    let mut files = Vec::with_capacity(transfer.total_files);
    while let Some(artifact) = downloads.try_next().await? {
        transfer.bytes += artifact.bytes;
        transfer.files += 1;
        files.push(artifact);
        stage_progress(reports, StageStep::DownloadModel, Some(transfer)).await;
    }
    Ok(files)
}

async fn stage_progress(
    reports: &mpsc::Sender<Report>,
    step: StageStep,
    transfer: Option<Transfer>,
) {
    let _ = reports.send(Report::StageProgress { step, transfer }).await;
}

async fn download(client: &Client, url: reqwest::Url, destination: &Path, size: u64) -> Result<()> {
    let mut response = checked(client.get(url).send().await?).await?;
    let mut file = fs::File::create(destination).await?;
    let mut written = 0;
    while let Some(chunk) = response.chunk().await? {
        written += chunk.len() as u64;
        ensure!(
            written <= size,
            "model snapshot file exceeds its published length"
        );
        file.write_all(&chunk).await?;
    }
    ensure!(written == size, "model snapshot file length differs");
    file.flush().await?;
    Ok(())
}

async fn artifact(root: &Path, file: PathBuf) -> Result<Artifact> {
    Ok(Artifact {
        bytes: fs::metadata(&file).await?.len(),
        path: file
            .strip_prefix(root)?
            .to_str()
            .context("artifact path is not UTF-8")?
            .into(),
        sha256: storage::digest(file).await?,
    })
}

pub async fn start(
    config: &Config,
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    manifest: Manifest,
) -> Result<()> {
    manifest.validate()?;
    let started = Instant::now();
    let verification = storage.download(&manifest, root).await?;
    phase(
        reports,
        "download_artifacts",
        started.elapsed().saturating_sub(verification),
        Some(manifest.files.iter().map(|file| file.bytes).sum()),
    )
    .await;
    phase(reports, "verify_artifacts", verification, None).await;
    let started = Instant::now();
    docker(["load", "-i", path(&root.join("runtime.tar"))?]).await?;
    phase(reports, "import_image", started.elapsed(), None).await;
    let started = Instant::now();
    let volume = format!("{}:/model:ro", path(&root.join("model"))?);
    docker([
        "run",
        "--detach",
        "--rm",
        "--name",
        "inferic-engine",
        "--network",
        "host",
        "--gpus",
        "all",
        "--ipc=host",
        "-e",
        "VLLM_USE_EXPERIMENTAL_PARSER_CONTEXT=0",
        "-e",
        "HF_HUB_OFFLINE=1",
        "-e",
        "VLLM_NO_USAGE_STATS=1",
        "-e",
        "VLLM_USE_DEEP_GEMM=0",
        "-v",
        &volume,
        IMAGE_TAG,
        "--model",
        "/model",
        "--served-model-name",
        "inferic",
        "--host",
        "127.0.0.1",
        "--port",
        &PORT.to_string(),
        "--max-model-len",
        &config.context.to_string(),
        "--enable-prefix-caching",
        "--load-format",
        "safetensors",
        "--kv-cache-memory-bytes",
        &KV_CACHE_BYTES.to_string(),
        "--max-num-seqs",
        "4",
        "--reasoning-parser",
        "qwen3",
        "--enable-auto-tool-choice",
        "--tool-call-parser",
        "qwen3_coder",
        "--gdn-prefill-backend",
        "triton",
        "--kernel-config",
        r#"{"enable_jit_warmup":false}"#,
        "--max-num-batched-tokens",
        "4096",
        "--enable-chunked-prefill",
        "--compilation-config",
        r#"{"cudagraph_mode":"FULL_DECODE_ONLY","decode_cudagraph_capture_request_sizes":[1,2,4]}"#,
        "--limit-mm-per-prompt",
        r#"{"image":4,"video":0,"audio":0}"#,
    ])
    .await?;
    let client = super::client(false)?;
    let url = format!("http://127.0.0.1:{PORT}/v1/models");
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        if let Ok(response) = client.get(&url).send().await
            && let Ok(value) = response.json::<Value>().await
            && value["data"][0]["max_model_len"] == config.context
        {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "vLLM did not become ready before the engine deadline"
        );
        ensure!(
            docker_output([
                "inspect",
                "--format",
                "{{.State.Running}}",
                "inferic-engine"
            ])
            .await?
                == "true",
            "vLLM container exited during startup"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    phase(reports, "engine_start", started.elapsed(), None).await;
    let started = Instant::now();
    probe(&client).await?;
    phase(reports, "readiness_probes", started.elapsed(), None).await;
    Ok(())
}

async fn probe(client: &Client) -> Result<()> {
    let request = |mut input: Value| async move {
        input["model"] = json!("inferic");
        input["stream"] = json!(false);
        input["max_output_tokens"] = json!(256);
        input["temperature"] = json!(0);
        let response = checked(client.post(responses_url()).json(&input).send().await?).await?;
        Ok::<_, anyhow::Error>(response.json::<Value>().await?)
    };
    let text = request(json!({"input":"Reply with one short word."})).await?;
    ensure!(
        text["output"]
            .as_array()
            .is_some_and(|output| !output.is_empty()),
        "text readiness probe had no output"
    );
    let tool = request(json!({"input":"Call inferic_probe with ready true.",
        "tools":[{"type":"function","name":"inferic_probe","description":"Report readiness",
            "parameters":{"type":"object","properties":{"ready":{"type":"boolean"}},"required":["ready"]}}],
        "tool_choice":{"type":"function","name":"inferic_probe"}
    })).await?;
    ensure!(
        tool["output"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["type"] == "function_call")),
        "tool readiness probe had no call"
    );
    let image = request(json!({"input":[{"role":"user","content":[
        {"type":"input_text","text":"What color is this image?"},
        {"type":"input_image","detail":"auto","image_url":format!("data:image/png;base64,{PNG}")}]}]})).await?;
    ensure!(
        image["output"]
            .as_array()
            .is_some_and(|output| !output.is_empty()),
        "image readiness probe had no output"
    );
    Ok(())
}

async fn docker<const N: usize>(args: [&str; N]) -> Result<()> {
    let status = Command::new("docker")
        .kill_on_drop(true)
        .args(args)
        .status()
        .await?;
    ensure!(status.success(), "docker {} failed ({status})", args[0]);
    Ok(())
}

async fn docker_output<const N: usize>(args: [&str; N]) -> Result<String> {
    let output = Command::new("docker")
        .kill_on_drop(true)
        .args(args)
        .output()
        .await?;
    ensure!(
        output.status.success(),
        "docker {} failed ({})",
        args[0],
        output.status
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

fn path(path: &Path) -> Result<&str> {
    path.to_str().context("worker path is not UTF-8")
}

async fn phase(reports: &mpsc::Sender<Report>, phase: &str, elapsed: Duration, bytes: Option<u64>) {
    let _ = reports
        .send(Report::Phase {
            phase: phase.into(),
            elapsed_ms: elapsed.as_millis() as u64,
            bytes,
        })
        .await;
}
