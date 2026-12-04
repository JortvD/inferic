mod benchmark;
mod checkpoint;
mod control;
mod docker;
mod engine;
mod gpu_checkpoint;
mod hub;
mod image_store;
mod resources;
mod runtime_image;
mod session_cache;
mod staging;
mod startup_storage;
mod storage;
mod telemetry;

use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use inferic_protocol::{
    CONTEXT_LENGTH_EXCEEDED, CheckpointBatch, CheckpointObject, Chunk, Command, EngineError, Frame,
    GpuCheckpoint, GuestExit, Handoff, HandoffRegistration, InferenceApi, PendingFrame, Report,
    SessionSnapshot, WORKER_CONFIG_PATH, WorkerConfig as Config, WorkerMode,
};
use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use telemetry::{Phase, transfer};
use tokio::{
    sync::{Mutex, Notify, mpsc, watch},
    task::JoinHandle,
    time::{Instant, timeout_at},
};
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().init();
    let config: Config = serde_json::from_slice(&tokio::fs::read(WORKER_CONFIG_PATH).await?)?;
    if let [command, result, code, status] = std::env::args().skip(1).collect::<Vec<_>>().as_slice()
        && command == "report-exit"
    {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()?
            .post(format!("{}/worker/{}/exit", config.origin, config.id))
            .bearer_auth(config.token)
            .json(&GuestExit {
                result: result.clone(),
                code: code.clone(),
                status: status.clone(),
            })
            .send()
            .await?
            .error_for_status()?;
        return Ok(());
    }
    tracing::info!(worker_id = %config.id, model = %config.model, "connecting worker to gateway");
    config.capacity.validate().map_err(anyhow::Error::msg)?;
    config.handoff.validate().map_err(anyhow::Error::msg)?;
    let sequences = config.capacity.max_num_seqs as usize;
    let (reports, mut outgoing) = mpsc::channel::<Report>((sequences * 4).max(128));
    let (commands, incoming) = mpsc::channel::<Command>(sequences.max(16));
    let (notice, notified) = watch::channel(None);
    let inference = config.mode == WorkerMode::Infer;
    let (serving, serving_state) = watch::channel(None);
    if inference {
        let reports = reports.clone();
        let client = engine_client()?;
        tokio::spawn(async move {
            resources::sample(&reports, client, serving_state).await;
        });
    }
    let (attached, mut attachment) = watch::channel(false);
    let runner = async {
        if !inference {
            attachment.wait_for(|connected| *connected).await?;
        }
        service(&config, &reports, incoming, notified, serving).await
    };
    let draining = AtomicBool::new(false);
    let network = async {
        let result = control::run(
            &config,
            &commands,
            &mut outgoing,
            &notice,
            &attached,
            &draining,
        )
        .await;
        if draining.load(Ordering::Acquire) && result.is_err() {
            // HTTP can complete the handoff even if the socket drops. Keep
            // draining telemetry so producers can finish within their deadline.
            while outgoing.recv().await.is_some() {}
        }
        result
    };
    tokio::pin!(runner, network);
    tokio::select! {
        result = &mut network => result,
        result = &mut runner => {
            if let Err(error) = &result {
                tracing::error!(error = %format_args!("{error:#}"), "worker failed");
                let report = Report::Failed {
                    id: None,
                    message: format!("{error:#}"),
                    retryable: false,
                    checkpoint: false,
                    engine_error: None,
                };
                let _ = reports.try_send(report);
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut network).await;
            result
        }
    }
}

