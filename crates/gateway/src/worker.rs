use crate::{
    app::{App, Shared, record_spot},
    env,
    http::{ApiError, api_error, auth},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use inferic_artifacts as artifacts;
use inferic_installer as installer;
use inferic_protocol::{
    CheckpointAccess, CheckpointBatch, CheckpointObject, Command, GpuCheckpoint, GuestExit,
    PendingFrame, Report, WORKER_MESSAGE_LIMIT,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;
use uuid::Uuid;

pub(crate) struct Slot {
    pub(crate) record: SlotRecord,
    pub(crate) token: String,
    pub(crate) reports: SlotReports,
    pub(crate) connected: bool,
    pub(crate) generation: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SlotRecord {
    pub(crate) id: Uuid,
    pub(crate) project: String,
    pub(crate) staging: bool,
}

#[derive(Clone)]
pub(crate) enum SlotReports {
    Staging(installer::StagingReporter),
    Inference(mpsc::UnboundedSender<SlotEvent>),
}

impl SlotReports {
    async fn closed(&self) {
        match self {
            Self::Staging(reports) => reports.closed().await,
            Self::Inference(reports) => reports.closed().await,
        }
    }

    pub(crate) fn failed(&self, message: String) {
        match self {
            Self::Staging(reports) => reports.send(installer::StagingEvent::Failed(message)),
            Self::Inference(reports) => {
                let _ = reports.send(SlotEvent::Failed(message));
            }
        }
    }

    fn disconnected(&self, reason: String) {
        match self {
            Self::Staging(reports) => reports.send(installer::StagingEvent::Disconnected),
            Self::Inference(reports) => {
                let _ = reports.send(SlotEvent::Disconnected(reason));
            }
        }
    }
}

pub(crate) enum SlotEvent {
    Connected(Arc<Worker>),
    Disconnected(String),
    StartupDetached(String),
    StartupAttached,
    Preempting,
    Handoff(bool),
    Failed(String),
}

pub(crate) struct Worker {
    pub(crate) id: Uuid,
    pub(crate) send: mpsc::UnboundedSender<Command>,
    requests: Mutex<WorkerRequests>,
    pub(crate) benchmark_available: AtomicBool,
}

struct WorkerRequests {
    accepting: bool,
    assigned: bool,
    pending: HashMap<Uuid, mpsc::UnboundedSender<WorkerEvent>>,
}

impl Worker {
    pub(crate) fn new(id: Uuid, send: mpsc::UnboundedSender<Command>) -> Self {
        Self {
            id,
            send,
            benchmark_available: AtomicBool::new(false),
            requests: Mutex::new(WorkerRequests {
                accepting: true,
                assigned: false,
                pending: HashMap::new(),
            }),
        }
    }

    pub(crate) fn benchmark_eligible(&self) -> bool {
        self.benchmark_available.load(Ordering::Acquire) && !self.send.is_closed() && {
            let requests = self.requests.lock().unwrap();
            requests.accepting && requests.pending.is_empty()
        }
    }

    pub(crate) fn register(&self, id: Uuid, sender: mpsc::UnboundedSender<WorkerEvent>) -> bool {
        let mut requests = self.requests.lock().unwrap();
        if !requests.accepting {
            return false;
        }
        requests.assigned = true;
        requests.pending.insert(id, sender);
        true
    }

    pub(crate) fn unregister(&self, id: Uuid) {
        self.requests.lock().unwrap().pending.remove(&id);
    }

    pub(crate) fn stop_accepting(&self) {
        self.requests.lock().unwrap().accepting = false;
    }

    pub(crate) fn disconnect(&self) -> (usize, bool) {
        let mut requests = self.requests.lock().unwrap();
        requests.accepting = false;
        let count = requests.pending.len();
        requests.pending.clear();
        (count, requests.assigned)
    }
}

pub(crate) enum WorkerEvent {
    Frame {
        ordinal: u64,
        pending: PendingFrame,
        received: tokio::time::Instant,
    },
    InputSaved(CheckpointObject),
    BatchSaved(CheckpointBatch),
    CacheSaved(Arc<GpuCheckpoint>),
    Draining,
    Failed {
        message: String,
        retryable: bool,
    },
}

fn authorize_worker(app: &App, id: Uuid, headers: &HeaderMap) -> Result<bool, ApiError> {
    for slots in [&app.slot, &app.draining] {
        if let Some(slot) = slots
            .lock()
            .unwrap()
            .as_ref()
            .filter(|slot| slot.record.id == id && auth(headers, &slot.token))
        {
            return Ok(slot.record.staging);
        }
    }
    Err(api_error(
        StatusCode::UNAUTHORIZED,
        "invalid worker credentials",
    ))
}

pub(crate) fn worker_binary_path() -> String {
    env("INFERIC_WORKER_BINARY", "/opt/inferic/inferic-linux-amd64")
}

pub(crate) async fn require_worker_binary() -> Result<()> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(worker_binary_path())
        .await
        .context("the Linux AMD64 worker binary is missing; rebuild the Compose image")?;
    let mut header = [0; 20];
    file.read_exact(&mut header)
        .await
        .context("worker executable has a truncated ELF header")?;
    ensure!(
        &header[..6] == b"\x7fELF\x02\x01" && header[18..20] == [0x3e, 0],
        "worker executable is not Linux AMD64; rebuild the Compose image"
    );
    Ok(())
}

pub(crate) async fn worker_file(
    State(app): State<Shared>,
    Path((id, name)): Path<(Uuid, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    authorize_worker(&app, id, &headers)?;
    if name != "inferic" {
        return Err(api_error(StatusCode::NOT_FOUND, "unknown worker file"));
    }
    let path = worker_binary_path();
    let accepts_gzip = headers
        .get_all(axum::http::header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|coding| coding.trim().eq_ignore_ascii_case("gzip"));
    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        axum::http::header::CACHE_CONTROL,
        "no-store".parse().unwrap(),
    );
    response_headers.insert(
        axum::http::header::CONTENT_TYPE,
        "application/octet-stream".parse().unwrap(),
    );
    response_headers.insert(axum::http::header::VARY, "Accept-Encoding".parse().unwrap());
    let bytes = if accepts_gzip && let Ok(bytes) = tokio::fs::read(format!("{path}.gz")).await {
        response_headers.insert(
            axum::http::header::CONTENT_ENCODING,
            "gzip".parse().unwrap(),
        );
        bytes
    } else {
        tokio::fs::read(path).await.map_err(|_| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Linux AMD64 worker binary is unavailable",
            )
        })?
    };
    if let Some(slot) = app
        .slot
        .lock()
        .unwrap()
        .as_ref()
        .filter(|slot| slot.record.id == id)
        && let SlotReports::Staging(reports) = &slot.reports
    {
        reports.binary_requested();
        let mut status = app.status.lock().unwrap();
        if status.staging.as_ref().is_some_and(|run| {
            matches!(
                run.step,
                inferic_protocol::StageStep::StartVm | inferic_protocol::StageStep::BootVm
            )
        }) {
            status.staging_step(inferic_protocol::StageStep::ConnectWorker, None);
        }
    }
    Ok((response_headers, bytes).into_response())
}

