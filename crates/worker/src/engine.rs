pub(crate) mod metrics;
pub(crate) mod profile;
mod runtime_cache;
mod startup;
mod weights;

use crate::{
    Config,
    docker::{EngineDocker, ensure_docker, path},
    hub::{self, Hub},
    runtime_image,
    startup_storage::{StartupStorage, gib, reclaim_weights},
    storage::checked,
    telemetry::{Phase, transfer},
};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use inferic_artifacts::{Artifact, IMAGE_DOWNLOAD_BYTES, Manifest, RUNTIME_PATH};
use inferic_protocol::control::WORKER_STARTUP_TIMEOUT_SECS;
use inferic_protocol::{EngineCapacity, Report};
use profile::{EngineProfile, Graphs, Speculation};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, watch};

const PORT: u16 = 18765;
pub(crate) const ENGINE_NAME: &str = "inferic-engine";
pub(super) const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAb0lEQVR4nO3PAQkAAAyEwO9feoshgnABdLep8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3IPanc8OLDQitxAAAAAElFTkSuQmCC";

pub fn chat_url() -> String {
    format!("http://127.0.0.1:{PORT}/v1/chat/completions")
}

pub fn responses_url() -> String {
    format!("http://127.0.0.1:{PORT}/v1/responses")
}

pub fn messages_url() -> String {
    format!("http://127.0.0.1:{PORT}/v1/messages")
}