async fn service(
    config: &Config,
    reports: &mpsc::Sender<Report>,
    mut commands: mpsc::Receiver<Command>,
    mut notice: watch::Receiver<Option<Instant>>,
    serving: watch::Sender<Option<u32>>,
) -> Result<()> {
    let root = Path::new("/var/lib/inferic");
    if config.mode == WorkerMode::Stage {
        staging::stage_progress(reports, inferic_protocol::StageStep::PrepareWorkspace, None).await;
    }
    tokio::fs::create_dir_all(root).await?;
    if config.mode == WorkerMode::Stage {
        let storage = storage::Storage::new(config)?;
        let manifest = staging::stage(config, &storage, reports, root).await?;
        reports.send(Report::Staged { manifest }).await?;
        while commands.recv().await.is_some() {}
        return Ok(());
    }
    let bootstrap = Phase::start(
        reports,
        "artifact_bootstrap",
        "Get worker artifact descriptor",
        None,
        None,
    )
    .await;
    let early = match storage::bootstrap(config).await {
        Ok(descriptor) => descriptor,
        Err(error) => {
            tracing::warn!(%error, "using gateway artifact descriptor");
            bootstrap.progress(
                Some("Object Storage bootstrap unavailable. Waiting for the gateway.".into()),
                None,
            );
            None
        }
    };
    let mut used_early_descriptor = early.is_some();
    let (manifest, owner) = match early {
        Some(early) => {
            bootstrap.done(Some("Verified Object Storage descriptor. Starting artifacts independently of the gateway.".into()), None).await;
            (early.manifest, early.owner)
        }
        None => {
            let Some(Command::Artifacts {
                manifest, owner, ..
            }) = commands.recv().await
            else {
                anyhow::bail!("gateway did not send the artifact manifest")
            };
            bootstrap
                .done(
                    Some("Received artifact descriptor from the gateway.".into()),
                    None,
                )
                .await;
            (manifest, owner)
        }
    };
    let cache = gpu_checkpoint::prepare(root, config.handoff.staging_cache_gib).await?;
    let client = engine_client()?;
    let (mut engine, weights_to_reclaim) =
        engine::start(config, reports, root, manifest, &client).await?;
    let storage = checkpoint::Storage::new(config, owner, reports.clone())?;
    let sessions = session_cache::SessionCache::new(config, &engine, &cache, &storage).await;
    let retained = sessions
        .as_ref()
        .map(|cache| cache.retained.clone())
        .unwrap_or_default();
    if let Some(sessions) = sessions.clone() {
        tokio::spawn(async move {
            sessions.restore(None).await;
            sessions.expire().await;
        });
    }
    let inference = Inference {
        storage,
        reports: reports.clone(),
        client,
        cache: engine.baseline.gpu_checkpoint.then(|| cache.clone()),
        sessions,
        importing: Arc::default(),
        finished: Arc::default(),
    };
    tracing::info!(context = config.context, "worker is ready for inference");
    let engine_capacity = engine.measured_capacity(&inference.client).await;
    reports
        .send(Report::Ready {
            context: config.context,
            engine_capacity: Some(engine_capacity),
        })
        .await?;
    serving.send_replace(Some(engine_capacity.max_num_seqs));
    let mut tasks = Requests::default();
    let mut outgoing = None;
    let (drain_window, export_window) = config.handoff.export_window();
    let mut save_sessions = false;
    let mut export_task: Option<JoinHandle<(Option<GpuCheckpoint>, Vec<SessionSnapshot>)>> = None;
    let mut engine_exit = Box::pin(engine::wait_for_exit(&engine.docker));
    let reclaim = engine::reclaim(&engine.docker, reports, root, weights_to_reclaim);
    let cache_maintenance =
        gpu_checkpoint::maintain(&cache, config.handoff.staging_cache_gib, &retained);
    tokio::pin!(reclaim);
    tokio::pin!(cache_maintenance);
    let mut reclaim_pending = true;
    let mut restart_used = false;
    loop {
        tasks.0.retain(|_, (task, _)| !task.is_finished());
        if let Some(noticed) = outgoing
            && !save_sessions
            && tasks.0.is_empty()
        {
            if let Some(task) = export_task.take() {
                task.abort();
            }
            return control::publish_handoff(
                config,
                reports,
                noticed,
                HandoffRegistration {
                    handoff: Handoff::NoActiveRequests,
                    sessions: Vec::new(),
                },
            )
            .await;
        }
        let command = tokio::select! {
            error = &mut engine_exit => {
                if restart_used || outgoing.is_some() {
                    return Err(error);
                }
                restart_used = true;
                reclaim_pending = false;
                for (_, (task, _)) in tasks.0.drain() {
                    task.abort();
                }
                serving.send_replace(None);
                reports.send(Report::EngineRecovering).await?;
                let oom = error.is::<engine::GpuOom>();
                let profile = {
                    let restart = async {
                        engine.verify_weights(reports).await?;
                        engine.restart_serving(config, reports, &inference.client, oom).await
                    };
                    let limit = tokio::time::timeout(Duration::from_secs(120), restart);
                    tokio::pin!(limit);
                    loop {
                        tokio::select! {
                            result = &mut limit => break result.context("engine recovery exceeded two minutes")??,
                            command = commands.recv() => if command.is_none() { return Ok(()); },
                            _ = notice.changed() => return Err(error.context("engine recovery was interrupted by shutdown")),
                        }
                    }
                };
                if engine.baseline != profile {
                    engine.baseline = profile;
                    engine.runtime_cache = None;
                }
                engine_exit = Box::pin(engine::wait_for_exit(&engine.docker));
                let engine_capacity = engine.measured_capacity(&inference.client).await;
                reports.send(Report::Ready { context: config.context, engine_capacity: Some(engine_capacity) }).await?;
                serving.send_replace(Some(engine_capacity.max_num_seqs));
                reports.send(Report::BenchmarkAvailable).await?;
                continue;
            },
            _ = &mut reclaim, if reclaim_pending => {
                reclaim_pending = false;
                reports.send(Report::BenchmarkAvailable).await?;
                continue;
            }
            command = commands.recv() => match command {
                Some(command) => command,
                None => return Ok(()),
            },
            _ = inference.finished.notified(), if outgoing.is_some() => continue,
            _ = &mut cache_maintenance, if outgoing.is_none() && inference.cache.is_some() => unreachable!(),
            Ok(()) = notice.changed(), if outgoing.is_none() => {
                outgoing = *notice.borrow_and_update();
                continue;
            }
            result = async {
                match export_task.as_mut() {
                    Some(task) => task.await,
                    None => std::future::pending().await,
                }
            } => {
                let (gpu, sessions) = result.context("join GPU checkpoint export")?;
                let handoff = if tasks.0.is_empty() {
                    Handoff::NoActiveRequests
                } else {
                    gpu.map_or(Handoff::NoUsableCheckpoint, |gpu| Handoff::Checkpoint { gpu })
                };
                return control::publish_handoff(config, reports, outgoing.unwrap(), HandoffRegistration { handoff, sessions }).await;
            }
            _ = async {
                if let Some(noticed) = outgoing {
                    if !tasks.0.is_empty() {
                        tokio::time::sleep_until(noticed + drain_window)
                            .await;
                    }
                } else {
                    std::future::pending::<()>().await;
                }
            }, if export_task.is_none() => {
                let active = !tasks.0.is_empty();
                let snapshot = inference.sessions.clone().filter(|_| {
                    save_sessions && (!active || config.handoff.upload_concurrency >= 2)
                });
                if (!active && snapshot.is_none()) || inference.cache.is_none() {
                    let reason = if !active {
                        "No inference requests were active at handoff."
                    } else {
                        "GPU checkpoint export is unavailable for this inference runtime."
                    };
                    Phase::start_now(&inference.reports, "gpu_export", "Save GPU checkpoint", None, None)
                        .finish_now(inferic_protocol::PhaseStatus::Skipped, Some(reason.into()), None);
                    let handoff = if active { Handoff::NoUsableCheckpoint } else { Handoff::NoActiveRequests };
                    return control::publish_handoff(config, reports, outgoing.unwrap(), HandoffRegistration { handoff, sessions: Vec::new() }).await;
                }
                let inference = inference.clone();
                let deadline = (Instant::now() + export_window)
                    .min(outgoing.unwrap() + drain_window + export_window);
                let concurrency = config.handoff.upload_concurrency;
                export_task = Some(tokio::spawn(async move {
                    let session_slots = if active { (concurrency / 4).max(1) } else { concurrency };
                    let session_export = async {
                        if let Some(snapshot) = &snapshot {
                            snapshot.export(&inference.client, &inference.reports, deadline,
                                session_slots, !active).await
                        } else {
                            Vec::new()
                        }
                    };
                    let active_export = async {
                        if active {
                            let slots = concurrency - snapshot.as_ref().map_or(0, |_| session_slots);
                            inference.export_gpu(deadline, slots).await
                        } else {
                            None
                        }
                    };
                    // Allow manifest assembly to finish after the last upload,
                    // while bounding local filesystem or telemetry delays.
                    let finalize_by = deadline + Duration::from_millis(250);
                    let (gpu, sessions) = tokio::join!(
                        timeout_at(finalize_by, active_export),
                        timeout_at(finalize_by, session_export),
                    );
                    (gpu.unwrap_or_default(), sessions.unwrap_or_default())
                }));
                continue;
            }
        };
        match command {
            Command::PlannedDrain | Command::IdleDrain => {
                outgoing.get_or_insert_with(tokio::time::Instant::now);
                save_sessions = true;
            }
            Command::BenchmarkStart { id, mode }
                if !reclaim_pending && tasks.0.is_empty() && outgoing.is_none() =>
            {
                drop(engine_exit);
                serving.send_replace(None);
                benchmark::service(
                    id,
                    mode,
                    config,
                    &engine,
                    reports,
                    &mut commands,
                    &mut notice,
                )
                .await?;
                let shutdown = *notice.borrow_and_update();
                if let Some(noticed) = shutdown {
                    return control::publish_handoff(
                        config,
                        reports,
                        noticed,
                        HandoffRegistration {
                            handoff: Handoff::NoActiveRequests,
                            sessions: Vec::new(),
                        },
                    )
                    .await;
                }
                serving.send_replace(Some(engine.baseline.max_num_seqs));
                engine_exit = Box::pin(engine::wait_for_exit(&engine.docker));
            }
            Command::BenchmarkStart { id, .. } => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                reports
                    .send(Report::Benchmark {
                        id,
                        event: inferic_protocol::benchmark::Event {
                            sequence: 1,
                            utc_ms: now,
                            offset_ms: 0,
                            candidate: None,
                            phase: "prepare".into(),
                            evidence: inferic_protocol::benchmark::Evidence::Terminal(
                                inferic_protocol::benchmark::Terminal {
                                    status: inferic_protocol::benchmark::Status::Failed,
                                    restored: true,
                                    reason: Some(
                                        "Worker lost benchmark eligibility before launch".into(),
                                    ),
                                },
                            ),
                        },
                    })
                    .await?;
            }
            Command::ControlAck { .. } | Command::Reliable { .. } => {
                anyhow::bail!("unexpected worker control envelope")
            }
            Command::BenchmarkAck { .. } | Command::BenchmarkCancel { .. } => {}
            Command::Infer {
                id,
                api,
                attempt: number,
                request,
                input,
                batches,
                tail,
                gpu,
                checkpoint_policy,
                estimates,
                resume_output_tokens,
            } if outgoing.is_none() => {
                let previous = tasks.0.remove(&id);
                if let Some((previous, _)) = previous {
                    previous.abort();
                }
                let mut inference = inference.clone();
                let outgoing_reports = inference.reports.clone();
                let (scoped, mut attempt_reports) = mpsc::channel(16);
                inference.reports = scoped.clone();
                let flow = checkpoint::Flow::new();
                inference.storage = inference.storage.with_reports(scoped, &flow);
                let attempt = InferenceRequest {
                    id,
                    api,
                    request,
                    input,
                    batches,
                    tail,
                    gpu,
                    checkpoint_policy,
                    estimates,
                    resume_output_tokens,
                    flow: flow.clone(),
                };
                let task = tokio::spawn(async move {
                    let forward = async {
                        while let Some(message) = attempt_reports.recv().await {
                            let report = if message.inference_request() == Some(id) {
                                Report::Attempt {
                                    id,
                                    attempt: number,
                                    message: Box::new(message),
                                }
                            } else {
                                message
                            };
                            if outgoing_reports.send(report).await.is_err() {
                                break;
                            }
                        }
                    };
                    tokio::join!(inference.execute(attempt), forward);
                });
                tasks.0.insert(id, (task, flow));
            }
            Command::Infer { id, attempt, .. } => {
                reports
                    .send(Report::Attempt {
                        id,
                        attempt,
                        message: Box::new(Report::Draining { id }),
                    })
                    .await?;
            }
            Command::Cancel { id } | Command::Completed { id } => {
                if let Some((task, _)) = tasks.0.remove(&id) {
                    task.abort();
                }
            }
            Command::Consumed { id, end } => {
                if let Some((_, flow)) = tasks.0.get(&id) {
                    flow.consumed(end);
                }
            }
            Command::Artifacts { .. } if used_early_descriptor => {
                used_early_descriptor = false;
            }
            Command::Artifacts { .. } => {
                anyhow::bail!("worker already received an artifact manifest")
            }
        }
    }
}

