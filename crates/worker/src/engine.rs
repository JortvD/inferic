mod startup;

use crate::{
    Config,
    docker::{EngineDocker, IMAGE_TAG, ensure_docker, path},
    startup_storage::{StartupStorage, gib, reclaim_weights},
    storage::{Storage, checked},
    telemetry::{Phase, transfer},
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
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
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
    mut progress: impl FnMut(u64),
) -> Result<()> {
    if artifact.range_sha256.is_empty() {
        let archive = root.join(RUNTIME_PATH);
        storage
            .download_with_progress(artifact, url, root, &mut progress)
            .await?;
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
        let transferred = async {
            let result = storage.transfer(artifact, url, &mut stdin, progress).await;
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
    let preparing = Phase::start(
        reports,
        "docker",
        "Prepare Docker",
        Some("Checking the system Docker CLI and daemon.".into()),
        None,
    )
    .await;
    if let Err(error) = ensure_docker(WorkerMode::Infer)
        .await
        .context("prepare Docker on the worker")
    {
        preparing.failed(&error).await;
        return Err(error);
    }
    let mut docker = EngineDocker::system();
    let mut docker_detail = String::from(
        "Using Docker storage on the boot disk. The startup RAM budget did not qualify for a dedicated daemon.",
    );
    if let Some(size) = ram_budget {
        preparing.progress(
            Some(format!(
                "Starting a dedicated Docker daemon with a {} tmpfs limit.",
                gib(size)
            )),
            None,
        );
        match EngineDocker::in_memory(root, size).await {
            Ok(ram) => {
                docker = ram;
                docker_detail = format!(
                    "Using a dedicated Docker daemon backed by RAM with a {} tmpfs limit.",
                    gib(size)
                );
            }
            Err(error) => {
                docker_detail =
                    format!("RAM-backed Docker was unavailable. Using the boot disk. {error:#}");
            }
        }
    }
    preparing.done(Some(docker_detail), None).await;

    if let Err(error) = runtime_attempt(&docker, storage, reports, artifact, url, root).await {
        if !docker.in_ram() {
            return Err(error);
        }
        tracing::warn!(error = %format_args!("{error:#}"), "runtime import to RAM failed, retrying on boot disk");
        let fallback = Phase::start(
            reports,
            "docker_fallback",
            "Switch Docker to the boot disk",
            Some(
                "The RAM image import failed. Releasing the temporary daemon and its tmpfs.".into(),
            ),
            None,
        )
        .await;
        if let Err(error) = docker
            .release_ram()
            .await
            .context("release failed Docker tmpfs before retry")
        {
            fallback.failed(&error).await;
            return Err(error);
        }
        fallback.done(Some("The temporary daemon was released. The image import will retry on the boot disk.".into()), None).await;
        runtime_attempt(&docker, storage, reports, artifact, url, root)
            .await
            .with_context(|| format!("disk import after tmpfs import failed ({error:#})"))?;
    }

    Ok(docker)
}

async fn runtime_attempt(
    docker: &EngineDocker,
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    artifact: &Artifact,
    url: Option<&String>,
    root: &Path,
) -> Result<()> {
    let (key, target, title) = if docker.in_ram() {
        ("runtime_ram", "RAM", "Transfer and import vLLM into RAM")
    } else {
        (
            "runtime_disk",
            "the boot disk",
            "Transfer and import vLLM onto disk",
        )
    };
    let mode = if artifact.range_sha256.is_empty() {
        "Download and verify the archive, then load it into Docker."
    } else {
        "Stream verified archive ranges directly into Docker."
    };
    let detail = format!("{mode} Destination is {target}.");
    let phase = Phase::start(
        reports,
        key,
        title,
        Some(detail.clone()),
        transfer(0, artifact.bytes, 0, 1),
    )
    .await;
    let mut last = Instant::now();
    let result = import_runtime(docker, storage, artifact, url, root, |bytes| {
        if last.elapsed() >= Duration::from_secs(2) || bytes == artifact.bytes {
            let status = if bytes == artifact.bytes {
                "Transfer complete. Waiting for Docker to finish importing layers.".into()
            } else {
                detail.clone()
            };
            phase.progress(Some(status), transfer(bytes, artifact.bytes, 0, 1));
            last = Instant::now();
        }
    })
    .await;
    match result {
        Ok(()) => {
            phase
                .done(
                    Some(format!(
                        "The vLLM image is available in Docker on {target}."
                    )),
                    transfer(artifact.bytes, artifact.bytes, 1, 1),
                )
                .await
        }
        Err(ref error) => phase.failed(error).await,
    }
    result
}

async fn restore_model(
    files: &[&Artifact],
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    urls: &BTreeMap<String, String>,
    in_ram: bool,
) -> Result<()> {
    let total = files.iter().map(|file| file.bytes).sum();
    let target = if in_ram { "RAM" } else { "the boot disk" };
    let detail = format!("Download and verify model shards in parallel. Destination is {target}.");
    let phase = Phase::start(
        reports,
        "model",
        "Download and verify model weights",
        Some(detail.clone()),
        transfer(0, total, 0, files.len()),
    )
    .await;
    let written = AtomicU64::new(0);
    let written = &written;
    let mut downloads = stream::iter(files.iter().copied())
        .map(|file| async move {
            let mut previous = 0;
            storage
                .download_with_progress(file, urls.get(&file.path), root, |bytes| {
                    written.fetch_add(bytes - previous, Ordering::Relaxed);
                    previous = bytes;
                })
                .await
                .with_context(|| format!("download and verify {}", file.path))?;
            tracing::debug!(file = %file.path, bytes = file.bytes, "verified model artifact");
            Ok::<_, anyhow::Error>(())
        })
        .buffer_unordered(4);
    let mut completed = 0;
    let mut ticker = tokio::time::interval(Duration::from_secs(2));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker.tick().await;
    loop {
        tokio::select! {
            next = downloads.try_next() => match next {
                Ok(Some(())) => completed += 1,
                Ok(None) => break,
                Err(error) => {
                    phase.failed(&error).await;
                    return Err(error);
                }
            },
            _ = ticker.tick() => phase.progress(Some(detail.clone()),
                transfer(written.load(Ordering::Relaxed), total, completed, files.len())),
        }
    }
    phase
        .done(
            Some(format!(
                "All model files are verified and available in {target}."
            )),
            transfer(total, total, completed, files.len()),
        )
        .await;
    Ok(())
}

pub async fn start(
    config: &Config,
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    manifest: Manifest,
    urls: &BTreeMap<String, String>,
) -> Result<(EngineDocker, bool, Vec<Artifact>)> {
    let planning = Phase::start(
        reports,
        "storage",
        "Verify release and plan storage",
        None,
        None,
    )
    .await;
    manifest.validate()?;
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
    planning
        .done(
            Some(format!(
                "Release {} verified. {}",
                manifest.release, plan.detail
            )),
            None,
        )
        .await;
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
    let model_storage = if plan.model_in_ram {
        "RAM · eager safetensors loading"
    } else {
        "Boot disk · lazy safetensors loading"
    };
    let layer_storage = if docker.in_ram() {
        "RAM · dedicated Docker daemon"
    } else {
        "Boot disk · system Docker daemon"
    };
    tracing::info!(
        model_in_ram = plan.model_in_ram,
        docker_layers_in_ram = docker.in_ram(),
        safetensors_strategy = if plan.model_in_ram { "eager" } else { "lazy" },
        "confirmed vLLM startup storage"
    );
    Phase::start(
        reports,
        "startup_storage_active",
        "Confirm model and Docker storage",
        None,
        None,
    )
    .await
    .done(
        Some(format!(
            "Model weights in {model_storage}. Docker image layers in {layer_storage}."
        )),
        None,
    )
    .await;
    let client = super::client(false)?;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(300);
    let mut profiles = [
        (
            "engine_fast",
            "Start vLLM with the fast profile",
            true,
            true,
        ),
        (
            "engine_compiled",
            "Start vLLM with the compiled profile",
            false,
            true,
        ),
        (
            "engine_recompute",
            "Start vLLM with token replay only",
            false,
            false,
        ),
    ]
    .into_iter()
    .peekable();
    let gpu_checkpoint = loop {
        let (key, title, fast, gpu_checkpoint) =
            profiles.next().expect("at least one engine profile");
        let phase = Phase::start(
            reports,
            key,
            title,
            Some("Load weights, initialize CUDA, and wait for the model endpoint.".into()),
            None,
        )
        .await;
        let profile = EngineProfile {
            fast,
            eager_weights: plan.model_in_ram,
            gpu_checkpoint,
        };
        let mut milestones = startup::Startup::new(reports, key, &phase);
        let result = start_engine(
            &docker,
            config.context,
            root,
            &client,
            deadline,
            profile,
            &mut milestones,
        )
        .await;
        milestones
            .finish(
                result
                    .as_ref()
                    .copied()
                    .unwrap_or_else(|_| startup::now_ms()),
                result.is_ok(),
            )
            .await;
        match result {
            Ok(_) => {
                phase
                    .done(Some("The vLLM model endpoint is responding.".into()), None)
                    .await;
                break gpu_checkpoint;
            }
            Err(error) => {
                let error = engine_error(&docker, error).await;
                let retry = profiles.peek().is_some() && Instant::now() < deadline;
                if retry {
                    phase
                        .failed(&anyhow::anyhow!(
                            "{error:#}
Trying the next startup profile."
                        ))
                        .await;
                } else {
                    phase.failed(&error).await;
                    return Err(error);
                }
                let _ = docker.output(["rm", "-f", ENGINE_NAME]).await;
            }
        }
    };
    let checks = Phase::start(
        reports,
        "probes",
        "Run inference readiness checks",
        Some("Verify text generation, function calls, and inline images.".into()),
        transfer(0, 0, 0, 3),
    )
    .await;
    if let Err(error) = probe(&client, &responses_url(), |name, count| {
        checks.progress(Some(format!("{name} passed.")), transfer(0, 0, count, 3));
    })
    .await
    {
        let error = engine_error(&docker, error)
            .await
            .context("vLLM startup probes failed");
        checks.failed(&error).await;
        return Err(error);
    }
    checks
        .done(
            Some("Text, function calls, and inline images passed.".into()),
            transfer(0, 0, 3, 3),
        )
        .await;
    if docker.in_ram() {
        tracing::info!("keeping vLLM image layers in tmpfs while its container is running");
    }
    let reclaim = if plan.model_in_ram {
        files.into_iter().cloned().collect()
    } else {
        Vec::new()
    };
    Ok((docker, gpu_checkpoint, reclaim))
}

pub async fn reclaim(
    docker: &EngineDocker,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    artifacts: Vec<Artifact>,
) {
    if artifacts.is_empty() {
        return;
    }
    let files: Vec<_> = artifacts.iter().collect();
    let reclaim = Phase::start(
        reports,
        "reclaim",
        "Reclaim staged model memory",
        None,
        None,
    )
    .await;
    match reclaim_weights(docker, ENGINE_NAME, root, &files).await {
        Ok(bytes) => {
            reclaim
                .done(
                    Some(format!(
                        "{:.2} GiB of model shards released.",
                        bytes as f64 / (1u64 << 30) as f64
                    )),
                    None,
                )
                .await
        }
        Err(error) => {
            reclaim
                .skipped(format!(
                    "Model shards remain in RAM while vLLM has them open. {error:#}"
                ))
                .await
        }
    }
}

async fn engine_error(docker: &EngineDocker, error: anyhow::Error) -> anyhow::Error {
    match docker.logs(ENGINE_NAME).await {
        Some(log) => error.context(format!("vLLM startup log:\n{log}")),
        None => error,
    }
}

pub async fn wait_for_exit(docker: &EngineDocker) -> anyhow::Error {
    let code = match docker.output(["wait", ENGINE_NAME]).await {
        Ok(code) => code,
        Err(error) => return error.context("lost the Docker connection while monitoring vLLM"),
    };
    let oom = tokio::time::timeout(
        Duration::from_secs(2),
        docker.output(["inspect", "--format", "{{.State.OOMKilled}}", ENGINE_NAME]),
    )
    .await;
    if matches!(oom, Ok(Ok(status)) if status == "true") {
        anyhow::anyhow!("Docker recorded an out-of-memory kill of vLLM (exit code {code})")
    } else {
        anyhow::anyhow!("vLLM container exited while serving (exit code {code})")
    }
}

struct EngineProfile {
    fast: bool,
    eager_weights: bool,
    gpu_checkpoint: bool,
}

async fn start_engine(
    docker: &EngineDocker,
    context: u32,
    root: &Path,
    client: &Client,
    deadline: Instant,
    profile: EngineProfile,
    startup: &mut startup::Startup<'_>,
) -> Result<u64> {
    let EngineProfile {
        fast,
        eager_weights,
        gpu_checkpoint,
    } = profile;
    let volume = format!("{}:/model:ro", path(&root.join("model"))?);
    let cache = format!(
        "{}:{}",
        path(&root.join("handoff-kv"))?,
        crate::gpu_checkpoint::MOUNT
    );
    let context_limit = context.to_string();
    let cache_bytes = KV_CACHE_BYTES.to_string();
    let port = PORT.to_string();
    let mut args = vec![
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
        "-v",
        &cache,
        "-e",
        "PYTHONPATH=/inferic-kv",
        IMAGE_TAG,
        "--model",
        "/model",
        "--served-model-name",
        "inferic",
        "--host",
        "127.0.0.1",
        "--port",
        &port,
        "--max-model-len",
        &context_limit,
        "--enable-prefix-caching",
        "--load-format",
        "safetensors",
        "--safetensors-load-strategy",
        if eager_weights { "eager" } else { "lazy" },
        "--kv-cache-memory-bytes",
        &cache_bytes,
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
    ];
    if gpu_checkpoint {
        args.extend(["--kv-transfer-config", crate::gpu_checkpoint::TRANSFER]);
    }
    startup.launch(startup::now_ms()).await;
    let container_id = docker.output(args).await?;
    startup.container_started(startup::now_ms()).await;
    tracing::info!(
        container_id,
        fast_profile = fast,
        eager_weights,
        "vLLM container started, waiting for model loading"
    );
    let wait = async {
        let url = format!("http://127.0.0.1:{PORT}/v1/models");
        loop {
            if let Ok(response) = client.get(&url).send().await
                && let Ok(value) = response.json::<Value>().await
                && value["data"][0]["max_model_len"] == context
            {
                return Ok(startup::now_ms());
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
    };
    tokio::pin!(wait);
    let mut poll = tokio::time::interval(Duration::from_secs(2));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let result = loop {
        tokio::select! {
            result = &mut wait => break result,
            _ = poll.tick() => startup.sample(docker, &container_id).await,
        }
    };
    startup.sample(docker, &container_id).await;
    result
}

async fn probe(client: &Client, url: &str, progress: impl Fn(&str, usize)) -> Result<()> {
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
    let completed = AtomicUsize::new(0);
    let report = |name| progress(name, completed.fetch_add(1, Ordering::Relaxed) + 1);
    let output_exists = |value: &Value| {
        value["output"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    };
    tokio::try_join!(
        async {
            ensure!(
                output_exists(&text.await.context("text probe")?),
                "text readiness probe had no output"
            );
            report("Text generation");
            Ok::<_, anyhow::Error>(())
        },
        async {
            let tool = tool.await.context("tool call probe")?;
            ensure!(
                tool["output"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["type"] == "function_call")),
                "tool readiness probe had no call"
            );
            report("Function calls");
            Ok::<_, anyhow::Error>(())
        },
        async {
            ensure!(
                output_exists(&image.await.context("image probe")?),
                "image readiness probe had no output"
            );
            report("Inline images");
            Ok::<_, anyhow::Error>(())
        }
    )?;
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
        tokio::time::timeout(Duration::from_secs(5), probe(&client, &url, |_, _| {}))
            .await
            .unwrap()
            .unwrap();
        server.abort();
    }
}