pub async fn gpu_platform() -> Option<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new("nvidia-smi")
            .args([
                "--query-gpu=name,compute_cap,driver_version",
                "--format=csv,noheader",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let gpu = String::from_utf8(output.stdout).ok()?;
    let gpu = gpu.trim();
    (output.status.success() && !gpu.is_empty()).then(|| gpu.to_owned())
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
    hub: &Hub,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    in_ram: bool,
    metadata: bool,
) -> Result<()> {
    let total = files.iter().map(|file| file.bytes).sum();
    let target = if in_ram { "RAM tmpfs" } else { "the boot disk" };
    let detail = format!(
        "Hugging Face → {target} · up to {} file jobs, {} active connections and {} ranges per file. {}s per range attempt.",
        hub.files,
        hub.connection_limit,
        hub.ranges_per_file,
        hub::RANGE_DEADLINE.as_secs(),
    );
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
    let received = &AtomicU64::new(0);
    let mut downloads = stream::iter(files.iter().copied())
        .map(|file| async move {
            hub.download(file, root, received)
                .await
                .with_context(|| format!("download and verify {}", file.path))
        })
        .buffer_unordered(hub.files);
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
                phase.progress(Some(detail.clone()),
                    transfer(received.load(Ordering::Relaxed).min(total), total, completed, files.len()));
            }
        }
    }
    phase
        .done(
            Some(format!(
                "Pinned Hugging Face model files verified in {target}."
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
    pub(super) runtime_cache: Option<PathBuf>,
    files: Vec<Artifact>,
}

impl Engine {
    pub async fn measured_capacity(&self, client: &Client) -> EngineCapacity {
        EngineCapacity {
            kv_capacity_tokens: metrics::live_metrics(client)
                .await
                .and_then(|sample| sample.engine.kv_capacity_tokens),
            max_num_seqs: self.baseline.max_num_seqs,
        }
    }

    async fn resize_for_cache(
        &mut self,
        config: &Config,
        reports: &mpsc::Sender<Report>,
        client: &Client,
    ) -> Result<()> {
        let Some(tokens) = self.measured_capacity(client).await.kv_capacity_tokens else {
            return Ok(());
        };
        let slots = EngineCapacity::coding_slots(tokens)
            .min(u64::from(self.baseline.prefill_budget / 3)) as u32;
        if slots <= self.baseline.max_num_seqs {
            return Ok(());
        }
        let expanded = EngineProfile {
            max_num_seqs: slots,
            ..self.baseline
        };
        let resize = async {
            self.restart_with_phase(
                config,
                expanded,
                None,
                reports,
                client,
                (
                    "engine_resize",
                    "Expand vLLM sequence slots for measured KV capacity",
                ),
            )
            .await?;
            verify_serving_profile(&self.root, expanded).await
        };
        match tokio::time::timeout(Duration::from_secs(180), resize).await {
            Ok(Ok(())) => {
                self.baseline = expanded;
                self.runtime_cache = None;
                Ok(())
            }
            outcome => {
                let reason = match outcome {
                    Ok(Err(error)) => format!("{error:#}"),
                    Err(_) => "the resized engine exceeded its three-minute startup budget".into(),
                    Ok(Ok(())) => unreachable!(),
                };
                self.restart_with_phase(
                    config,
                    self.baseline,
                    None,
                    reports,
                    client,
                    (
                        "engine_resize_fallback",
                        "Restore the profiled vLLM sequence slots",
                    ),
                )
                .await
                .with_context(|| {
                    format!("could not restore the profiled engine after resizing failed: {reason}")
                })?;
                let phase = Phase::start(
                    reports,
                    "sequence_sizing",
                    "Size worker sequence slots",
                    None,
                    None,
                )
                .await;
                phase
                    .skipped(format!(
                        "Kept {} sequence slots after resizing failed: {reason}",
                        self.baseline.max_num_seqs
                    ))
                    .await;
                Ok(())
            }
        }
    }

    pub async fn verify_weights(&self, reports: &mpsc::Sender<Report>) -> Result<usize> {
        let missing = stream::iter(&self.files)
            .map(|file| async move {
                let valid = hub::verify_file(&self.root.join(&file.path), file).await?;
                Ok::<_, anyhow::Error>((file, valid))
            })
            .buffered(4)
            .try_filter_map(|(file, valid)| async move { Ok((!valid).then_some(file)) })
            .try_collect::<Vec<_>>()
            .await?;
        if !missing.is_empty() {
            let hub = Hub::new(self.baseline.model_in_ram)?;
            restore_model(
                &missing,
                &hub,
                reports,
                &self.root,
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
            ensure!(
                serving_context(client).await? == context,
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
        context: Option<u32>,
        reports: &mpsc::Sender<Report>,
        client: &Client,
    ) -> Result<()> {
        self.restart_with_phase(
            config,
            profile,
            context,
            reports,
            client,
            ("benchmark_engine", "Restart benchmark engine"),
        )
        .await
    }

    pub async fn restart_serving(
        &self,
        config: &Config,
        reports: &mpsc::Sender<Report>,
        client: &Client,
        oom: bool,
    ) -> Result<EngineProfile> {
        let profile = if oom && self.baseline.gpu_memory_percent.is_some() {
            tracing::warn!(
                kv_bytes = self.baseline.kv_bytes,
                "retrying vLLM with QuickDecode and the fixed KV cache budget after OOM"
            );
            self.baseline.fixed_kv_fallback()
        } else {
            self.baseline
        };
        self.restart_with_phase(
            config,
            profile,
            None,
            reports,
            client,
            ("recovery_engine", "Restart inference engine"),
        )
        .await?;
        Ok(profile)
    }

    async fn restart_with_phase(
        &self,
        config: &Config,
        profile: EngineProfile,
        context: Option<u32>,
        reports: &mpsc::Sender<Report>,
        client: &Client,
        (key, title): (&'static str, &'static str),
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(300);
        let phase = Phase::start(reports, key, title, None, None).await;
        let mut startup = startup::Startup::new(reports, key, &phase);
        let result = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), async {
            if let Err(error) = self.docker.output(["rm", "-f", ENGINE_NAME]).await
                && !error.to_string().contains("No such container")
            {
                return Err(error);
            }
            let ready = start_engine(
                &self.docker,
                context,
                &self.root,
                &self.patch_mounts,
                &config.image,
                client,
                profile,
                if profile == self.baseline {
                    self.runtime_cache.as_deref()
                } else {
                    None
                },
                &mut startup,
            )
            .await?;
            startup.finish(ready, true).await;
            readiness_checks(reports, key, client).await
        })
        .await
        .context("vLLM restart exceeded the startup deadline")
        .and_then(|result| result);
        match &result {
            Ok(()) => phase.done(None, None).await,
            Err(error) => phase.failed(error).await,
        }
        result
    }
}

pub async fn start(
    config: &Config,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    manifest: Manifest,
    client: &Client,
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
    let hub = Hub::new(plan.model_in_ram)?;
    let gate = weights::WeightGate::reset(root).await?;
    let (metadata_ready, metadata_received) = oneshot::channel();
    let (weights_verified, weights_ready) = watch::channel(false);
    let model = async {
        restore_model(&metadata, &hub, reports, root, plan.model_in_ram, true).await?;
        weights::check_index(root, &metadata, &shards).await?;
        let _ = metadata_ready.send(());
        restore_model(&shards, &hub, reports, root, plan.model_in_ram, false).await?;
        gate.publish()
            .await
            .context("publish verified weight barrier")?;
        weights_verified.send_replace(true);
        Ok::<(), anyhow::Error>(())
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
        client,
        weights_ready,
    );
    let started = if model_complete {
        inference.await
    } else {
        tokio::try_join!(&mut model, inference).map(|((), checkpoint)| checkpoint)
    };
    let (baseline, runtime_cache) = match started {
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
    let mut engine = Engine {
        docker,
        baseline,
        files,
        root: root.to_path_buf(),
        patch_mounts,
        runtime_cache,
    };
    if config.automatic_capacity {
        engine.resize_for_cache(config, reports, client).await?;
    }
    Ok((engine, reclaim))
}

#[expect(
    clippy::too_many_arguments,
    reason = "The engine profile selection needs the launch inputs and the verified weight signal."
)]
async fn start_profiles(
    docker: &EngineDocker,
    config: &Config,
    reports: &mpsc::Sender<Report>,
    root: &Path,
    patch_mounts: &[String],
    model_in_ram: bool,
    client: &Client,
    mut weights_ready: watch::Receiver<bool>,
) -> Result<(EngineProfile, Option<PathBuf>)> {
    let gpu_memory = crate::resources::gpu().await.map(|(_, _, total)| total);
    let mut tuned = EngineProfile::tuned(model_in_ram);
    if config.capacity.kv_cache_gib == 0 {
        tuned.gpu_memory_percent = Some(profile::AUTO_GPU_MEMORY_PERCENT);
        // Include image encoder workspace when sizing the KV pool.
        tuned.skip_mm_profiling = false;
    }
    let quick = tuned.fixed_kv_fallback();
    let mixed = tuned.with_capacity(config.capacity, gpu_memory);
    let cache = runtime_cache::RuntimeCache::new(config, mixed, root, client).await;
    let restored = if let Some(cache) = &cache {
        cache.restore(reports).await
    } else {
        false
    };
    let startup_budget = Duration::from_secs(300);
    let mut deadline = (*weights_ready.borrow()).then(|| Instant::now() + startup_budget);
    let mut profiles = [
        (
            "engine_mtp",
            "Start vLLM with mixed CUDA graphs and fixed MTP depth 2",
            tuned,
        ),
        (
            "engine_quick",
            "Start QuickDecode with fixed MTP depth 2",
            quick,
        ),
        (
            "engine_fast",
            "Start vLLM with the fast profile",
            EngineProfile::serving(true, model_in_ram, true),
        ),
        (
            "engine_full_profile",
            "Start QuickDecode with full multimodal profiling",
            EngineProfile {
                graphs: Graphs::QuickDecode,
                ..EngineProfile::serving(false, model_in_ram, true)
            },
        ),
        (
            "engine_recompute",
            "Start vLLM with token replay only",
            EngineProfile {
                graphs: Graphs::QuickDecode,
                ..EngineProfile::serving(false, model_in_ram, false)
            },
        ),
    ]
    .into_iter()
    .map(|(key, title, profile)| {
        (
            key,
            title,
            profile.with_capacity(config.capacity, gpu_memory),
        )
    })
    .peekable();
    let selected =
        loop {
            let (key, title, profile) = profiles.next().expect("at least one engine profile");
            let phase = Phase::start(
            reports,
            key,
            title,
            Some(if profile.skip_mm_profiling {
                "Fast startup with multimodal profiling skipped. Image inputs remain enabled."
            } else {
                "Profile multimodal memory before serving."
            }.into()),
            None,
        )
        .await;
            let mut milestones = startup::Startup::new(reports, key, &phase);
            let attempt_cache = cache.as_ref().filter(|_| profile == mixed);
            let (result, attempt_deadline) = {
                let mut launch = Box::pin(start_engine(
                    docker,
                    None,
                    root,
                    patch_mounts,
                    &config.image,
                    client,
                    profile,
                    attempt_cache.map(runtime_cache::RuntimeCache::directory),
                    &mut milestones,
                ));

                // Launch while the worker fetches the shards. Compilation and
                // graph capture get their own budget after the weight barrier.
                let early = if deadline.is_none() {
                    tokio::select! {
                        biased;
                        verified = weights_ready.wait_for(|ready| *ready) => {
                            verified.context("model weights were not verified")?;
                            deadline = Some(Instant::now() + startup_budget);
                            None
                        }
                        result = &mut launch => Some(result),
                    }
                } else {
                    None
                };
                let attempt_deadline = deadline.map(|deadline| {
                    if profile == mixed {
                        deadline - Duration::from_secs(90)
                    } else {
                        deadline
                    }
                });
                let result = if let Some(result) = early {
                    result
                } else {
                    tokio::time::timeout_at(
                        attempt_deadline.expect("engine startup deadline").into(),
                        launch,
                    )
                    .await
                    .context("vLLM startup attempt timed out")
                    .and_then(|result| result)
                };
                (result, attempt_deadline)
            };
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
                Ok(_) => {
                    let readiness_deadline =
                        attempt_deadline.unwrap_or_else(|| Instant::now() + startup_budget);
                    tokio::time::timeout_at(readiness_deadline.into(), async {
                        verify_serving_profile(root, profile).await?;
                        readiness_checks(reports, key, client).await
                    })
                    .await
                    .context("vLLM readiness checks timed out")
                    .and_then(|result| result)
                }
                Err(error) => Err(error),
            };
            match result {
                Ok(()) => {
                    phase
                        .done(Some(kv_readiness_summary(root, profile).await), None)
                        .await;
                    break profile;
                }
                Err(error) => {
                    let error = engine_error(docker, error).await;
                    let retry = profiles.peek().is_some()
                        && deadline.is_none_or(|deadline| Instant::now() < deadline);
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
                    if let Some(cache) = attempt_cache {
                        let _ = cache.clear().await;
                    }
                }
            }
        };
    let cache = cache.filter(|_| selected == mixed);
    let directory = cache.as_ref().map(|cache| cache.directory().to_path_buf());
    if let Some(cache) = cache.filter(|_| !restored) {
        cache.publish(reports.clone());
    }
    Ok((selected, directory))
}

async fn kv_readiness_summary(root: &Path, profile: EngineProfile) -> String {
    let sizing = profile.gpu_memory_percent.map_or_else(
        || format!("fixed budget of {} MiB", profile.kv_bytes >> 20),
        |percent| format!("automatic with a {percent}% GPU memory target"),
    );
    let cache_blocks = tokio::fs::read(root.join("engine-profile/resolved.json"))
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|snapshot| snapshot["kv_blocks"].as_u64())
        .map_or_else(String::new, |blocks| {
            format!(" Available KV blocks: {blocks}.")
        });
    format!("The vLLM model endpoint passed readiness checks. KV sizing is {sizing}.{cache_blocks}")
}