#[derive(Clone)]
struct Inference {
    storage: checkpoint::Storage,
    reports: mpsc::Sender<Report>,
    client: reqwest::Client,
    cache: Option<PathBuf>,
    sessions: Option<Arc<session_cache::SessionCache>>,
    importing: Arc<Mutex<()>>,
    finished: Arc<Notify>,
}

struct InferenceRequest {
    id: Uuid,
    api: InferenceApi,
    request: Option<Arc<Value>>,
    input: Option<CheckpointObject>,
    batches: Vec<CheckpointBatch>,
    tail: Vec<PendingFrame>,
    gpu: Option<GpuCheckpoint>,
    checkpoint_policy: inferic_protocol::checkpoints::Policy,
    estimates: Option<inferic_protocol::checkpoints::Estimates>,
    resume_output_tokens: u64,
    flow: checkpoint::Flow,
}

struct EngineInput<'a> {
    body: &'a serde_json::Map<String, Value>,
    prefix: Vec<Chunk>,
}

#[derive(Debug)]
struct EngineRejection {
    message: String,
    error: EngineError,
}

impl EngineRejection {
    fn new(status: reqwest::StatusCode, body: &Value) -> Self {
        let body = &body["error"];
        let param = error_label(&body["param"]);
        let category = error_label(&body["type"]);
        let detail = body["message"]
            .as_str()
            .map(|message| {
                message
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(512)
                    .collect::<String>()
            })
            .filter(|message| !message.trim().is_empty());
        let context_limit = status == reqwest::StatusCode::BAD_REQUEST
            && (matches!(param.as_deref(), Some("input_tokens" | "input_text"))
                || category.as_deref() == Some(CONTEXT_LENGTH_EXCEEDED)
                || body["code"] == CONTEXT_LENGTH_EXCEEDED
                // The pinned Anthropic adapter strips the parameter.
                || detail.as_deref().is_some_and(|text| {
                    text.starts_with("This model's maximum context length is ")
                }));
        let mut message = format!("vLLM returned HTTP {status}");
        if let Some(detail) = detail {
            message.push_str(": ");
            message.push_str(&detail);
        }
        Self {
            message,
            error: EngineError {
                status: status.as_u16(),
                category: if context_limit {
                    Some(CONTEXT_LENGTH_EXCEEDED.into())
                } else {
                    category
                },
                param,
            },
        }
    }
}