pub(crate) async fn sign_artifact(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<artifacts::SignRequest>,
) -> Result<Response, ApiError> {
    let staging = authorize_worker(&app, id, &headers)?;
    let cloud = app
        .installed
        .lock()
        .await
        .clone()
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "Nebius is unavailable"))?;
    let url = cloud
        .artifacts
        .sign(&request, staging)
        .map_err(|error| api_error(StatusCode::FORBIDDEN, error))?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!({"url": url})),
    )
        .into_response())
}

#[derive(Default)]
pub(crate) struct CheckpointAccessState {
    pub worker: Option<Uuid>,
    keys: HashSet<String>,
    snapshots: HashSet<Uuid>,
}

pub(crate) async fn sign_checkpoint(
    State(app): State<Shared>,
    Path(worker): Path<Uuid>,
    headers: HeaderMap,
    Json(access): Json<CheckpointAccess>,
) -> Result<Response, ApiError> {
    if authorize_worker(&app, worker, &headers)? {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "inference worker required",
        ));
    }
    let cloud = app
        .installed
        .lock()
        .await
        .clone()
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "Nebius is unavailable"))?;
    let object = &access.object;
    let mut checkpoints = app.checkpoint_keys.lock().unwrap();
    let state = checkpoints
        .get(&access.request)
        .filter(|state| state.worker == Some(worker))
        .ok_or_else(|| {
            api_error(
                StatusCode::FORBIDDEN,
                "checkpoint request is not assigned to worker",
            )
        })?;
    let permitted = if access.write {
        object.key
            == format!(
                "checkpoints/{}/{}/{worker}/{}",
                app.owner, access.request, object.sha256
            )
            && (1..=WORKER_MESSAGE_LIMIT + 256 * 1024).contains(&object.bytes)
    } else {
        state.keys.contains(&object.key)
            || state.snapshots.iter().any(|snapshot| {
                checkpoints
                    .get(snapshot)
                    .is_some_and(|state| state.keys.contains(&object.key))
            })
    };
    if !permitted {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "checkpoint object is outside the request",
        ));
    }
    let method = if access.write { "PUT" } else { "GET" };
    let owner_request = object
        .key
        .split('/')
        .nth(2)
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or_else(|| api_error(StatusCode::FORBIDDEN, "invalid checkpoint key"))?;
    let url = cloud
        .artifacts
        .sign_checkpoint(app.owner, owner_request, method, &object.key)
        .map_err(|error| api_error(StatusCode::FORBIDDEN, error))?;
    if access.write {
        checkpoints
            .get_mut(&access.request)
            .unwrap()
            .keys
            .insert(object.key.clone());
    }
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!({ "url": url })),
    )
        .into_response())
}