async fn verify_serving_profile(root: &Path, profile: EngineProfile) -> Result<()> {
    let Speculation::Fixed(depth) = profile.speculation else {
        return Ok(());
    };
    let snapshot = tokio::fs::read(root.join("engine-profile/resolved.json"))
        .await
        .context("read vLLM runtime profile for startup verification")?;
    let resolved = serde_json::from_slice(&snapshot)
        .context("parse vLLM runtime profile for startup verification")?;
    verify_fixed_mtp(profile, depth, &resolved)
}

fn verify_fixed_mtp(profile: EngineProfile, depth: u8, resolved: &Value) -> Result<()> {
    let connector = profile
        .gpu_checkpoint
        .then_some("InfericOffloadingConnector");
    for (field, expected) in [
        ("mtp_depth", json!(depth)),
        ("speculation_method", json!("mtp")),
        ("adaptive_verification", json!(false)),
        ("graph_mode", json!(profile.graph_mode())),
        ("handoff_connector", json!(connector)),
    ] {
        let actual = &resolved[field];
        ensure!(
            *actual == expected,
            "vLLM runtime profile mismatch for {field}: expected {expected}, reported {actual}"
        );
    }
    if profile.graphs == Graphs::CompiledDecode {
        let actual = &resolved["compile_mode"];
        ensure!(
            *actual == "VLLM_COMPILE",
            "vLLM runtime profile mismatch for compile_mode: expected VLLM_COMPILE, reported {actual}"
        );
    }

    // The target verifies one new token and each draft token per request.
    let tokens_per_request = 1 + u32::from(depth);
    let expected: Vec<_> = profile
        .decode_capture_request_sizes()
        .into_iter()
        .map(|requests| json!(requests * tokens_per_request))
        .collect();
    let actual = &resolved["capture_token_counts"];
    ensure!(
        actual
            .as_array()
            .is_some_and(|counts| expected.iter().all(|count| counts.contains(count))),
        "vLLM runtime profile mismatch for capture_token_counts: expected at least {}, reported {actual}",
        Value::Array(expected)
    );
    let compilation = profile.compilation();
    if let Some(prefill) = compilation["prefill_cudagraph_capture_token_sizes"].as_array() {
        let actual = &resolved["prefill_capture_token_counts"];
        ensure!(
            actual
                .as_array()
                .is_some_and(|counts| prefill.iter().all(|count| counts.contains(count))),
            "vLLM runtime profile mismatch for prefill_capture_token_counts: expected at least {}, reported {actual}",
            Value::Array(prefill.clone())
        );
    }
    Ok(())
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
        Some("Verify Responses text, function calls, inline images, and Chat checkpoints.".into()),
        transfer(0, 0, 0, 4),
    )
    .await;
    let probes = async {
        probe(client, &responses_url(), |name, count| {
            checks.progress(Some(format!("{name} passed.")), transfer(0, 0, count, 4));
        })
        .await?;
        probe_chat(client, &chat_url())
            .await
            .context("Chat checkpoint probe")
    };
    if let Err(error) = probes.await {
        let error = error.context("vLLM startup probes failed");
        checks.failed(&error).await;
        return Err(error);
    }
    checks
        .done(
            Some("Responses and Chat checkpoint probes passed.".into()),
            transfer(0, 0, 4, 4),
        )
        .await;
    Ok(())
}

