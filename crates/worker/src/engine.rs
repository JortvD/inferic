use crate::{
    Config,
    docker::{EngineDocker, IMAGE_TAG, ensure_docker, path},
    phase, report_phase,
    startup_storage::{StartupStorage, reclaim_weights},
    storage::{Storage, checked},
};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use inferic_artifacts::{Artifact, Manifest, RUNTIME_PATH};
use inferic_protocol::{Report, WorkerMode};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::BTreeMap,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{fs, sync::mpsc};

const PORT: u16 = 18765;
const KV_CACHE_BYTES: u64 = 34 * 1024 * 1024 * 1024;
const ENGINE_NAME: &str = "inferic-engine";
const FAST_COMPILATION: &str = r#"{"mode":"NONE","cudagraph_mode":"FULL_DECODE_ONLY","decode_cudagraph_capture_request_sizes":[1,2,4]}"#;
const COMPILED: &str =
    r#"{"cudagraph_mode":"FULL_DECODE_ONLY","decode_cudagraph_capture_request_sizes":[1,2,4]}"#;
pub(super) const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAb0lEQVR4nO3PAQkAAAyEwO9feoshgnABdLep8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3IPanc8OLDQitxAAAAAElFTkSuQmCC";

pub fn responses_url() -> String {
    format!("http://127.0.0.1:{PORT}/v1/responses")
}

