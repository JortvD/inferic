use crate::{
    Config,
    docker::{IMAGE_TAG, docker, docker_output, ensure_docker, path},
    phase,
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
use tokio::{fs, process::Command, sync::mpsc};

const PORT: u16 = 18765;
const KV_CACHE_BYTES: u64 = 34 * 1024 * 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;
const ENGINE_NAME: &str = "inferic-engine";
const FAST_COMPILATION: &str = r#"{"mode":"NONE","cudagraph_mode":"FULL_DECODE_ONLY","decode_cudagraph_capture_request_sizes":[1,2,4]}"#;
const COMPILED: &str =
    r#"{"cudagraph_mode":"FULL_DECODE_ONLY","decode_cudagraph_capture_request_sizes":[1,2,4]}"#;
pub(super) const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAb0lEQVR4nO3PAQkAAAyEwO9feoshgnABdLep8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3IPanc8OLDQitxAAAAAElFTkSuQmCC";

pub fn responses_url() -> String {
    format!("http://127.0.0.1:{PORT}/v1/responses")
}

fn tmpfs_size(bytes: u64, meminfo: &str) -> Option<u64> {
    let available = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)?;
    let size = bytes.checked_add(64 * 1024 * 1024)?;
    (available >= size.checked_add(32 * GIB)?).then_some(size)
}

async fn mount_model_tmpfs(root: &Path, bytes: u64) -> bool {
    let Ok(meminfo) = fs::read_to_string("/proc/meminfo").await else {
        return false;
    };
    let Some(size) = tmpfs_size(bytes, &meminfo) else {
        return false;
    };
    let directory = root.join("model");
    let result = async {
        fs::create_dir_all(&directory).await?;
        let status = Command::new("mount")
            .kill_on_drop(true)
            .args([
                "-t",
                "tmpfs",
                "-o",
                &format!("size={size},mode=0755,nosuid,nodev,noexec"),
                "tmpfs",
            ])
            .arg(&directory)
            .status()
            .await?;
        ensure!(status.success(), "mount exited with {status}");
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = &result {
        tracing::warn!(%error, "using boot disk for model weights");
    }
    result.is_ok()
}

async fn import_runtime(
    storage: &Storage,
    artifact: &Artifact,
    url: Option<&String>,
    root: &Path,
) -> Result<()> {
    if artifact.range_sha256.is_empty() {
        tokio::try_join!(
            ensure_docker(WorkerMode::Infer),
            storage.download(artifact, url, root)
        )?;
        let archive = root.join(RUNTIME_PATH);
        docker(["load", "-i", path(&archive)?]).await?;
        fs::remove_file(archive).await?;
    } else {
        ensure_docker(WorkerMode::Infer).await?;
        let mut loader = Command::new("docker")
            .args(["load", "--quiet"])
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = loader.stdin.take().context("Docker import has no stdin")?;
        storage.transfer(artifact, url, &mut stdin).await?;
        drop(stdin);
        let status = loader.wait().await?;
        ensure!(status.success(), "Docker import failed ({status})");
    }
    Ok(())
}

pub async fn start(
    config: &Config,
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    manifest: Manifest,
    urls: &BTreeMap<String, String>,
) -> Result<()> {
    manifest.validate()?;
    let started = Instant::now();
    let runtime = manifest
        .files
        .iter()
        .find(|file| file.path == RUNTIME_PATH)
        .context("artifact manifest has no runtime archive")?;
    let model = async {
        let mut files: Vec<_> = manifest
            .files
            .iter()
            .filter(|file| file.path != RUNTIME_PATH)
            .collect();
        files.sort_unstable_by_key(|file| Reverse(file.bytes));
        let bytes = files.iter().map(|file| file.bytes).sum();
        let in_ram = mount_model_tmpfs(root, bytes).await;
        stream::iter(files)
            .map(|file| async move {
                storage
                    .download(file, urls.get(&file.path), root)
                    .await
                    .with_context(|| format!("download and verify {}", file.path))
            })
            .buffer_unordered(4)
            .try_for_each(|()| async { Ok(()) })
            .await?;
        let name = if in_ram {
            "model_to_ram"
        } else {
            "model_to_disk"
        };
        phase(reports, name, started.elapsed(), Some(bytes)).await;
        Ok::<_, anyhow::Error>(())
    };
    let image = async {
        import_runtime(storage, runtime, urls.get(RUNTIME_PATH), root)
            .await
            .context("restore the staged vLLM runtime")?;
        phase(
            reports,
            "runtime_transfer_and_import",
            started.elapsed(),
            Some(runtime.bytes),
        )
        .await;
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(model, image)?;
    phase(reports, "artifacts_ready", started.elapsed(), None).await;

    let client = super::client(false)?;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(300);
    let profile = match start_engine(config.context, root, &client, deadline, true).await {
        Ok(()) => "engine_start_fast",
        Err(error) if started.elapsed() < Duration::from_secs(90) => {
            tracing::warn!(%error, "fast vLLM startup failed; trying the compiled profile");
            phase(reports, "fast_engine_retry", started.elapsed(), None).await;
            let _ = Command::new("docker")
                .kill_on_drop(true)
                .args(["rm", "-f", ENGINE_NAME])
                .output()
                .await?;
            start_engine(config.context, root, &client, deadline, false)
                .await
                .with_context(|| {
                    format!("compiled retry after fast vLLM startup failed ({error:#})")
                })?;
            "engine_start_compiled"
        }
        Err(error) => return Err(error),
    };
    phase(reports, profile, started.elapsed(), None).await;
    let started = Instant::now();
    probe(&client, &responses_url()).await?;
    phase(reports, "readiness_probes", started.elapsed(), None).await;
    Ok(())
}

async fn start_engine(
    context: u32,
    root: &Path,
    client: &Client,
    deadline: Instant,
    fast: bool,
) -> Result<()> {
    let volume = format!("{}:/model:ro", path(&root.join("model"))?);
    docker([
        "run",
        "--detach",
        "--rm",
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
        "lazy",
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
            docker_output(["inspect", "--format", "{{.State.Running}}", ENGINE_NAME]).await?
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
    let (text, tool, image) = tokio::try_join!(text, tool, image)?;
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

    #[test]
    fn tmpfs_leaves_headroom_for_docker_and_the_engine() {
        assert!(tmpfs_size(29 * GIB, "MemAvailable: 70000000 kB").is_some());
        assert!(tmpfs_size(29 * GIB, "MemAvailable: 60000000 kB").is_none());
        assert!(tmpfs_size(29 * GIB, "MemFree: 70000000 kB").is_none());
    }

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
