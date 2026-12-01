pub(crate) mod fastokens;
pub(crate) mod profile;
mod startup;
mod weights;

use crate::{
    Config,
    docker::{EngineDocker, ensure_docker, path},
    runtime_image,
    startup_storage::{StartupStorage, gib, reclaim_weights},
    storage::{MODEL_DOWNLOAD_FILES, RangeTuning, RangeWindow, Storage, checked},
    telemetry::{Phase, transfer},
};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use inferic_artifacts::{Artifact, IMAGE_DOWNLOAD_BYTES, Manifest, RUNTIME_PATH};
use inferic_protocol::Report;
use profile::EngineProfile;
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

const PORT: u16 = 18765;
pub(crate) const ENGINE_NAME: &str = "inferic-engine";
pub(super) const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAb0lEQVR4nO3PAQkAAAyEwO9feoshgnABdLep8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3IPanc8OLDQitxAAAAAElFTkSuQmCC";

pub fn responses_url() -> String {
    format!("http://127.0.0.1:{PORT}/v1/responses")
}

async fn restore_runtime(
    reports: &mpsc::Sender<Report>,
    image: &str,
    root: &Path,
    ram_budget: Option<u64>,
) -> Result<(EngineDocker, Vec<String>)> {
    let preparing = Phase::start(reports, "docker", "Prepare Docker", None, None).await;
    let prepared = async {
        let (packages, tools) = tokio::join!(ensure_docker(), crate::image_store::install(root));
        packages?;
        let tools = match tools {
            Ok(bin) => Some(bin),
            Err(error) => {
                preparing.progress(Some(format!(
                    "Parallel image tools unavailable. Preparing the Docker layer store. {error:#}"
                )), None);
                None
            }
        };
        if let Some(bin) = tools.as_deref() {
            match EngineDocker::isolated(root, ram_budget, Some(bin)).await {
                Ok(docker) => return Ok(docker),
                Err(error) => preparing.progress(Some(format!(
                    "Parallel image store unavailable. Preparing the Docker layer store. {error:#}"
                )), None),
            }
        }
        match EngineDocker::isolated(root, ram_budget, None).await {
            Err(error) if ram_budget.is_some() => {
                preparing.progress(
                    Some(format!(
                        "RAM-backed Docker was unavailable. Trying the boot disk. {error:#}"
                    )),
                    None,
                );
                EngineDocker::isolated(root, None, None).await
            }
            result => result,
        }
    }
    .await
    .context("prepare Docker on the worker");
    let docker = match prepared {
        Ok(docker) => docker,
        Err(error) => {
            preparing.failed(&error).await;
            return Err(error);
        }
    };
    let store = if docker.image_store().is_some() {
        "containerd with 8 concurrent unpacks"
    } else {
        "Docker overlay2"
    };
    let placement = if docker.in_ram() {
        format!(
            "Using {store} with a {} tmpfs limit.",
            gib(ram_budget.unwrap_or_default())
        )
    } else {
        format!("Using {store} on the boot disk.")
    };
    preparing.done(Some(placement), None).await;
    let docker = if let Err(error) = runtime_image::pull(&docker, reports, image).await {
        let disk = docker.in_ram() && runtime_image::out_of_space(&error);
        if !disk && docker.image_store().is_none() {
            return Err(error);
        }
        let fallback = Phase::start(
            reports,
            "docker_fallback",
            "Switch image store for the pinned pull",
            Some(format!("{error:#}")),
            None,
        )
        .await;
        let result = async {
            docker.release().await?;
            let docker =
                EngineDocker::isolated(root, if disk { None } else { ram_budget }, None).await?;
            match runtime_image::pull(&docker, reports, image).await {
                Ok(()) => Ok(docker),
                Err(error) if docker.in_ram() && runtime_image::out_of_space(&error) => {
                    docker.release().await?;
                    let docker = EngineDocker::isolated(root, None, None).await?;
                    runtime_image::pull(&docker, reports, image).await?;
                    Ok(docker)
                }
                Err(error) => Err(error),
            }
        }
        .await;
        match result {
            Ok(docker) => {
                fallback.done(None, None).await;
                docker
            }
            Err(error) => {
                fallback.failed(&error).await;
                return Err(error);
            }
        }
    } else {
        docker
    };
    let mounts = runtime_image::prepare_patch(&docker, reports, image, root).await?;
    Ok((docker, mounts))
}