async fn import_runtime(
    docker: &EngineDocker,
    storage: &Storage,
    artifact: &Artifact,
    url: Option<&String>,
    root: &Path,
    reports: &mpsc::Sender<Report>,
) -> Result<()> {
    if artifact.range_sha256.is_empty() {
        let archive = root.join(RUNTIME_PATH);
        storage.download(artifact, url, root).await?;
        docker.output(["load", "-i", path(&archive)?]).await?;
        if let Err(error) = fs::remove_file(archive).await {
            tracing::warn!(%error, "could not remove imported runtime archive");
        }
    } else {
        let mut loader = docker
            .command()
            .args(["load", "--quiet"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("start Docker image import")?;
        let mut stdin = loader.stdin.take().context("Docker import has no stdin")?;
        let started = Instant::now();
        let mut last_report = started;
        let transferred = async {
            let result = storage
                .transfer(artifact, url, &mut stdin, |bytes| {
                    if last_report.elapsed() >= Duration::from_secs(5) {
                        tracing::info!(
                            bytes,
                            total_bytes = artifact.bytes,
                            "streaming vLLM archive into Docker"
                        );
                        let _ = reports.try_send(Report::Phase {
                            phase: "runtime_import_progress".into(),
                            elapsed_ms: started.elapsed().as_millis() as u64,
                            bytes: Some(bytes),
                            detail: None,
                        });
                        last_report = Instant::now();
                    }
                })
                .await;
            drop(stdin);
            result
        };
        let (transferred, output) = tokio::join!(transferred, loader.wait_with_output());
        let output = output.context("wait for Docker image import")?;
        let stderr = &output.stderr[output.stderr.len().saturating_sub(4096)..];
        let diagnostic = String::from_utf8_lossy(stderr);
        if !output.status.success() && !diagnostic.trim().is_empty() {
            if let Err(error) = transferred {
                return Err(error).context(format!(
                    "Docker could not import vLLM: {}",
                    diagnostic.trim()
                ));
            }
            anyhow::bail!("Docker could not import vLLM: {}", diagnostic.trim());
        }
        transferred.context("stream verified runtime archive to Docker")?;
        ensure!(
            output.status.success(),
            "Docker image import exited with {}",
            output.status
        );
    }
    Ok(())
}

async fn restore_runtime(
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    artifact: &Artifact,
    url: Option<&String>,
    root: &Path,
    ram_budget: Option<u64>,
) -> Result<EngineDocker> {
    let started = Instant::now();
    phase(reports, "preparing_docker", started.elapsed(), None).await;
    ensure_docker(WorkerMode::Infer)
        .await
        .context("prepare Docker on the worker")?;
    let mut docker = EngineDocker::system();
    if let Some(size) = ram_budget {
        match EngineDocker::in_memory(root, size).await {
            Ok(ram) => docker = ram,
            Err(error) => {
                tracing::warn!(error = %format_args!("{error:#}"), "tmpfs Docker unavailable, using boot disk");
                report_phase(
                    reports,
                    "runtime_tmpfs_unavailable",
                    started.elapsed(),
                    None,
                    Some(error.to_string()),
                )
                .await;
            }
        }
    }
    let target = if docker.in_ram() {
        "importing_runtime_to_ram"
    } else {
        "importing_runtime_to_disk"
    };
    phase(reports, target, started.elapsed(), Some(artifact.bytes)).await;

    let result = import_runtime(&docker, storage, artifact, url, root, reports).await;
    if let Err(error) = result {
        if !docker.in_ram() {
            return Err(error);
        }
        tracing::warn!(error = %format_args!("{error:#}"), "runtime import to tmpfs failed, retrying on boot disk");
        report_phase(
            reports,
            "runtime_import_retry_on_disk",
            started.elapsed(),
            None,
            Some(error.to_string()),
        )
        .await;
        docker
            .release_ram()
            .await
            .context("release failed Docker tmpfs before retry")?;
        import_runtime(&docker, storage, artifact, url, root, reports)
            .await
            .with_context(|| format!("disk import after tmpfs import failed ({error:#})"))?;
    }
    phase(
        reports,
        "runtime_transfer_and_import",
        started.elapsed(),
        Some(artifact.bytes),
    )
    .await;
    Ok(docker)
}

async fn restore_model(
    files: &[&Artifact],
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    urls: &BTreeMap<String, String>,
    in_ram: bool,
) -> Result<()> {
    let started = Instant::now();
    let bytes = files.iter().map(|file| file.bytes).sum();
    let target = if in_ram {
        "downloading_model_to_ram"
    } else {
        "downloading_model_to_disk"
    };
    phase(reports, target, started.elapsed(), Some(bytes)).await;
    let mut downloads = stream::iter(files.iter().copied())
        .map(|file| async move {
            storage
                .download(file, urls.get(&file.path), root)
                .await
                .with_context(|| format!("download and verify {}", file.path))?;
            Ok::<_, anyhow::Error>(file)
        })
        .buffer_unordered(4);
    let mut verified = 0;
    let mut last_report = Instant::now();
    let mut completed = 0;
    while let Some(file) = downloads.try_next().await? {
        verified += file.bytes;
        completed += 1;
        tracing::debug!(file = %file.path, bytes = file.bytes, completed, total_files = files.len(), "verified model artifact");
        if last_report.elapsed() >= Duration::from_secs(5) && completed < files.len() {
            report_phase(
                reports,
                "model_download_progress",
                started.elapsed(),
                Some(verified),
                Some(format!("{completed}/{} files verified", files.len())),
            )
            .await;
            last_report = Instant::now();
        }
    }
    let target = if in_ram {
        "model_to_ram"
    } else {
        "model_to_disk"
    };
    phase(reports, target, started.elapsed(), Some(bytes)).await;
    Ok(())
}

pub async fn start(
    config: &Config,
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    manifest: Manifest,
    urls: &BTreeMap<String, String>,
) -> Result<EngineDocker> {
    manifest.validate()?;
    let started = Instant::now();
    let runtime = manifest
        .files
        .iter()
        .find(|file| file.path == RUNTIME_PATH)
        .context("artifact manifest has no runtime archive")?;
    let mut files: Vec<_> = manifest
        .files
        .iter()
        .filter(|file| file.path != RUNTIME_PATH)
        .collect();
    files.sort_unstable_by_key(|file| Reverse(file.bytes));
    let model_bytes = files
        .iter()
        .try_fold(0u64, |total, file| total.checked_add(file.bytes))
        .context("model artifact sizes overflow")?;
    let plan = StartupStorage::prepare(root, model_bytes, runtime.bytes).await;
    let ((), docker) = tokio::try_join!(
        restore_model(&files, storage, reports, root, urls, plan.model_in_ram),
        restore_runtime(
            storage,
            reports,
            runtime,
            urls.get(RUNTIME_PATH),
            root,
            plan.layer_budget
        )
    )
    .context("restore worker startup artifacts")?;
    phase(reports, "artifacts_ready", started.elapsed(), None).await;

    let client = super::client(false)?;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(300);
    phase(
        reports,
        "starting_vllm_fast_profile",
        started.elapsed(),
        None,
    )
    .await;
    let profile = match start_engine(
        &docker,
        config.context,
        root,
        &client,
        deadline,
        true,
        plan.model_in_ram,
    )
    .await
    {
        Ok(()) => "engine_start_fast",
        Err(error) if started.elapsed() < Duration::from_secs(90) => {
            let error = engine_error(&docker, error).await;
            tracing::warn!(%error, "fast vLLM startup failed; trying the compiled profile");
            phase(reports, "fast_engine_retry", started.elapsed(), None).await;
            // The initial run may fail before Docker creates a container.
            let _ = docker.output(["rm", "-f", ENGINE_NAME]).await;
            if let Err(retry) = start_engine(
                &docker,
                config.context,
                root,
                &client,
                deadline,
                false,
                plan.model_in_ram,
            )
            .await
            {
                return Err(engine_error(&docker, retry).await).context(format!(
                    "compiled retry after fast vLLM startup failed ({error:#})"
                ));
            }
            "engine_start_compiled"
        }
        Err(error) => return Err(engine_error(&docker, error).await),
    };
    phase(reports, profile, started.elapsed(), None).await;
    let started = Instant::now();
    phase(
        reports,
        "checking_text_tools_and_images",
        started.elapsed(),
        None,
    )
    .await;
    if let Err(error) = probe(&client, &responses_url()).await {
        return Err(engine_error(&docker, error).await).context("vLLM startup probes failed");
    }
    phase(reports, "readiness_probes", started.elapsed(), None).await;
    if plan.model_in_ram {
        let reclaim_started = Instant::now();
        match reclaim_weights(&docker, ENGINE_NAME, root, &files).await {
            Ok(bytes) => {
                phase(
                    reports,
                    "checkpoint_shards_reclaimed",
                    reclaim_started.elapsed(),
                    Some(bytes),
                )
                .await
            }
            Err(error) => {
                tracing::warn!(%error, "keeping checkpoint shards in tmpfs");
                report_phase(
                    reports,
                    "checkpoint_shards_retained",
                    reclaim_started.elapsed(),
                    None,
                    Some(error.to_string()),
                )
                .await;
            }
        }
    }
    if docker.in_ram() {
        tracing::info!("keeping vLLM image layers in tmpfs while its container is running");
    }
    Ok(docker)
}

async fn engine_error(docker: &EngineDocker, error: anyhow::Error) -> anyhow::Error {
    match docker.logs(ENGINE_NAME).await {
        Some(log) => error.context(format!("vLLM startup log:\n{log}")),
        None => error,
    }
}

async fn start_engine(
    docker: &EngineDocker,
    context: u32,
    root: &Path,
    client: &Client,
    deadline: Instant,
    fast: bool,
    eager_weights: bool,
) -> Result<()> {
    let volume = format!("{}:/model:ro", path(&root.join("model"))?);
    let container_id = docker
        .output([
            "run",
            "--detach",
            "--name",
            ENGINE_NAME,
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
            &context.to_string(),
            "--enable-prefix-caching",
            "--load-format",
            "safetensors",
            "--safetensors-load-strategy",
            if eager_weights { "eager" } else { "lazy" },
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
            if fast {
                r#"{"enable_jit_warmup":false,"enable_flashinfer_autotune":false}"#
            } else {
                r#"{"enable_jit_warmup":false}"#
            },
            "--max-num-batched-tokens",
            "4096",
            "--enable-chunked-prefill",
            "--compilation-config",
            if fast { FAST_COMPILATION } else { COMPILED },
            "--limit-mm-per-prompt",
            r#"{"image":4,"video":0,"audio":0}"#,
        ])
        .await?;
    tracing::info!(
        container_id,
        fast_profile = fast,
        eager_weights,
        "vLLM container started, waiting for model loading"
    );
    let url = format!("http://127.0.0.1:{PORT}/v1/models");
    loop {
        if let Ok(response) = client.get(&url).send().await
            && let Ok(value) = response.json::<Value>().await
            && value["data"][0]["max_model_len"] == context
        {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "vLLM did not become ready before the engine deadline"
        );
        ensure!(
            docker
                .output(["inspect", "--format", "{{.State.Running}}", ENGINE_NAME])
                .await?
                == "true",
            "vLLM container exited during startup"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(())
}

async fn probe(client: &Client, url: &str) -> Result<()> {
    let request = |mut input: Value, max_tokens| async move {
        input["model"] = json!("inferic");
        input["stream"] = json!(false);
        input["max_output_tokens"] = json!(max_tokens);
        input["reasoning"] = json!({"effort": "none"});
        input["temperature"] = json!(0);
        let response = checked(client.post(url).json(&input).send().await?).await?;
        Ok::<_, anyhow::Error>(response.json::<Value>().await?)
    };
    let text = request(json!({"input":"Reply with one short word."}), 48);
    let tool = request(
        json!({"input":"Call inferic_probe with ready true.",
            "tools":[{"type":"function","name":"inferic_probe","description":"Report readiness",
                "parameters":{"type":"object","properties":{"ready":{"type":"boolean"}},"required":["ready"]}}],
            "tool_choice":{"type":"function","name":"inferic_probe"}
        }),
        96,
    );
    let image = request(
        json!({"input":[{"role":"user","content":[
        {"type":"input_text","text":"What color is this image?"},
        {"type":"input_image","detail":"auto","image_url":format!("data:image/png;base64,{PNG}")}]}]}),
        48,
    );
    let (text, tool, image) = tokio::try_join!(
        async { text.await.context("text probe") },
        async { tool.await.context("tool call probe") },
        async { image.await.context("image probe") }
    )?;
    ensure!(
        text["output"]
            .as_array()
            .is_some_and(|output| !output.is_empty()),
        "text readiness probe had no output"
    );
    ensure!(
        tool["output"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["type"] == "function_call")),
        "tool readiness probe had no call"
    );
    ensure!(
        image["output"]
            .as_array()
            .is_some_and(|output| !output.is_empty()),
        "image readiness probe had no output"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn readiness_checks_text_tools_and_images_concurrently() {
        use axum::{Json, Router, routing::post};
        use std::sync::Arc;
        use tokio::sync::Barrier;

        let all_requests = Arc::new(Barrier::new(3));
        let router = Router::new().route(
            "/responses",
            post(move |Json(input): Json<Value>| {
                let all_requests = all_requests.clone();
                async move {
                    assert_eq!(input["reasoning"]["effort"], "none");
                    assert_eq!(input["stream"], false);
                    assert!(input["max_output_tokens"].as_u64().unwrap() <= 96);
                    all_requests.wait().await;
                    let output = if input["tool_choice"]["name"] == "inferic_probe" {
                        json!({"type":"function_call"})
                    } else {
                        if input["input"].is_array() {
                            assert_eq!(input["input"][0]["content"][1]["type"], "input_image");
                        }
                        json!({"type":"message"})
                    };
                    Json(json!({"output":[output]}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/responses", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Client::builder().no_proxy().build().unwrap();
        tokio::time::timeout(Duration::from_secs(5), probe(&client, &url))
            .await
            .unwrap()
            .unwrap();
        server.abort();
    }
}