impl std::fmt::Display for EngineRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for EngineRejection {}

fn error_label(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|label| {
            !label.trim().is_empty()
                && label.len() <= 128
                && label.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric()
                        || matches!(byte, b'_' | b'.' | b'-' | b'[' | b']' | b' ')
                })
        })
        .map(str::to_owned)
}

impl Serialize for EngineInput<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut object = serializer.serialize_map(None)?;
        for (name, value) in self.body {
            if name != "inferic_prefix" {
                object.serialize_entry(name, value)?;
            }
        }
        object.serialize_entry("inferic_prefix", &self.prefix)?;
        object.end()
    }
}

impl Inference {
    async fn execute(self, attempt: InferenceRequest) {
        let id = attempt.id;
        let flow = attempt.flow.clone();
        if let Err(error) = self.run(attempt).await {
            let _ = self
                .reports
                .send(Report::CheckpointMeasurement {
                    id,
                    pressure: flow.sample(),
                    recovery: None,
                })
                .await;
            let status = error
                .downcast_ref::<reqwest::Error>()
                .and_then(reqwest::Error::status);
            let rejection = error.downcast_ref::<EngineRejection>();
            let failure = error.downcast_ref::<checkpoint::Failure>();
            let checkpoint_failed = failure.is_some();
            if matches!(failure, Some(checkpoint::Failure::Save)) {
                Phase::start(
                    &self.reports,
                    format!("request_save/{id}"),
                    "Save request checkpoint",
                    None,
                    None,
                )
                .await
                .failed(&anyhow::anyhow!(
                    "Could not persist request checkpoint data."
                ))
                .await;
            }
            let retryable = !checkpoint_failed
                && rejection.is_none()
                && !status.is_some_and(|status| status.is_client_error());
            let message = if checkpoint_failed {
                format!("{error:#}")
            } else {
                status.map_or_else(
                    || error.to_string(),
                    |status| format!("vLLM returned HTTP {status}"),
                )
            };
            let _ = self
                .reports
                .send(Report::Failed {
                    id: Some(id),
                    message,
                    retryable,
                    checkpoint: checkpoint_failed,
                    engine_error: rejection.map(|rejection| rejection.error.clone()).or_else(
                        || {
                            status.map(|status| EngineError {
                                status: status.as_u16(),
                                category: None,
                                param: None,
                            })
                        },
                    ),
                })
                .await;
        }
        self.finished.notify_one();
    }