async fn restore_model(
    files: &[&Artifact],
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    urls: &BTreeMap<String, String>,
    in_ram: bool,
    metadata: bool,
) -> Result<()> {
    let total = files.iter().map(|file| file.bytes).sum();
    let target = if in_ram { "RAM" } else { "the boot disk" };
    let detail = format!("Download and verify model shards in parallel. Destination is {target}.");
    let phase = Phase::start(
        reports,
        if metadata { "model_metadata" } else { "model" },
        if metadata {
            "Download and verify model configuration and tokenizer"
        } else {
            "Download and verify model weights"
        },
        Some(detail.clone()),
        transfer(0, total, 0, files.len()),
    )
    .await;
    let written = AtomicU64::new(0);
    let tuning = RangeTuning::default();
    let mut window = RangeWindow::new();
    let tuning = &tuning;
    let written = &written;
    let mut downloads = stream::iter(files.iter().copied())
        .map(|file| async move {
            let mut previous = 0;
            storage
                .download_with_progress(file, urls.get(&file.path), root, tuning, |bytes| {
                    written.fetch_add(bytes - previous, Ordering::Relaxed);
                    previous = bytes;
                })
                .await
                .with_context(|| format!("download and verify {}", file.path))?;
            tracing::debug!(file = %file.path, bytes = file.bytes, "verified model artifact");
            Ok::<_, anyhow::Error>(())
        })
        .buffer_unordered(MODEL_DOWNLOAD_FILES);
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
            _ = ticker.tick() => {
                tuning.sample(&mut window).await;
                phase.progress(Some(format!("{detail} {}", tuning.detail())),
                    transfer(written.load(Ordering::Relaxed), total, completed, files.len()));
            }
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

pub struct Engine {
    pub docker: EngineDocker,
    pub baseline: EngineProfile,
    pub root: PathBuf,
    pub patch_mounts: Vec<String>,
    files: Vec<Artifact>,
}

impl Engine {
    pub async fn verify_weights(
        &self,
        storage: &Storage,
        reports: &mpsc::Sender<Report>,
    ) -> Result<usize> {
        let missing = stream::iter(&self.files)
            .map(|file| async move {
                let path = self.root.join(&file.path);
                let digest = file.sha256.clone();
                let valid = tokio::task::spawn_blocking(move || -> Result<bool> {
                    use sha2::{Digest, Sha256};
                    let mut input = std::fs::File::open(path)?;
                    let mut hash = Sha256::new();
                    std::io::copy(&mut input, &mut hash)?;
                    Ok(hex::encode(hash.finalize()) == digest)
                })
                .await?
                .unwrap_or(false);
                Ok::<_, anyhow::Error>((file, valid))
            })
            .buffered(4)
            .try_filter_map(|(file, valid)| async move { Ok((!valid).then_some(file)) })
            .try_collect::<Vec<_>>()
            .await?;
        if !missing.is_empty() {
            restore_model(
                &missing,
                storage,
                reports,
                &self.root,
                &BTreeMap::new(),
                self.baseline.model_in_ram,
                false,
            )
            .await?;
        }
        Ok(missing.len())
    }

    pub async fn check_serving(
        &self,
        context: u32,
        reports: &mpsc::Sender<Report>,
        client: &Client,
    ) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(60), async {
            let info: Value = client
                .get(format!("http://127.0.0.1:{PORT}/v1/models"))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            ensure!(
                info["data"][0]["max_model_len"] == context,
                "serving context limit changed"
            );
            readiness_checks(reports, "benchmark_serving", client).await
        })
        .await
        .context("serving readiness safety timeout")?
    }

    pub async fn restart(
        &self,
        config: &Config,
        profile: EngineProfile,
        reports: &mpsc::Sender<Report>,
        client: &Client,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(300);
        let phase = Phase::start(
            reports,
            "benchmark_engine",
            "Restart benchmark engine",
            None,
            None,
        )
        .await;
        let mut startup = startup::Startup::new(reports, "benchmark_engine", &phase);
        let result = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), async {
            if let Err(error) = self.docker.output(["rm", "-f", ENGINE_NAME]).await
                && !error.to_string().contains("No such container")
            {
                return Err(error);
            }
            let ready = start_engine(
                &self.docker,
                config.context,
                &self.root,
                &self.patch_mounts,
                &config.image,
                client,
                deadline,
                profile,
                &mut startup,
            )
            .await?;
            startup.finish(ready, true).await;
            readiness_checks(reports, "benchmark_engine", client).await
        })
        .await
        .context("benchmark engine startup safety timeout")?;
        match &result {
            Ok(()) => phase.done(None, None).await,
            Err(error) => phase.failed(error).await,
        }
        result
    }
}