async fn engine_error(docker: &EngineDocker, error: anyhow::Error) -> anyhow::Error {
    match docker.logs(ENGINE_NAME).await {
        Some(log) if !log.is_empty() => anyhow::anyhow!("{error:#}\n\nvLLM startup log:\n{log}"),
        _ => error,
    }
}

#[derive(Debug)]
pub(crate) struct GpuOom {
    exit_code: String,
    docker_killed: bool,
}

impl std::fmt::Display for GpuOom {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let source = if self.docker_killed {
            "Docker recorded an out-of-memory kill of vLLM"
        } else {
            "vLLM exited after reporting CUDA out of memory"
        };
        write!(formatter, "{source} (exit code {})", self.exit_code)
    }
}

impl std::error::Error for GpuOom {}

fn cuda_allocation_failed(log: &str) -> bool {
    log.lines().any(|line| {
        line.contains("torch.OutOfMemoryError: CUDA out of memory")
            || line.contains("RuntimeError: CUDA out of memory")
    })
}

pub async fn wait_for_exit(docker: &EngineDocker) -> anyhow::Error {
    let exit_code = match docker.output(["wait", ENGINE_NAME]).await {
        Ok(code) => code,
        Err(error) => return error.context("lost the Docker connection while monitoring vLLM"),
    };
    let oom = tokio::time::timeout(
        Duration::from_secs(2),
        docker.output(["inspect", "--format", "{{.State.OOMKilled}}", ENGINE_NAME]),
    )
    .await;
    let docker_killed = matches!(oom, Ok(Ok(status)) if status == "true");
    if docker_killed
        || (exit_code != "0"
            && docker
                .startup_logs(ENGINE_NAME)
                .await
                .as_deref()
                .is_some_and(cuda_allocation_failed))
    {
        GpuOom {
            exit_code,
            docker_killed,
        }
        .into()
    } else {
        anyhow::anyhow!("vLLM container exited while serving (exit code {exit_code})")
    }
}