    async fn run(&self, attempt: InferenceRequest) -> Result<()> {
        let InferenceRequest {
            id,
            api,
            request,
            input,
            batches,
            tail,
            gpu,
            checkpoint_policy,
            estimates,
            resume_output_tokens,
            flow,
        } = attempt;
        if api == InferenceApi::CountTokens {
            let body = request.context("missing token-count request")?;
            let response = self
                .client
                .post(format!("{}/count_tokens", engine::messages_url()))
                .header("x-request-id", id.simple().to_string())
                .json(&body)
                .send()
                .await?;
            let status = response.status();
            if status.is_client_error() {
                let detail = response.json::<Value>().await.unwrap_or_default();
                return Err(EngineRejection::new(status, &detail).into());
            }
            let output: Value = storage::checked(response).await?.json().await?;
            let count = output["input_tokens"]
                .as_u64()
                .context("missing model token count")?;
            self.reports.send(Report::Frame {
                id,
                ordinal: 0,
                pending: PendingFrame {
                    bytes: 0,
                    frame: Frame {
                        chunk: None,
                        events: vec![serde_json::json!({"type":"inferic.messages.counted","input_tokens":count})],
                    },
                },
            }).await?;
            return std::future::pending().await;
        }
        let needs_backup = input.is_none();
        let work_bytes = input
            .as_ref()
            .map(|object| object.bytes as u64)
            .or_else(|| request.as_deref().map(json_size))
            .unwrap_or_default()
            .saturating_add(resume_output_tokens.saturating_mul(4));
        let gpu = gpu.filter(|_| self.cache.is_some());
        let candidate_bytes = gpu.as_ref().map_or(0, |checkpoint| {
            checkpoint.files.iter().fold(0u64, |sum, file| {
                sum.saturating_add(file.object.bytes as u64)
            })
        });
        let busy = self.importing.try_lock().is_err();
        let decision = checkpoint_policy.decision(estimates, work_bytes, candidate_bytes, busy);
        let restore = async {
            let mut recovery = inferic_protocol::checkpoints::Recovery {
                decision: Some(decision),
                work_bytes,
                ..Default::default()
            };
            if let Some(gpu) = gpu.filter(|_| decision.imports()) {
                let (queue, elapsed, imported) = self.restore_gpu(id, &gpu).await;
                recovery.import_queue_ms = Some(queue);
                recovery.import_ms = Some(elapsed);
                recovery.import_bytes = Some(imported.unwrap_or(candidate_bytes));
                recovery.import_succeeded = imported.is_some();
            }
            Ok::<_, anyhow::Error>(recovery)
        };
        let load = async {
            self.load_request(id, request, input, batches)
                .await
                .context(checkpoint::Failure::Restore)
        };
        let ((request, (mut prefix, ordinal)), mut recovery) = tokio::try_join!(load, restore)?;
        if ordinal == 0
            && tail.is_empty()
            && matches!(
                decision,
                inferic_protocol::checkpoints::Decision::NoCheckpoint
            )
            && checkpoint_policy != inferic_protocol::checkpoints::Policy::Recompute
            && let Some(sessions) = &self.sessions
            && let Some(session) = request["cache_salt"]
                .as_str()
                .and_then(inferic_protocol::session_cache_salt)
        {
            sessions.restore(Some(session)).await;
        }
        prefix.extend(
            tail.iter()
                .filter_map(|pending| pending.frame.chunk.clone()),
        );
        let next = ordinal + tail.len() as u64;
        let mut writer =
            checkpoint::Writer::new(self.storage.clone(), self.reports.clone(), id, flow.clone());
        let stream = async {
            writer
                .replay(ordinal, tail)
                .await
                .context(checkpoint::Failure::Save)?;
            let finished = prefix
                .last()
                .is_some_and(|chunk| chunk.finish_reason.is_some());
            let input = EngineInput {
                body: request.as_object().context("missing request object")?,
                prefix,
            };
            let (ordinal, frame, prefill_ms) = generate(
                &self.client,
                &self.reports,
                id,
                api,
                input,
                finished,
                next,
                &mut writer,
            )
            .await?;
            if let Some(terminal) = frame.events.last() {
                let usage = &terminal["usage"];
                match api {
                    InferenceApi::Responses => {
                        let usage = &terminal["response"]["usage"];
                        recovery.prompt_tokens = usage["input_tokens"].as_u64();
                        recovery.cached_tokens =
                            usage["input_tokens_details"]["cached_tokens"].as_u64();
                    }
                    InferenceApi::ChatCompletions => {
                        recovery.prompt_tokens = usage["prompt_tokens"].as_u64();
                        recovery.cached_tokens =
                            usage["prompt_tokens_details"]["cached_tokens"].as_u64();
                    }
                    InferenceApi::Messages => {
                        recovery.cached_tokens = usage["cache_read_input_tokens"].as_u64();
                        recovery.prompt_tokens = usage["input_tokens"].as_u64().map(|input| {
                            input
                                + recovery.cached_tokens.unwrap_or_default()
                                + usage["cache_creation_input_tokens"]
                                    .as_u64()
                                    .unwrap_or_default()
                        });
                    }
                    InferenceApi::CountTokens => unreachable!("token count is handled separately"),
                }
            }
            recovery.prefill_ms = prefill_ms;
            self.reports
                .send(Report::CheckpointMeasurement {
                    id,
                    pressure: flow.sample(),
                    recovery: Some(recovery),
                })
                .await?;
            self.reports
                .send(Report::Frame {
                    id,
                    ordinal,
                    pending: PendingFrame { frame, bytes: 0 },
                })
                .await?;
            // The gateway owns the outcome. Keep both checkpoint futures alive until
            // it accepts the terminal event or cancels this attempt.
            std::future::pending::<Result<()>>().await
        };
        let backup = async {
            if needs_backup {
                match self.storage.put_request(id, request.clone()).await {
                    Ok(object) => self.reports.send(Report::InputSaved { id, object }).await?,
                    Err(_) => {
                        Phase::start(
                            &self.reports,
                            format!("input_backup/{id}"),
                            "Save request input",
                            None,
                            None,
                        )
                        .await
                        .failed(&anyhow::anyhow!("Could not persist request input."))
                        .await;
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(stream, backup)?;
        Ok(())
    }

    async fn load_request(
        &self,
        id: Uuid,
        request: Option<Arc<Value>>,
        input: Option<CheckpointObject>,
        batches: Vec<CheckpointBatch>,
    ) -> Result<(Arc<Value>, (Vec<Chunk>, u64))> {
        if input.is_none() && batches.is_empty() {
            return Ok((request.context("missing request")?, (Vec::new(), 0)));
        }
        let total = input
            .iter()
            .map(|object| object.bytes)
            .chain(batches.iter().map(|batch| batch.object.bytes))
            .sum::<usize>() as u64;
        let files = batches.len() + usize::from(input.is_some());
        let phase = Phase::start(
            &self.reports,
            format!("request_restore/{id}"),
            "Recover request checkpoint",
            Some("Read the request and committed output from Object Storage.".into()),
            transfer(0, total, 0, files),
        )
        .await;
        let request = async {
            match (request, input) {
                (Some(request), None) => Ok(request),
                (None, Some(object)) => self.storage.get(id, &object).await,
                _ => anyhow::bail!("invalid checkpoint request"),
            }
        };
        let result = tokio::try_join!(request, self.read_prefix(id, batches));
        match &result {
            Ok(_) => {
                phase
                    .done(
                        Some(
                            "Verified saved request data and the committed token sequence.".into(),
                        ),
                        transfer(total, total, files, files),
                    )
                    .await
            }
            Err(error) => phase.failed(error).await,
        }
        result
    }

    async fn read_prefix(
        &self,
        id: Uuid,
        batches: Vec<CheckpointBatch>,
    ) -> Result<(Vec<Chunk>, u64)> {
        let mut reads = stream::iter(batches)
            .map(|batch| async move {
                let frames: Vec<Frame> = self.storage.get(id, &batch.object).await?;
                Ok::<_, anyhow::Error>((batch, frames))
            })
            .buffered(12);
        let mut prefix = Vec::new();
        let mut ordinal = 0;
        while let Some((batch, frames)) = reads.try_next().await? {
            ensure!(
                batch.first == ordinal
                    && batch.end > ordinal
                    && frames.len() as u64 == batch.end - ordinal,
                "checkpoint batch gap"
            );
            prefix.extend(frames.into_iter().filter_map(|frame| frame.chunk));
            ordinal = batch.end;
        }
        Ok((prefix, ordinal))
    }

    async fn export_gpu(&self, deadline: Instant, concurrency: usize) -> Option<GpuCheckpoint> {
        let cache = self.cache.as_ref()?;
        let detail =
            "Export available attention and recurrent state to Object Storage before shutdown.";
        let phase = Phase::start_now(
            &self.reports,
            "gpu_export",
            "Save GPU checkpoint",
            Some(detail.into()),
            None,
        );
        match gpu_checkpoint::export(
            cache,
            &self.storage,
            &self.reports,
            deadline,
            concurrency,
            |progress| phase.progress(Some(detail.into()), Some(progress)),
        )
        .await
        {
            Ok(export) => {
                let Some(gpu) = export.checkpoint else {
                    phase.finish_now(inferic_protocol::PhaseStatus::Skipped, Some(format!(
                        "The export did not cover every cache group. Discovered {} blocks, uploaded {} across {} groups, and recorded {} transfer failures. The replacement can replay the token prefix.",
                        export.discovered, export.uploaded, export.groups, export.failed,
                    )), None);
                    return None;
                };
                let bytes = gpu.files.iter().map(|file| file.object.bytes as u64).sum();
                phase.finish_now(
                    inferic_protocol::PhaseStatus::Done,
                    Some("Uploaded cache blocks and assembled a handoff manifest.".into()),
                    transfer(bytes, bytes, gpu.files.len(), gpu.files.len()),
                );
                Some(gpu)
            }
            Err(error) => {
                phase.finish_now(
                    inferic_protocol::PhaseStatus::Failed,
                    Some(format!("Could not export GPU checkpoint: {error:#}")),
                    None,
                );
                None
            }
        }
    }

    async fn restore_gpu(&self, id: Uuid, gpu: &GpuCheckpoint) -> (u64, u64, Option<u64>) {
        let started = Instant::now();
        let title = "Restore GPU checkpoint";
        let request = id.simple().to_string();
        let phase = Phase::start(
            &self.reports,
            format!("gpu_import/{id}"),
            title,
            Some(format!(
                "Check the cache layout and load compatible blocks for request {}.",
                &request[..8]
            )),
            None,
        )
        .await;
        let mut queue_ms = 0;
        let result = timeout_at(started + Duration::from_secs(20), async {
            let cache = self
                .cache
                .as_ref()
                .context("GPU checkpoint connector is unavailable")?;
            let queue = Instant::now();
            let _importing = self.importing.lock().await;
            queue_ms = queue.elapsed().as_millis() as u64;
            gpu_checkpoint::import(cache, &self.storage, id, gpu, |progress| {
                phase.progress(
                    Some("Load verified blocks for vLLM prefix lookup.".into()),
                    Some(progress),
                );
            })
            .await
        })
        .await;
        let elapsed_ms = (started.elapsed().as_millis() as u64).saturating_sub(queue_ms);
        let imported = result
            .as_ref()
            .ok()
            .and_then(|result| result.as_ref().ok())
            .map(|progress| progress.bytes);
        match result {
            Ok(Ok(progress)) => {
                phase
                    .done(
                        Some("Compatible blocks are available for vLLM prefix lookup.".into()),
                        Some(progress),
                    )
                    .await
            }
            Ok(Err(error)) => {
                phase
                    .skipped(format!("Recomputing the prefix. {error:#}"))
                    .await
            }
            Err(_) => phase
                .skipped(
                    "Restore reached the 20-second limit. vLLM will recompute the missing prefix."
                        .into(),
                )
                .await,
        }
        (queue_ms, elapsed_ms, imported)
    }
}

#[derive(Default)]
struct Requests(HashMap<Uuid, (JoinHandle<()>, checkpoint::Flow)>);

impl Drop for Requests {
    fn drop(&mut self) {
        for (_, (task, _)) in self.0.drain() {
            task.abort();
        }
    }
}

fn json_size(value: &Value) -> u64 {
    #[derive(Default)]
    struct Counter(u64);
    impl std::io::Write for Counter {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(data.len() as u64);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut size = Counter::default();
    let _ = serde_json::to_writer(&mut size, value);
    size.0
}

#[expect(
    clippy::too_many_arguments,
    reason = "The engine stream uses the request protocol and its checkpoint writer."
)]
async fn generate(
    client: &reqwest::Client,
    reports: &mpsc::Sender<Report>,
    id: Uuid,
    api: InferenceApi,
    request: EngineInput<'_>,
    finished_prefix: bool,
    mut ordinal: u64,
    writer: &mut checkpoint::Writer,
) -> Result<(u64, Frame, Option<f64>)> {
    let url = match api {
        InferenceApi::Responses => engine::responses_url(),
        InferenceApi::ChatCompletions => engine::chat_url(),
        InferenceApi::Messages => engine::messages_url(),
        InferenceApi::CountTokens => unreachable!("token count does not generate"),
    };
    let recovering = !request.prefix.is_empty();
    let response = client
        .post(url)
        .header("x-request-id", id.simple().to_string())
        .json(&request)
        .send()
        .await?;
    let status = response.status();
    if status.is_client_error() {
        if api != InferenceApi::Responses && recovering {
            anyhow::bail!("vLLM rejected the saved generation checkpoint (HTTP {status})");
        }
        let detail = response.json::<Value>().await.unwrap_or_default();
        return Err(EngineRejection::new(status, &detail).into());
    }
    let mut response = storage::checked(response).await?;
    let mut decoder = SseDecoder::default();
    let mut decoded = Vec::new();
    let mut events = Vec::new();
    let mut saw_checkpoint = finished_prefix;
    let mut prefill_ms = None;
    let mut chat_terminal = None;
    let mut messages_delta = None;
    while let Some(bytes) = response.chunk().await? {
        decoder.push(&bytes, &mut decoded)?;
        for event in decoded.drain(..) {
            ensure!(
                chat_terminal.is_none() || event["type"] == "inferic.sse.done",
                "vLLM sent data after Chat completion"
            );
            match event["type"].as_str() {
                Some("inferic.checkpoint") => {
                    saw_checkpoint = true;
                    if prefill_ms.is_none() && event["prefill_ms"].is_number() {
                        events.push(serde_json::json!({
                            "type": "inferic.timing",
                            "queue_ms": event["queue_ms"],
                            "prefill_ms": event["prefill_ms"],
                        }));
                        prefill_ms = event["prefill_ms"].as_f64();
                    }
                    let chunk = serde_json::from_value::<Chunk>(event)?;
                    writer
                        .frame(
                            reports,
                            id,
                            ordinal,
                            Frame {
                                chunk: Some(chunk),
                                events: std::mem::take(&mut events),
                            },
                        )
                        .await
                        .context(checkpoint::Failure::Save)?;
                    ordinal += 1;
                }
                Some("inferic.chat.completed") if api == InferenceApi::ChatCompletions => {
                    ensure!(
                        saw_checkpoint
                            && events.is_empty()
                            && event["usage"].is_object()
                            && event["finish_reason"].is_string(),
                        "invalid vLLM Chat completion checkpoint"
                    );
                    chat_terminal = Some(event);
                }
                Some("inferic.sse.done") if api == InferenceApi::ChatCompletions => {
                    let terminal = chat_terminal
                        .context("vLLM Chat stream ended without a checkpoint terminal")?;
                    return Ok((
                        ordinal,
                        Frame {
                            chunk: None,
                            events: vec![terminal],
                        },
                        prefill_ms,
                    ));
                }
                Some("response.completed" | "response.incomplete" | "response.failed")
                    if api == InferenceApi::Responses =>
                {
                    ensure!(
                        saw_checkpoint,
                        "vLLM returned a response without token checkpoints"
                    );
                    events.push(event);
                    return Ok((
                        ordinal,
                        Frame {
                            chunk: None,
                            events,
                        },
                        prefill_ms,
                    ));
                }
                Some("message_delta") if api == InferenceApi::Messages => {
                    messages_delta = Some(event.clone());
                    events.push(event);
                }
                Some("message_stop") if api == InferenceApi::Messages => {
                    ensure!(
                        saw_checkpoint,
                        "vLLM returned Messages without token checkpoints"
                    );
                    let delta = messages_delta.context("vLLM did not return Messages usage")?;
                    events.push(serde_json::json!({
                        "type": "inferic.messages.completed",
                        "usage": delta["usage"],
                        "stop_reason": delta["delta"]["stop_reason"],
                    }));
                    return Ok((
                        ordinal,
                        Frame {
                            chunk: None,
                            events,
                        },
                        prefill_ms,
                    ));
                }
                Some(
                    "message_start"
                    | "content_block_start"
                    | "content_block_delta"
                    | "content_block_stop",
                ) if api == InferenceApi::Messages => {
                    events.push(event);
                }
                Some("error")
                    if api == InferenceApi::Messages
                        && !saw_checkpoint
                        && event["error"]["type"] == "invalid_request_error" =>
                {
                    return Err(
                        EngineRejection::new(reqwest::StatusCode::BAD_REQUEST, &event).into(),
                    );
                }
                Some("error") => anyhow::bail!("vLLM reported a generation error"),
                None if api == InferenceApi::ChatCompletions && event["error"].is_object() => {
                    if !saw_checkpoint
                        && !recovering
                        && let Some(status) = event["error"]["code"]
                            .as_u64()
                            .and_then(|code| u16::try_from(code).ok())
                            .and_then(|code| reqwest::StatusCode::from_u16(code).ok())
                            .filter(reqwest::StatusCode::is_client_error)
                    {
                        return Err(EngineRejection::new(status, &event).into());
                    }
                    anyhow::bail!("vLLM reported a Chat generation error");
                }
                None if api == InferenceApi::ChatCompletions
                    && event["object"] == "chat.completion.chunk" =>
                {
                    events.push(event);
                }
                Some(_) if api == InferenceApi::Responses => events.push(event),
                _ => anyhow::bail!("vLLM sent an invalid inference event"),
            }
        }
    }
    anyhow::bail!("vLLM stream ended before completion")
}

#[derive(Default)]
struct SseDecoder {
    partial: Vec<u8>,
    data: Vec<u8>,
}

impl SseDecoder {
    fn push(&mut self, bytes: &[u8], events: &mut Vec<Value>) -> Result<()> {
        self.partial.extend_from_slice(bytes);
        ensure!(
            self.partial.len() + self.data.len() <= 32 * 1024 * 1024,
            "vLLM response frame is too large"
        );
        let mut consumed = 0;
        while let Some(end) = self.partial[consumed..]
            .iter()
            .position(|byte| *byte == b'\n')
        {
            let end = consumed + end;
            let line = &self.partial[consumed..end];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() && !self.data.is_empty() {
                let event = if self.data == b"[DONE]" {
                    serde_json::json!({"type": "inferic.sse.done"})
                } else {
                    serde_json::from_slice(&self.data).context("invalid vLLM SSE data")?
                };
                events.push(event);
                self.data.clear();
            } else if let Some(data) = line.strip_prefix(b"data:") {
                if !self.data.is_empty() {
                    self.data.push(b'\n');
                }
                self.data
                    .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
            }
            consumed = end + 1;
        }
        self.partial.drain(..consumed);
        Ok(())
    }
}

fn client(redirect: bool) -> Result<reqwest::Client> {
    let policy = if redirect {
        reqwest::redirect::Policy::limited(5)
    } else {
        reqwest::redirect::Policy::none()
    };
    Ok(reqwest::Client::builder()
        .redirect(policy)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(40))
        .build()?)
}

fn engine_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(605))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?)
}