pub(crate) fn purge_checkpoints(app: &Shared, id: Uuid) {
    let mut registry = app.checkpoint_keys.lock().unwrap();
    let Some(state) = registry.remove(&id) else {
        return;
    };
    for snapshot in &state.snapshots {
        if !registry
            .values()
            .any(|state| state.snapshots.contains(snapshot))
            && let Some(cache) = registry.remove(snapshot)
        {
            delete_checkpoints(app, *snapshot, cache);
        }
    }
    delete_checkpoints(app, id, state);
}

fn delete_checkpoints(app: &Shared, id: Uuid, state: CheckpointAccessState) {
    if state.keys.is_empty() {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        let Some(cloud) = app.installed.lock().await.clone() else {
            return;
        };
        for delay in [0, 5, 60] {
            if delay > 0 {
                tokio::time::sleep(Duration::from_secs(delay)).await;
            }
            let owner = app.owner;
            let mut results = futures::stream::iter(state.keys.clone())
                .map(|key| {
                    let cloud = cloud.clone();
                    async move { cloud.artifacts.delete_checkpoint(owner, id, &key).await }
                })
                .buffer_unordered(8);
            while let Some(result) = results.next().await {
                if let Err(error) = result {
                    tracing::warn!(request = %id, %error, "checkpoint cleanup failed");
                }
            }
        }
    });
}

pub(crate) async fn connect(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    authorize_worker(&app, id, &headers)?;
    if app
        .slot
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|slot| slot.record.id == id && slot.connected)
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "worker control connection is still attached",
        ));
    }
    Ok(ws
        .max_message_size(WORKER_MESSAGE_LIMIT)
        .max_frame_size(WORKER_MESSAGE_LIMIT)
        .on_upgrade(move |socket| worker_socket(app, id, socket)))
}