pub async fn start(
    config: &Config,
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    manifest: Manifest,
    urls: &BTreeMap<String, String>,
) -> Result<(Engine, Vec<Artifact>)> {
    let planning = Phase::start(
        reports,
        "storage",
        "Verify release and plan storage",
        None,
        None,
    )
    .await;
    manifest.validate()?;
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
    let plan = StartupStorage::prepare(root, model_bytes, IMAGE_DOWNLOAD_BYTES).await;
    planning
        .done(
            Some(format!(
                "Release {} verified. {}",
                manifest.release, plan.detail
            )),
            None,
        )
        .await;
    let (metadata, shards): (Vec<_>, Vec<_>) = files
        .iter()
        .copied()
        .partition(|file| !file.path.ends_with(".safetensors"));
    let gate = weights::WeightGate::reset(root).await?;
    let (metadata_ready, metadata_received) = oneshot::channel();
    let model = async {
        restore_model(
            &metadata,
            storage,
            reports,
            root,
            urls,
            plan.model_in_ram,
            true,
        )
        .await?;
        weights::check_index(root, &metadata, &shards).await?;
        let _ = metadata_ready.send(());
        restore_model(
            &shards,
            storage,
            reports,
            root,
            urls,
            plan.model_in_ram,
            false,
        )
        .await?;
        gate.publish()
            .await
            .context("publish verified weight barrier")
    };
    let runtime = async {
        let runtime = restore_runtime(reports, &config.image, root, plan.layer_budget).await?;
        metadata_received
            .await
            .context("verified model metadata was not available")?;
        Ok::<_, anyhow::Error>(runtime)
    };
    tokio::pin!(model, runtime);
    let mut model_complete = false;
    let (docker, patch_mounts) = tokio::select! {
        biased;
        result = &mut model => {
            result?;
            model_complete = true;
            runtime.await?
        }
        result = &mut runtime => result?,
    };
    let model_storage = if plan.model_in_ram {
        "RAM · parallel safetensors loading in the fast profile"
    } else {
        "Boot disk · lazy safetensors loading"
    };
    let layer_storage = if docker.in_ram() {
        "RAM · dedicated Docker daemon"
    } else {
        "Boot disk · dedicated Docker daemon"
    };
    tracing::info!(
        model_in_ram = plan.model_in_ram,
        docker_layers_in_ram = docker.in_ram(),
        safetensors_strategy = if plan.model_in_ram {
            "parallel"
        } else {
            "lazy"
        },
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
    let inference = start_profiles(
        &docker,
        config,
        reports,
        root,
        &patch_mounts,
        plan.model_in_ram,
    );
    let started = if model_complete {
        inference.await
    } else {
        tokio::try_join!(&mut model, inference).map(|((), checkpoint)| checkpoint)
    };
    let baseline = match started {
        Ok(checkpoint) => checkpoint,
        Err(error) => {
            let _ = tokio::time::timeout(
                Duration::from_secs(8),
                docker.output(["rm", "-f", ENGINE_NAME]),
            )
            .await;
            return Err(error);
        }
    };
    if docker.in_ram() {
        tracing::info!("keeping vLLM image layers in tmpfs while its container is running");
    }
    let files: Vec<_> = files.into_iter().cloned().collect();
    let reclaim = if baseline.model_in_ram {
        files.clone()
    } else {
        Vec::new()
    };
    Ok((
        Engine {
            docker,
            baseline,
            files,
            root: root.to_path_buf(),
            patch_mounts,
        },
        reclaim,
    ))
}

async fn start_profiles(
    docker: &EngineDocker,
    config: &Config,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    patch_mounts: &[String],
    model_in_ram: bool,
) -> Result<EngineProfile> {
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
    let selected =
        loop {
            let (key, title, fast, gpu_checkpoint) =
                profiles.next().expect("at least one engine profile");
            let phase = Phase::start(
            reports,
            key,
            title,
            Some(if fast {
                "Fast startup with multimodal profiling skipped. Image inputs remain enabled."
            } else {
                "Fallback startup with full multimodal profiling."
            }.into()),
            None,
        )
        .await;
            let profile = EngineProfile::serving(fast, model_in_ram, gpu_checkpoint);
            let mut milestones = startup::Startup::new(reports, key, &phase);
            let result = start_engine(
                docker,
                config.context,
                root,
                patch_mounts,
                &config.image,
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
            let result = match result {
                Ok(_) => readiness_checks(reports, key, &client).await,
                Err(error) => Err(error),
            };
            match result {
                Ok(()) => {
                    phase
                        .done(
                            Some("The vLLM model endpoint passed readiness checks.".into()),
                            None,
                        )
                        .await;
                    break profile;
                }
                Err(error) => {
                    let error = engine_error(docker, error).await;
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
    Ok(selected)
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

async fn readiness_checks(
    reports: &mpsc::Sender<Report>,
    key: &str,
    client: &Client,
) -> Result<()> {
    let checks = Phase::start(
        reports,
        &format!("{key}/probes"),
        "Run inference readiness checks",
        Some("Verify text generation, function calls, and inline images.".into()),
        transfer(0, 0, 0, 3),
    )
    .await;
    if let Err(error) = probe(client, &responses_url(), |name, count| {
        checks.progress(Some(format!("{name} passed.")), transfer(0, 0, count, 3));
    })
    .await
    {
        let error = error.context("vLLM startup probes failed");
        checks.failed(&error).await;
        return Err(error);
    }
    checks
        .done(
            Some("Text, function calls, and inline images passed.".into()),
            transfer(0, 0, 3, 3),
        )
        .await;
    Ok(())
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

async fn start_engine(
    docker: &EngineDocker,
    context: u32,
    root: &Path,
    patch_mounts: &[String],
    image: &str,
    client: &Client,
    deadline: Instant,
    profile: EngineProfile,
    startup: &mut startup::Startup<'_>,
) -> Result<u64> {
    let fast = profile.skip_mm_profiling;
    let model_in_ram = profile.model_in_ram;
    let gpu_checkpoint = profile.gpu_checkpoint;
    let volume = format!("{}:/model:ro", path(&root.join("model"))?);
    let cache = format!(
        "{}:{}",
        path(&root.join("handoff-kv"))?,
        crate::gpu_checkpoint::MOUNT
    );
    let weight_barrier = format!(
        "{}:{}:ro",
        path(&root.join(weights::DIRECTORY))?,
        weights::MOUNT
    );
    let context_limit = context.to_string();
    let profile_flags = profile.flags();
    let evidence = root.join("engine-profile");
    tokio::fs::create_dir_all(&evidence).await?;
    match tokio::fs::remove_file(evidence.join("resolved.json")).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let evidence_mount = format!("{}:/inferic-profile", path(&evidence)?);
    let fastokens_mount = format!("{}:/inferic-fastokens:ro", path(&root.join("fastokens"))?);
    let port = PORT.to_string();
    let mut args = vec![
        "run",
        "--pull=never",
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
        "VLLM_LOG_STATS_INTERVAL=2",
        "-e",
        "VLLM_USE_DEEP_GEMM=0",
        "-v",
        &volume,
        "-v",
        &cache,
        "-v",
        &weight_barrier,
        "-v",
        &evidence_mount,
        "-e",
        if profile.fastokens {
            "PYTHONPATH=/inferic-fastokens:/inferic-startup:/inferic-kv"
        } else {
            "PYTHONPATH=/inferic-startup:/inferic-kv"
        },
    ];
    if profile.fastokens {
        args.extend(["-e", "VLLM_USE_FASTOKENS=1", "-v", &fastokens_mount]);
    }
    for mount in patch_mounts {
        args.extend(["-v", mount]);
    }
    let parallel_weights = fast && model_in_ram;
    args.extend([
        image,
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
        if model_in_ram && !parallel_weights {
            "eager"
        } else {
            "lazy"
        },
        "--max-num-seqs",
        "4",
        "--reasoning-parser",
        "qwen3",
        "--enable-auto-tool-choice",
        "--tool-call-parser",
        "qwen3_coder",
        "--enable-chunked-prefill",
        "--cudagraph-metrics",
        "--no-enable-log-requests",
        "--limit-mm-per-prompt",
        r#"{"image":4,"video":0,"audio":0}"#,
    ]);
    args.extend(profile_flags.iter().map(String::as_str));
    if parallel_weights {
        args.extend([
            "--model-loader-extra-config",
            r#"{"enable_multithread_load":true,"num_threads":4}"#,
        ]);
    }
    if fast {
        args.push("--skip-mm-profiling");
    }
    if gpu_checkpoint {
        args.extend(["--kv-transfer-config", crate::gpu_checkpoint::TRANSFER]);
    }
    startup.launch(startup::now_ms()).await;
    let container_id = docker.output(args).await?;
    startup.container_started(startup::now_ms()).await;
    tracing::info!(
        container_id,
        fast_profile = fast,
        parallel_weights,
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
