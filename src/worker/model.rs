use super::{
    Config,
    storage::{self, Storage, checked, retry},
};
use crate::{
    artifacts::{Artifact, Manifest, RUNTIME_PATH},
    protocol::{Report, StageStep, Transfer},
};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tokio::{fs, io::AsyncWriteExt, process::Command, sync::mpsc};

const IMAGE_TAG: &str = "inferic-vllm:0.34.0";
const PORT: u16 = 18765;
const KV_CACHE_BYTES: u64 = 34 * 1024 * 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;
const ENGINE_NAME: &str = "inferic-engine";
const FAST_COMPILATION: &str = r#"{"mode":"NONE","cudagraph_mode":"FULL_DECODE_ONLY","decode_cudagraph_capture_request_sizes":[1,2,4]}"#;
const COMPILED: &str =
    r#"{"cudagraph_mode":"FULL_DECODE_ONLY","decode_cudagraph_capture_request_sizes":[1,2,4]}"#;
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
    let image = root.join(RUNTIME_PATH);
    stage_progress(reports, StageStep::PrepareRuntime, None).await;
    ensure_docker(true).await.context("prepare staging tools")?;
    prepare_image(config, root)
        .await
        .context("prepare the vLLM runtime image")?;
    docker(["save", "-o", path(&image)?, IMAGE_TAG]).await?;
    pack_runtime(image.clone()).await?;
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
    let bytes = fs::metadata(&file).await?.len();
    let path = path(file.strip_prefix(root)?)?.to_owned();
    let (sha256, range_sha256) = if path == RUNTIME_PATH {
        storage::range_digests(file).await?
    } else {
        (storage::digest(file).await?, Vec::new())
    };
    Ok(Artifact {
        bytes,
        path,
        sha256,
        range_sha256,
    })
}

async fn pack_runtime(archive: PathBuf) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        use flate2::{Compression, write::GzEncoder};
        use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};

        let mut source = std::fs::File::open(&archive)?;
        let size = source.metadata()?.len();
        if size == 0 {
            return Ok(());
        }
        const SAMPLE_BYTES: u64 = 1024 * 1024;
        let sample_size = size.min(SAMPLE_BYTES);
        let samples = (size / sample_size).min(8);
        let mut raw = vec![0; sample_size as usize];
        let mut packed = 0;
        for index in 0..samples {
            let offset = (size - sample_size) / samples.saturating_sub(1).max(1) * index;
            source.seek(SeekFrom::Start(offset))?;
            source.read_exact(&mut raw)?;
            let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(&raw)?;
            packed += encoder.finish()?.len() as u64;
        }
        if packed * 100 >= sample_size * samples * 90 {
            return Ok(());
        }
        source.rewind()?;
        let temporary = archive.with_extension("gzip.partial");
        let writer =
            BufWriter::with_capacity(SAMPLE_BYTES as usize, std::fs::File::create(&temporary)?);
        let mut encoder = GzEncoder::new(writer, Compression::fast());
        std::io::copy(
            &mut BufReader::with_capacity(SAMPLE_BYTES as usize, source),
            &mut encoder,
        )?;
        encoder.finish()?.flush()?;
        if std::fs::metadata(&temporary)?.len() < size - size / 20 {
            std::fs::rename(temporary, archive)?;
        } else {
            std::fs::remove_file(temporary)?;
        }
        Ok(())
    })
    .await?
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

async fn package_missing(command: &str) -> Result<bool> {
    match Command::new(command).arg("--version").output().await {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error).with_context(|| format!("run {command} --version")),
        Ok(output) => {
            ensure!(
                output.status.success(),
                "{command} --version exited with {}",
                output.status
            );
            Ok(false)
        }
    }
}

async fn ensure_docker(staging: bool) -> Result<()> {
    let mut packages = Vec::new();
    if package_missing("docker").await? {
        packages.push("docker.io");
    }
    if staging && package_missing("patch").await? {
        packages.push("patch");
    }
    if !packages.is_empty() {
        let mut install = vec!["install", "-y"];
        install.extend_from_slice(&packages);
        for args in [&["update", "-qq"][..], install.as_slice()] {
            let status = Command::new("apt-get")
                .kill_on_drop(true)
                .env("DEBIAN_FRONTEND", "noninteractive")
                .args(["-o", "DPkg::Lock::Timeout=60"])
                .args(args)
                .status()
                .await
                .context("run apt-get")?;
            ensure!(
                status.success(),
                "apt-get {} failed with {status} while preparing {}",
                args[0],
                packages.join(", ")
            );
        }
    }
    if docker_output(["version", "--format", "{{.Server.Version}}"])
        .await
        .is_err()
    {
        let status = Command::new("systemctl")
            .kill_on_drop(true)
            .args(["start", "docker"])
            .status()
            .await?;
        ensure!(status.success(), "could not start Docker ({status})");
    }
    Ok(())
}

async fn import_runtime(
    storage: &Storage,
    artifact: &Artifact,
    url: Option<&String>,
    root: &Path,
) -> Result<()> {
    if artifact.range_sha256.is_empty() {
        tokio::try_join!(ensure_docker(false), storage.download(artifact, url, root))?;
        let archive = root.join(RUNTIME_PATH);
        docker(["load", "-i", path(&archive)?]).await?;
        fs::remove_file(archive).await?;
    } else {
        ensure_docker(false).await?;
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
    async fn staged_runtime_compression_preserves_bytes_and_range_digests() {
        use std::io::Read;

        let archive =
            std::env::temp_dir().join(format!("inferic-runtime-{}.tar", uuid::Uuid::new_v4()));
        let raw = vec![7; 2 * 1024 * 1024];
        fs::write(&archive, &raw).await.unwrap();
        pack_runtime(archive.clone()).await.unwrap();
        let encoded = fs::read(&archive).await.unwrap();
        assert!(encoded.len() < raw.len() / 10);
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(encoded.as_slice())
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, raw);
        let (digest, ranges) = storage::range_digests(archive.clone()).await.unwrap();
        assert_eq!(ranges, [digest]);
        fs::remove_file(archive).await.unwrap();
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