pub(crate) async fn guest_exit(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(exit): Json<GuestExit>,
) -> Result<StatusCode, ApiError> {
    let staging = authorize_worker(&app, id, &headers)?;
    if [&exit.result, &exit.code, &exit.status]
        .iter()
        .any(|value| {
            value.is_empty()
                || value.len() > 32
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid systemd exit status",
        ));
    }
    if !staging {
        record_spot(app.store.worker_log(
            id,
            "service",
            &format!(
                "systemd result {} · {} {}",
                exit.result, exit.code, exit.status
            ),
            None,
            None,
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn worker_socket(app: Shared, id: Uuid, socket: WebSocket) {
    let (events, staging, generation) = {
        let mut slot = app.slot.lock().unwrap();
        let Some(slot) = slot
            .as_mut()
            .filter(|slot| slot.record.id == id && !slot.connected)
        else {
            return;
        };
        slot.connected = true;
        slot.generation += 1;
        if slot.generation > 1
            && let SlotReports::Inference(reports) = &slot.reports
        {
            let _ = reports.send(SlotEvent::StartupAttached);
        }
        (slot.reports.clone(), slot.record.staging, slot.generation)
    };
    let (send, mut commands) = mpsc::unbounded_channel();
    let worker = Arc::new(Worker::new(id, send));
    if let SlotReports::Staging(reports) = &events {
        reports.send(installer::StagingEvent::Connected);
    } else {
        record_spot(app.store.worker_connected(id));
        let manifest = app.manifest.lock().unwrap().clone();
        let Some(manifest) = manifest else {
            events.failed("the gateway has no verified artifact manifest".into());
            return;
        };
        let cloud = app.installed.lock().await.clone();
        let urls = match cloud {
            Some(cloud) => cloud
                .artifacts
                .download_urls(&manifest)
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "worker will request artifact URLs individually");
                    Default::default()
                }),
            None => Default::default(),
        };
        let _ = worker.send.send(Command::Artifacts {
            manifest,
            urls,
            owner: app.owner,
        });
    }
    let (mut sink, mut source) = socket.split();
    let writer = async {
        let mut ping = tokio::time::interval(Duration::from_secs(15));
        loop {
            let message = tokio::select! {
                _ = ping.tick() => Message::Ping(Default::default()),
                command = commands.recv() => {
                    let command = command?;
                    let Ok(encoded) = serde_json::to_string(&command) else {
                        return Some("Gateway could not encode a worker command".into());
                    };
                    Message::Text(encoded.into())
                }
            };
            if sink.send(message).await.is_err() {
                return Some("Gateway could not write to the worker WebSocket".into());
            }
        }
    };
    let mut preempting = false;
    let reader = async {
        loop {
            let message = match tokio::time::timeout(Duration::from_secs(35), source.next()).await {
                Ok(Some(Ok(message))) => message,
                Ok(Some(Err(error))) => {
                    tracing::warn!(worker = %id, %error, "worker WebSocket read failed");
                    return Some("Gateway could not read from the worker WebSocket".into());
                }
                Ok(None) => return Some("Worker WebSocket ended without a close frame".into()),
                Err(_) => return Some("Worker WebSocket sent no frames for 35 seconds".into()),
            };
            match message {
                Message::Text(message) => {
                    let Ok(report) = serde_json::from_str::<Report>(&message) else {
                        return Some("Worker sent an invalid WebSocket report".into());
                    };
                    match report {
                        Report::BenchmarkAvailable if !staging => {
                            worker.benchmark_available.store(true, Ordering::Release);
                        }
                        Report::Benchmark { id, event } if !staging => {
                            crate::benchmarks::report(&app, &worker, id, event).await;
                        }
                        Report::Resources { sample } if !staging => {
                            let reservation = app.benchmark.lock().unwrap();
                            if !reservation
                                .current
                                .as_ref()
                                .is_some_and(|(_, worker)| worker.id == id)
                            {
                                app.metrics.worker_sample(id, sample);
                            }
                        }
                        Report::Ready { context } => {
                            if let SlotReports::Inference(reports) = &events
                                && context == artifacts::CONTEXT_LIMIT
                            {
                                let _ = reports.send(SlotEvent::Connected(worker.clone()));
                            } else {
                                events.failed(
                                    "worker context window differs from the configured profile"
                                        .into(),
                                );
                                return None;
                            }
                        }
                        Report::Phase {
                            phase,
                            elapsed_ms,
                            bytes,
                            detail,
                        } => {
                            if !staging {
                                let mut label = phase.replace('_', " ");
                                if let Some(detail) =
                                    detail.as_deref().filter(|text| !text.is_empty())
                                {
                                    label.push_str(" · ");
                                    label.extend(
                                        detail.chars().filter(|c| !c.is_control()).take(512),
                                    );
                                }
                                record_spot(app.store.worker_log(
                                    id,
                                    "phase",
                                    &label,
                                    Some(elapsed_ms),
                                    bytes,
                                ));
                            }
                        }
                        Report::WorkerPhase { update } if !staging => {
                            record_spot(app.store.worker_phase(id, update));
                        }
                        Report::StageProgress { step, transfer } if staging => {
                            let mut status = app.status.lock().unwrap();
                            if status.staging.as_ref().is_some_and(|run| {
                                !matches!(
                                    run.step,
                                    inferic_protocol::StageStep::ReleaseVm
                                        | inferic_protocol::StageStep::Ready
                                )
                            }) {
                                status.staging_step(step, transfer);
                            }
                        }
                        Report::StageProgress { .. } => {}
                        Report::Staged { .. } => match &events {
                            SlotReports::Staging(reports) => {
                                reports.send(installer::StagingEvent::Published)
                            }
                            SlotReports::Inference(_) => {
                                return Some("Inference worker sent a staging report".into());
                            }
                        },
                        Report::Failed {
                            id: None, message, ..
                        } => {
                            events.failed(message);
                            return None;
                        }
                        Report::Failed {
                            id: Some(id),
                            message,
                            retryable,
                        } => {
                            deliver(&worker, id, WorkerEvent::Failed { message, retryable }).await;
                        }
                        Report::Draining { id } if !staging => {
                            deliver(&worker, id, WorkerEvent::Draining).await;
                        }
                        Report::Frame {
                            id,
                            ordinal,
                            pending,
                        } if !staging => {
                            deliver(
                                &worker,
                                id,
                                WorkerEvent::Frame {
                                    ordinal,
                                    pending,
                                    received: tokio::time::Instant::now(),
                                },
                            )
                            .await
                        }
                        Report::InputSaved { id, object } if !staging => {
                            deliver(&worker, id, WorkerEvent::InputSaved(object)).await
                        }
                        Report::BatchSaved { id, batch } if !staging => {
                            deliver(&worker, id, WorkerEvent::BatchSaved(batch)).await
                        }
                        Report::Preempting if !staging => {
                            preempting = true;
                            worker.stop_accepting();
                            app.checkpoint_keys
                                .lock()
                                .unwrap()
                                .entry(id)
                                .or_insert_with(|| CheckpointAccessState {
                                    worker: Some(id),
                                    ..Default::default()
                                });
                            if let SlotReports::Inference(reports) = &events {
                                let _ = reports.send(SlotEvent::Preempting);
                            }
                        }
                        Report::Handoff { gpu } if !staging => {
                            let gpu = gpu.filter(|snapshot| snapshot.worker == id);
                            let saved = gpu.is_some();
                            if let Some(gpu) = gpu {
                                let active: Vec<_> = worker
                                    .requests
                                    .lock()
                                    .unwrap()
                                    .pending
                                    .keys()
                                    .copied()
                                    .collect();
                                let attached = {
                                    let mut registry = app.checkpoint_keys.lock().unwrap();
                                    active
                                        .into_iter()
                                        .filter(|request| {
                                            if let Some(state) = registry.get_mut(request)
                                                && state.worker == Some(id)
                                            {
                                                state.snapshots.insert(id);
                                                true
                                            } else {
                                                false
                                            }
                                        })
                                        .collect::<Vec<_>>()
                                };
                                let gpu = Arc::new(gpu);
                                for request in attached {
                                    deliver(&worker, request, WorkerEvent::CacheSaved(gpu.clone()))
                                        .await;
                                }
                            }
                            if let SlotReports::Inference(reports) = &events {
                                let _ = reports.send(SlotEvent::Handoff(saved));
                            }
                            return None;
                        }
                        _ => return Some("Worker sent a report unexpected for its mode".into()),
                    }
                }
                Message::Close(frame) => {
                    return Some(match frame {
                        Some(frame) => format!("Worker WebSocket closed with code {}", frame.code),
                        None => "Worker WebSocket closed without a status code".into(),
                    });
                }
                _ => {}
            }
        }
    };
    let disconnect = tokio::select! {
        reason = writer => reason,
        reason = reader => reason,
        _ = events.closed() => None,
    };
    app.metrics.worker_disconnected(id);
    let (pending, assigned) = worker.disconnect();
    crate::benchmarks::worker_lost(
        &app,
        id,
        if preempting {
            "Provider preemption"
        } else {
            "Worker control connection lost"
        },
    );

    {
        let mut registry = app.checkpoint_keys.lock().unwrap();
        if !registry.values().any(|state| state.snapshots.contains(&id))
            && let Some(snapshot) = registry.remove(&id)
        {
            delete_checkpoints(&app, id, snapshot);
        }
    }
    app.ready.send_if_modified(|ready| {
        if ready
            .as_ref()
            .is_some_and(|ready| Arc::ptr_eq(ready, &worker))
        {
            ready.take();
            true
        } else {
            false
        }
    });
    if let Some(reason) = disconnect {
        if !staging {
            record_spot(app.store.worker_log(
                id,
                "connection",
                &format!("{reason} · {pending} requests assigned at disconnect"),
                None,
                None,
            ));
        }
        let mut active = app.slot.lock().unwrap();
        if let Some(slot) = active
            .as_mut()
            .filter(|slot| slot.record.id == id && slot.generation == generation)
            && !staging
            && !assigned
            && !preempting
        {
            let SlotReports::Inference(reports) = &slot.reports else {
                unreachable!()
            };
            slot.connected = false;
            let _ = reports.send(SlotEvent::StartupDetached(reason));
        } else {
            events.disconnected(reason);
        }
    }
}

pub(crate) async fn deliver(worker: &Worker, id: Uuid, event: WorkerEvent) {
    let sender = worker.requests.lock().unwrap().pending.get(&id).cloned();
    if let Some(sender) = sender {
        let _ = sender.send(event);
    }
}