async fn phase(reports: &mpsc::Sender<Report>, phase: &str, elapsed: Duration, bytes: Option<u64>) {
    report_phase(reports, phase, elapsed, bytes, None).await;
}

async fn report_phase(
    reports: &mpsc::Sender<Report>,
    phase: &str,
    elapsed: Duration,
    bytes: Option<u64>,
    detail: Option<String>,
) {
    tracing::info!(
        phase,
        elapsed_ms = elapsed.as_millis() as u64,
        bytes,
        ?detail,
        "worker phase"
    );
    let _ = reports
        .send(Report::Phase {
            phase: phase.into(),
            elapsed_ms: elapsed.as_millis() as u64,
            bytes,
            detail,
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_rejection_preserves_typed_context_and_validation_details() {
        let context = EngineRejection::new(
            reqwest::StatusCode::BAD_REQUEST,
            &serde_json::json!({"error":{"type":"BadRequestError","param":"input_tokens","message":"Fixture token limit"}}),
        );
        assert_eq!(
            context.error,
            EngineError {
                status: 400,
                category: Some(CONTEXT_LENGTH_EXCEEDED.into()),
                param: Some("input_tokens".into()),
            }
        );
        assert_eq!(
            context.to_string(),
            "vLLM returned HTTP 400 Bad Request: Fixture token limit"
        );

        let validation = EngineRejection::new(
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            &serde_json::json!({"error":{"type":"UnprocessableEntityError","param":"messages.1.content","message":"Fixture\nerror"}}),
        );
        assert_eq!(validation.error.status, 422);
        assert_eq!(
            validation.error.category.as_deref(),
            Some("UnprocessableEntityError")
        );
        assert_eq!(
            validation.error.param.as_deref(),
            Some("messages.1.content")
        );
        assert!(!validation.to_string().contains('\n'));
    }

    #[test]
    fn engine_rejection_with_anthropic_envelope_classifies_context_without_param() {
        let context = EngineRejection::new(
            reqwest::StatusCode::BAD_REQUEST,
            &serde_json::json!({"type":"error","error":{
                "type":"invalid_request_error","message":"This model's maximum context length is 65536 tokens."
            }}),
        );
        assert_eq!(
            context.error.category.as_deref(),
            Some(CONTEXT_LENGTH_EXCEEDED)
        );
        assert_eq!(context.error.param, None);
        let unknown = EngineRejection::new(
            reqwest::StatusCode::BAD_REQUEST,
            &serde_json::json!({"error":{"type":"invalid\ncategory","param":"fixture/param"}}),
        );
        assert_eq!(unknown.error.category, None);
        assert_eq!(unknown.error.param, None);
        assert_eq!(unknown.error.status, 400);
    }

    #[test]
    fn engine_input_preserves_original_body_and_replaces_the_internal_prefix() {
        let request = serde_json::json!({"input":"hello","inferic_prefix":[{"tokens":[99]}]});
        let payload = EngineInput {
            body: request.as_object().unwrap(),
            prefix: Vec::new(),
        };
        assert_eq!(
            serde_json::to_value(payload).unwrap(),
            serde_json::json!({"input":"hello","inferic_prefix":[]})
        );
        assert_eq!(request["inferic_prefix"][0]["tokens"][0], 99);
    }

    #[test]
    fn decodes_multiline_sse_and_split_utf8() {
        let mut decoder = SseDecoder::default();
        let body = "event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\r\ndata: \"delta\":\"é\"}\r\n\r\n";
        let split = body.find('é').unwrap() + 1;
        let mut events = Vec::new();
        decoder
            .push(&body.as_bytes()[..split], &mut events)
            .unwrap();
        assert!(events.is_empty());
        decoder
            .push(&body.as_bytes()[split..], &mut events)
            .unwrap();
        assert_eq!(events[0]["delta"], "é");
    }
}