pub async fn serving_context(client: &Client) -> Result<u32> {
    let models: Value = client
        .get(format!("http://127.0.0.1:{PORT}/v1/models"))
        .timeout(Duration::from_secs(40))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    resolved_context(&models).context("vLLM did not report a valid context window")
}

fn resolved_context(models: &Value) -> Option<u32> {
    models["data"][0]["max_model_len"]
        .as_u64()
        .and_then(|limit| u32::try_from(limit).ok())
        .filter(|limit| *limit != 0)
}

#[expect(
    clippy::too_many_arguments,
    reason = "The engine launch uses explicit runtime, model, and readiness inputs."
)]
async fn start_engine(
    docker: &EngineDocker,
    context: Option<u32>,
    root: &Path,
    patch_mounts: &[String],
    image: &str,
    client: &Client,
    profile: EngineProfile,
    runtime_cache: Option<&Path>,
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
    let context_limit = context.map_or_else(|| "auto".into(), |limit| limit.to_string());
    let profile_flags = profile.flags();
    let evidence = root.join("engine-profile");
    tokio::fs::create_dir_all(&evidence).await?;
    match tokio::fs::remove_file(evidence.join("resolved.json")).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let evidence_mount = format!("{}:/inferic-profile", path(&evidence)?);
    let port = PORT.to_string();
    let frontend = format!(
        "VLLM_RUST_FRONTEND_PATH={}",
        runtime_image::RUST_FRONTEND_MOUNT
    );
    let engine_ready_timeout = format!("VLLM_ENGINE_READY_TIMEOUT_S={WORKER_STARTUP_TIMEOUT_SECS}");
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
        "VLLM_USE_RUST_FRONTEND=1",
        "-e",
        &frontend,
        "-e",
        &engine_ready_timeout,
        "-e",
        "HF_HUB_OFFLINE=1",
        "-e",
        "VLLM_NO_USAGE_STATS=1",
        "-e",
        "VLLM_LOG_STATS_INTERVAL=2",
        "-e",
        "VLLM_ENABLE_CUDA_COMPATIBILITY=1",
        "-v",
        &volume,
        "-v",
        &cache,
        "-v",
        &weight_barrier,
        "-v",
        &evidence_mount,
        "-e",
        "PYTHONPATH=/inferic-startup:/inferic-kv",
    ];
    // Qwen4 uses breakable graphs for mixed batches under the v2 runner.
    // Keep the compiled-decode benchmark on its explicit torch.compile path.
    args.extend([
        "-e",
        if matches!(profile.graphs, Graphs::Mixed(_)) {
            "VLLM_USE_BREAKABLE_CUDAGRAPH=1"
        } else {
            "VLLM_USE_BREAKABLE_CUDAGRAPH=0"
        },
    ]);
    let runtime_mount;
    if let Some(directory) = runtime_cache {
        tokio::fs::create_dir_all(directory).await?;
        runtime_mount = format!("{}:/inferic-runtime-cache", path(directory)?);
        args.extend([
            "-v",
            &runtime_mount,
            "-e",
            "VLLM_CACHE_ROOT=/inferic-runtime-cache",
            "-e",
            "VLLM_FLASHINFER_AUTOTUNE_CACHE_DIR=/inferic-runtime-cache/flashinfer_autotune_cache",
            "-e",
            "TORCHINDUCTOR_CACHE_DIR=/inferic-runtime-cache/inductor_cache",
            "-e",
            "TRITON_CACHE_DIR=/inferic-runtime-cache/triton_cache",
        ]);
    }
    for mount in patch_mounts {
        args.extend(["-v", mount]);
    }
    let parallel_weights = model_in_ram && (fast || profile.gpu_memory_percent.is_some());
    args.extend([
        image,
        "--model",
        "/model",
        "--trust-remote-code",
        "--served-model-name",
        "inferic",
        "--host",
        "127.0.0.1",
        "--port",
        &port,
        "--max-model-len",
        &context_limit,
        "--enable-prefix-caching",
        "--enable-prompt-tokens-details",
        "--prefix-caching-hash-algo",
        "sha256",
        "--load-format",
        "safetensors",
        "--safetensors-load-strategy",
        if model_in_ram && !parallel_weights {
            "eager"
        } else {
            "lazy"
        },
        "--reasoning-parser",
        "qwen4",
        "--reasoning-effort-map",
        r#"{"minimal":"low","medium":"high","max":"xhigh"}"#,
        "--enable-auto-tool-choice",
        "--tool-call-parser",
        "qwen4",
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
        loop {
            if let Ok(actual) = serving_context(client).await
                && context.is_none_or(|expected| actual == expected)
            {
                return Ok(startup::now_ms());
            }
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

async fn probe_chat(client: &Client, url: &str) -> Result<()> {
    let mut response = checked(
        client
            .post(url)
            .timeout(Duration::from_secs(40))
            .json(&json!({
                "model":"inferic", "stream":true, "stream_options":{"include_usage":true},
                "messages":[{"role":"user","content":"Reply with one short word."}],
                "chat_template_kwargs":{"enable_thinking":false},
                "temperature":0, "max_completion_tokens":32, "inferic_prefix":[]
            }))
            .send()
            .await?,
    )
    .await?;
    let mut decoder = super::SseDecoder::default();
    let mut events = Vec::new();
    let mut tokens = 0;
    let mut visible = false;
    let mut terminal = false;
    while let Some(bytes) = response.chunk().await? {
        decoder.push(&bytes, &mut events)?;
        for event in events.drain(..) {
            match event["type"].as_str() {
                Some("inferic.checkpoint") => {
                    tokens += event["tokens"].as_array().map_or(0, Vec::len);
                }
                Some("inferic.chat.completed") => {
                    terminal = event["finish_reason"].is_string()
                        && event["usage"]["completion_tokens"].as_u64() == Some(tokens as u64);
                }
                Some("inferic.sse.done") => {
                    ensure!(
                        visible && tokens > 0 && terminal,
                        "Chat readiness stream lacked visible output, token checkpoints, or a terminal event"
                    );
                    return Ok(());
                }
                _ if event["object"] == "chat.completion.chunk" => {
                    visible |= event["choices"][0]["delta"]["content"]
                        .as_str()
                        .is_some_and(|text| !text.is_empty());
                }
                _ => anyhow::bail!("unexpected Chat readiness event"),
            }
        }
    }
    anyhow::bail!("Chat readiness stream ended before successful completion")
}

async fn probe(client: &Client, url: &str, progress: impl Fn(&str, usize)) -> Result<()> {
    let request = |mut input: Value, max_tokens| async move {
        let tool = input["tool_choice"]["name"] == "inferic_probe";
        input["model"] = json!("inferic");
        input["stream"] = json!(true);
        input["inferic_prefix"] = json!([]);
        input["max_output_tokens"] = json!(max_tokens);
        input["reasoning"] = json!({"effort": "none"});
        input["temperature"] = json!(0);
        let mut response = checked(
            client
                .post(url)
                .timeout(Duration::from_secs(40))
                .json(&input)
                .send()
                .await?,
        )
        .await?;
        let mut decoder = super::SseDecoder::default();
        let mut events = Vec::new();
        let mut visible = false;
        let mut checkpoint = false;
        while let Some(bytes) = response.chunk().await? {
            decoder.push(&bytes, &mut events)?;
            for event in events.drain(..) {
                match event["type"].as_str() {
                    Some("inferic.checkpoint") => {
                        checkpoint |= event["tokens"]
                            .as_array()
                            .is_some_and(|tokens| !tokens.is_empty())
                    }
                    Some("response.output_text.delta") if !tool => {
                        visible |= event["delta"]
                            .as_str()
                            .is_some_and(|delta| !delta.is_empty())
                    }
                    Some("response.output_item.done") if tool => {
                        let item = &event["item"];
                        visible |= item["type"] == "function_call"
                            && item["name"] == "inferic_probe"
                            && item["arguments"]
                                .as_str()
                                .and_then(|arguments| serde_json::from_str::<Value>(arguments).ok())
                                .is_some_and(|arguments| arguments["ready"] == true);
                    }
                    Some("response.completed") => {
                        ensure!(
                            visible && checkpoint,
                            "readiness stream lacked visible output or token checkpoints"
                        );
                        // Finish reading the stream so the local connection can be reused.
                        while response.chunk().await?.is_some() {}
                        return Ok::<_, anyhow::Error>(event["response"].clone());
                    }
                    Some("response.incomplete")
                        if !tool
                            && visible
                            && checkpoint
                            && event["response"]["incomplete_details"]["reason"]
                                == "max_output_tokens" =>
                    {
                        while response.chunk().await?.is_some() {}
                        return Ok::<_, anyhow::Error>(event["response"].clone());
                    }
                    Some(kind @ ("response.failed" | "response.incomplete" | "error")) => {
                        let exhausted = event["response"]["incomplete_details"]["reason"]
                            == "max_output_tokens";
                        anyhow::bail!(
                            "readiness stream ended with {kind} (output limit reached: {exhausted}, text or tool output seen: {visible}, checkpoint seen: {checkpoint})"
                        )
                    }
                    _ => {}
                }
            }
        }
        anyhow::bail!("readiness stream ended before successful completion")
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
        {"type":"input_text","text":"Name the image color in one word."},
        {"type":"input_image","detail":"auto","image_url":format!("data:image/png;base64,{PNG}")}]}]}),
        96,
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

    #[test]
    fn resolves_a_native_or_kv_limited_context_from_model_readiness() {
        for limit in [1_048_576, 196_608] {
            assert_eq!(
                resolved_context(&json!({"data":[{"max_model_len":limit}]})),
                Some(limit)
            );
        }
        for invalid in [
            json!({"data":[]}),
            json!({"data":[{"max_model_len":0}]}),
            json!({"data":[{"max_model_len":-1}]}),
        ] {
            assert_eq!(resolved_context(&invalid), None);
        }
    }

    use inferic_protocol::WorkerCapacity;

    #[test]
    fn cuda_oom_detection_requires_an_allocator_error() {
        assert!(cuda_allocation_failed(
            "ERROR [worker] torch.OutOfMemoryError: CUDA out of memory. Tried to allocate 1 GiB."
        ));
        assert!(cuda_allocation_failed("RuntimeError: CUDA out of memory."));
        assert!(!cuda_allocation_failed(
            "using a smaller KV cache to avoid CUDA out of memory"
        ));
        assert!(!cuda_allocation_failed(
            "RuntimeError: CUDA invalid device ordinal"
        ));
    }

    fn fixed_mtp_snapshot(capture_token_counts: Value) -> Value {
        json!({
            "mtp_depth": 2,
            "speculation_method": "mtp",
            "adaptive_verification": false,
            "graph_mode": "FULL_DECODE_ONLY",
            "compile_mode": "VLLM_COMPILE",
            "handoff_connector": "InfericOffloadingConnector",
            "capture_token_counts": capture_token_counts,
        })
    }

    #[test]
    fn fixed_mtp_accepts_the_configured_decode_graphs() {
        let profile = EngineProfile {
            graphs: Graphs::CompiledDecode,
            ..EngineProfile::tuned(true)
        };
        let observed = fixed_mtp_snapshot(json!([3, 6, 12, 24, 36, 48]));
        verify_fixed_mtp(profile, 2, &observed).unwrap();

        let custom = profile.with_capacity(
            WorkerCapacity {
                max_num_seqs: 3,
                max_num_batched_tokens: 2048,
                kv_cache_gib: 40,
            },
            Some(96 << 30),
        );
        let observed = fixed_mtp_snapshot(json!([3, 6, 9, 12]));
        verify_fixed_mtp(custom, 2, &observed).unwrap();
    }

    #[test]
    fn fixed_mtp_reports_the_runtime_field_that_did_not_match() {
        let profile = EngineProfile {
            graphs: Graphs::CompiledDecode,
            ..EngineProfile::tuned(true)
        };
        let mut observed = fixed_mtp_snapshot(json!([3, 6, 12]));
        let error = verify_fixed_mtp(profile, 2, &observed).unwrap_err();
        assert_eq!(
            error.to_string(),
            "vLLM runtime profile mismatch for capture_token_counts: expected at least [3,6,12,24,36,48], reported [3,6,12]"
        );

        observed["adaptive_verification"] = json!(true);
        let error = verify_fixed_mtp(profile, 2, &observed).unwrap_err();
        assert_eq!(
            error.to_string(),
            "vLLM runtime profile mismatch for adaptive_verification: expected false, reported true"
        );

        observed["adaptive_verification"] = json!(false);
        observed["compile_mode"] = json!("NONE");
        let error = verify_fixed_mtp(profile, 2, &observed).unwrap_err();
        assert_eq!(
            error.to_string(),
            "vLLM runtime profile mismatch for compile_mode: expected VLLM_COMPILE, reported \"NONE\""
        );
    }

    #[test]
    fn fixed_mtp_requires_both_mixed_graph_capture_sets() {
        let profile = EngineProfile::tuned(true);
        let mut observed = fixed_mtp_snapshot(json!([3, 6, 12, 24, 36, 48]));
        observed["graph_mode"] = json!("FULL_AND_PIECEWISE");
        observed["compile_mode"] = json!("NONE");
        observed["prefill_capture_token_counts"] = json!([128, 256, 512]);
        assert!(verify_fixed_mtp(profile, 2, &observed).is_err());
        observed["prefill_capture_token_counts"] = json!([128, 256, 512, 1024]);
        verify_fixed_mtp(profile, 2, &observed).unwrap();
    }

    #[tokio::test]
    async fn capacity_adjusted_mtp_still_requires_a_runtime_snapshot() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let capacity = WorkerCapacity {
            kv_cache_gib: 40,
            ..WorkerCapacity::default()
        };
        let tuned = EngineProfile::tuned(true).with_capacity(capacity, None);
        let error = verify_serving_profile(&root, tuned).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "read vLLM runtime profile for startup verification"
        );

        let fallback = EngineProfile::serving(true, true, true).with_capacity(capacity, None);
        verify_serving_profile(&root, fallback).await.unwrap();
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
                    assert_eq!(input["stream"], true);
                    assert!(input["max_output_tokens"].as_u64().unwrap() <= 96);
                    all_requests.wait().await;
                    let (output, event) = if input["tool_choice"]["name"] == "inferic_probe" {
                        let item = json!({"type":"function_call", "name":"inferic_probe", "arguments":r#"{"ready":true}"#});
                        (item.clone(), json!({"type":"response.output_item.done", "item":item}))
                    } else {
                        if input["input"].is_array() {
                            assert_eq!(input["input"][0]["content"][1]["type"], "input_image");
                        }
                        (json!({"type":"message"}), json!({"type":"response.output_text.delta", "delta":"blue"}))
                    };
                    let checkpoint = json!({"type":"inferic.checkpoint","tokens":[1]});
                    let terminal = if input["input"].is_array() {
                        json!({"type":"response.incomplete","response":{"output":[output],
                            "incomplete_details":{"reason":"max_output_tokens"}}})
                    } else {
                        json!({"type":"response.completed","response":{"output":[output]}})
                    };
                    format!("data: {event}\n\ndata: {checkpoint}\n\ndata: {terminal}\n\n")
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
    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn chat_probe_requires_token_checkpoint_usage_and_done() {
        use axum::{Json, Router, routing::post};

        let router = Router::new().route("/v1/chat/completions", post(|Json(input): Json<Value>| async move {
            assert_eq!(input["model"], "inferic");
            assert_eq!(input["inferic_prefix"], json!([]));
            assert_eq!(input["stream_options"]["include_usage"], true);
            concat!(
                "data: {\"object\":\"chat.completion.chunk\",\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
                "data: {\"type\":\"inferic.checkpoint\",\"tokens\":[1]}\n\n",
                "data: {\"type\":\"inferic.chat.completed\",\"finish_reason\":\"stop\",\"usage\":{\"completion_tokens\":1}}\n\n",
                "data: [DONE]\n\n"
            )
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Client::builder().no_proxy().build().unwrap();
        probe_chat(&client, &url).await.unwrap();
        server.abort();
    }
}
