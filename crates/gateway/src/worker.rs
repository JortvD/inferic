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
use inferic_protocol::{
    CheckpointAccess, CheckpointBatch, CheckpointObject, Command, EngineError,
    GPU_CACHE_BLOCK_LIMIT, GpuCheckpoint, GuestExit, HANDOFF_SESSION_ERROR_HEADER, Handoff,
    HandoffRegistration, PendingFrame, PhaseStatus, Report, WORKER_MESSAGE_LIMIT, WaitKind,
    WorkerPhase,
    control::{Outbox, PLANNED_DRAIN_HEADER, SESSION_HEADER},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

pub(crate) struct Slot {
    pub(crate) record: SlotRecord,
    pub(crate) token: String,
    pub(crate) reports: SlotReports,
    pub(crate) connected: bool,
    pub(crate) stop_requested: bool,
    pub(crate) generation: u64,
    pub(crate) control: Option<Arc<ControlSession>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SlotRecord {
    pub(crate) id: Uuid,
    pub(crate) project: String,
    pub(crate) staging: bool,
}

#[derive(Clone)]
pub(crate) struct SlotReports(pub(crate) mpsc::UnboundedSender<SlotEvent>);

impl SlotReports {
    pub(crate) fn failed(&self, message: String) {
        let _ = self.0.send(SlotEvent::Failed(message));
    }
}

pub(crate) enum SlotEvent {
    Connected(Arc<Worker>),
    Disconnected(String),
    StartupDetached(String),
    ControlDetached(String),
    EngineRecovering,
    StartupAttached,
    Preempting,
    Migrated,
    StopRequested,
    Handoff(HandoffOutcome),
    Failed(String),
}

pub(crate) enum HandoffOutcome {
    Published,
    NoActiveRequests,
    NoUsableCheckpoint,
}

pub(crate) struct HandoffReceipt {
    token: String,
    digest: [u8; 32],
    expires: tokio::time::Instant,
}

pub(crate) struct Worker {
    pub(crate) id: Uuid,
    pub(crate) send: mpsc::UnboundedSender<Command>,
    requests: Mutex<WorkerRequests>,
    pub(crate) benchmark_available: AtomicBool,
    pub(crate) planned_drain: AtomicBool,
}

pub(crate) struct ControlSession {
    runner: Option<Uuid>,
    worker: Arc<Worker>,
    commands: tokio::sync::Mutex<mpsc::UnboundedReceiver<Command>>,
    outbox: Mutex<Outbox>,
    reports_applied: watch::Sender<u64>,
    pub(crate) handoff_deadline: Mutex<Option<tokio::time::Instant>>,
    handoff_registration: tokio::sync::Mutex<()>,
}

impl ControlSession {
    fn new(id: Uuid, runner: Option<Uuid>) -> Self {
        let (send, commands) = mpsc::unbounded_channel();
        Self {
            runner,
            worker: Arc::new(Worker::new(id, send)),
            commands: tokio::sync::Mutex::new(commands),
            outbox: Mutex::default(),
            reports_applied: watch::channel(0).0,
            handoff_deadline: Mutex::default(),
            handoff_registration: tokio::sync::Mutex::default(),
        }
    }

    pub(crate) fn disconnect(&self) {
        self.worker.disconnect();
    }
}

struct WorkerRequests {
    accepting: bool,
    online: bool,
    assigned: bool,
    pending: HashMap<Uuid, (u32, mpsc::UnboundedSender<WorkerEvent>)>,
}

impl Worker {
    pub(crate) fn new(id: Uuid, send: mpsc::UnboundedSender<Command>) -> Self {
        Self {
            id,
            send,
            benchmark_available: AtomicBool::new(false),
            planned_drain: AtomicBool::new(false),
            requests: Mutex::new(WorkerRequests {
                accepting: true,
                online: true,
                assigned: false,
                pending: HashMap::new(),
            }),
        }
    }

    pub(crate) fn benchmark_eligible(&self) -> bool {
        self.benchmark_available.load(Ordering::Acquire) && !self.send.is_closed() && {
            let requests = self.requests.lock().unwrap();
            requests.accepting && requests.online && requests.pending.is_empty()
        }
    }

    #[cfg(test)]
    pub(crate) fn register(&self, id: Uuid, sender: mpsc::UnboundedSender<WorkerEvent>) -> bool {
        self.register_attempt(id, 0, sender)
    }

    pub(crate) fn register_attempt(
        &self,
        id: Uuid,
        attempt: u32,
        sender: mpsc::UnboundedSender<WorkerEvent>,
    ) -> bool {
        let mut requests = self.requests.lock().unwrap();
        if !requests.accepting || !requests.online {
            return false;
        }
        requests.assigned = true;
        requests.pending.insert(id, (attempt, sender));
        true
    }

    pub(crate) fn unregister(&self, id: Uuid) {
        self.requests.lock().unwrap().pending.remove(&id);
    }

    fn current_attempt(&self, id: Uuid, attempt: u32) -> bool {
        self.requests
            .lock()
            .unwrap()
            .pending
            .get(&id)
            .is_some_and(|(current, _)| *current == attempt)
    }

    fn announce(&self, make_event: impl Fn() -> WorkerEvent) {
        for (_, sender) in self.requests.lock().unwrap().pending.values() {
            let _ = sender.send(make_event());
        }
    }

    pub(crate) fn online(&self, online: bool) {
        self.requests.lock().unwrap().online = online;
    }

    pub(crate) fn can_accept(&self) -> bool {
        let requests = self.requests.lock().unwrap();
        requests.accepting && requests.online && !self.send.is_closed()
    }

    pub(crate) fn while_accepting<T>(&self, publish: impl FnOnce() -> T) -> Option<T> {
        let requests = self.requests.lock().unwrap();
        (requests.accepting && requests.online && !self.send.is_closed()).then(publish)
    }

    pub(crate) fn stop_accepting(&self) {
        self.requests.lock().unwrap().accepting = false;
    }

    pub(crate) fn disconnect(&self) -> (usize, bool) {
        let mut requests = self.requests.lock().unwrap();
        requests.accepting = false;
        requests.online = false;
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
    CheckpointMeasurement {
        pressure: inferic_protocol::checkpoints::Pressure,
        recovery: Option<inferic_protocol::checkpoints::Recovery>,
    },
    EngineRestart,
    Wait {
        kind: WaitKind,
        active: bool,
    },
    Draining,
    Failed {
        message: String,
        retryable: bool,
        engine_error: Option<EngineError>,
    },
}

pub(crate) fn authorize_worker(app: &App, id: Uuid, headers: &HeaderMap) -> Result<bool, ApiError> {
    if let Some(staging) = app.with_connectable_slot(id, |slot| {
        slot.filter(|slot| auth(headers, &slot.token))
            .map(|slot| slot.record.staging)
    }) {
        return Ok(staging);
    }
    if let Some(slot) = app
        .draining
        .lock()
        .unwrap()
        .get(&id)
        .filter(|slot| auth(headers, &slot.token))
    {
        return Ok(slot.record.staging);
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
    pub(crate) last_worker: Option<Uuid>,
    pub(crate) keys: HashSet<String>,
    pub(crate) snapshots: HashSet<Uuid>,
    pub(crate) gpu: Option<Arc<GpuCheckpoint>>,
}

#[derive(Deserialize)]
pub(crate) struct RuntimeCacheAccess {
    digest: String,
    checksum: Option<String>,
}

pub(crate) async fn sign_runtime_cache(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(access): Json<RuntimeCacheAccess>,
) -> Result<Response, ApiError> {
    if authorize_worker(&app, id, &headers)? {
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
    let method = if access.checksum.is_some() {
        "PUT"
    } else {
        "GET"
    };
    let url = cloud
        .artifacts
        .sign_runtime_cache(
            app.owner,
            method,
            &access.digest,
            access.checksum.as_deref(),
        )
        .map_err(|error| api_error(StatusCode::FORBIDDEN, error))?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!({"url": url})),
    )
        .into_response())
}

pub(crate) fn prepare_handoff(app: &App, id: Uuid) {
    app.checkpoint_keys
        .lock()
        .unwrap()
        .entry(id)
        .or_insert_with(|| CheckpointAccessState {
            worker: Some(id),
            ..Default::default()
        });
}

pub(crate) async fn handoff(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(registration): Json<HandoffRegistration>,
) -> Result<Response, ApiError> {
    let digest = Sha256::digest(
        serde_json::to_vec(&registration).map_err(|error| crate::http::internal(error.into()))?,
    )
    .into();
    if let Some(receipt) = handoff_receipt(&app, id, &headers, digest) {
        return receipt.map(IntoResponse::into_response);
    }
    let draining = app.draining.lock().unwrap().get(&id).map(|slot| {
        (
            slot.record.staging,
            slot.token.clone(),
            slot.control.clone(),
            slot.reports.clone(),
        )
    });
    let Some((staging, token, control, reports)) = draining else {
        // The first successful registration can release the draining slot
        // while a retransmission is looking it up.
        if let Some(receipt) = handoff_receipt(&app, id, &headers, digest) {
            return receipt.map(IntoResponse::into_response);
        }
        authorize_worker(&app, id, &headers)?;
        return Err(api_error(StatusCode::CONFLICT, "worker is not draining"));
    };
    if !auth(&headers, &token) {
        return Err(api_error(
            StatusCode::UNAUTHORIZED,
            "invalid worker credentials",
        ));
    }
    if staging {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "inference worker required",
        ));
    }
    let control =
        control.ok_or_else(|| api_error(StatusCode::CONFLICT, "worker has no control session"))?;
    let _registration = control.handoff_registration.lock().await;
    if let Some(receipt) = handoff_receipt(&app, id, &headers, digest) {
        return receipt.map(IntoResponse::into_response);
    }
    handoff_deadline(&control)?;
    let HandoffRegistration {
        handoff,
        mut sessions,
    } = registration;
    if matches!(handoff, Handoff::NoActiveRequests)
        && app
            .checkpoint_keys
            .lock()
            .unwrap()
            .iter()
            .any(|(request, state)| *request != id && state.worker == Some(id))
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "worker requests are still finishing",
        ));
    }
    if !sessions.is_empty() {
        // Validate the active checkpoint before persisting any optional sessions.
        if let Handoff::Checkpoint { gpu } = &handoff {
            validate_handoff_checkpoint(&app.checkpoint_keys.lock().unwrap(), app.owner, id, gpu)?;
        }
        let storage = app.clone();
        let registration_error =
            tokio::task::spawn_blocking(move || save_handoff_sessions(&storage, id, &mut sessions))
                .await
                .map_err(|error| crate::http::internal(error.into()))?;
        if let Some((status, detail)) = registration_error {
            // Leave the worker draining and the registration retryable.
            return Ok((
                status,
                [(HANDOFF_SESSION_ERROR_HEADER, "1")],
                api_error(status, detail).1,
            )
                .into_response());
        }
    }
    let expires = handoff_deadline(&control)?;
    let outcome = register_handoff(&app, &control.worker, handoff)?;
    app.handoff_receipts.lock().unwrap().insert(
        id,
        HandoffReceipt {
            token,
            digest,
            expires,
        },
    );
    let _ = reports.0.send(SlotEvent::Handoff(outcome));
    let app = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep_until(expires).await;
        app.handoff_receipts.lock().unwrap().remove(&id);
    });
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn handoff_receipt(
    app: &App,
    id: Uuid,
    headers: &HeaderMap,
    digest: [u8; 32],
) -> Option<Result<StatusCode, ApiError>> {
    let receipts = app.handoff_receipts.lock().unwrap();
    let receipt = receipts.get(&id)?;
    Some(
        if !auth(headers, &receipt.token) || receipt.expires <= tokio::time::Instant::now() {
            Err(api_error(
                StatusCode::UNAUTHORIZED,
                "invalid worker credentials",
            ))
        } else if receipt.digest == digest {
            Ok(StatusCode::NO_CONTENT)
        } else {
            Err(api_error(
                StatusCode::CONFLICT,
                "handoff already registered",
            ))
        },
    )
}

fn handoff_deadline(control: &ControlSession) -> Result<tokio::time::Instant, ApiError> {
    (*control.handoff_deadline.lock().unwrap())
        .filter(|deadline| *deadline > tokio::time::Instant::now())
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "worker handoff window is closed"))
}

fn save_handoff_sessions(
    app: &Shared,
    id: Uuid,
    sessions: &mut [inferic_protocol::SessionSnapshot],
) -> Option<(StatusCode, &'static str)> {
    let began = std::time::Instant::now();
    let error =
        if let Err(error) = crate::session_cache::validate_snapshots(app.owner, id, sessions) {
            tracing::warn!(worker = %id, %error, "invalid session checkpoint manifest");
            Some((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid session checkpoint manifest.",
            ))
        } else if let Err(error) = app.store.save_session_snapshots(sessions) {
            tracing::warn!(worker = %id, %error, "could not publish session checkpoints");
            Some((
                StatusCode::SERVICE_UNAVAILABLE,
                "Session checkpoint storage is unavailable.",
            ))
        } else {
            None
        };
    let (status, detail) = match error {
        Some((_, detail)) => (PhaseStatus::Failed, detail.into()),
        None => (
            PhaseStatus::Done,
            format!(
                "Registered {} completed session checkpoints.",
                sessions.len()
            ),
        ),
    };
    record_spot(app.store.worker_phase(
        id,
        WorkerPhase {
            key: "session_kv_register".into(),
            title: "Register completed session checkpoints".into(),
            status,
            elapsed_ms: began.elapsed().as_millis() as u64,
            measured_start_ms: None,
            detail: Some(detail),
            transfer: None,
        },
    ));
    error
}

fn validate_handoff_checkpoint(
    registry: &HashMap<Uuid, CheckpointAccessState>,
    owner: Uuid,
    id: Uuid,
    gpu: &GpuCheckpoint,
) -> Result<(), ApiError> {
    let valid = registry.get(&id).is_some_and(|state| {
        gpu.worker == id
            && !gpu.files.is_empty()
            && gpu.files.iter().all(|file| {
                let object = &file.object;
                artifacts::valid_path(&file.path)
                    && artifacts::valid_digest(&object.sha256)
                    && (1..=GPU_CACHE_BLOCK_LIMIT).contains(&object.bytes)
                    && object.key == format!("checkpoints/{owner}/{id}/{id}/{}", object.sha256)
                    && state.keys.contains(&object.key)
            })
    });
    if valid {
        Ok(())
    } else {
        Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid GPU checkpoint manifest",
        ))
    }
}

fn register_handoff(
    app: &Shared,
    worker: &Worker,
    handoff: Handoff,
) -> Result<HandoffOutcome, ApiError> {
    let began = std::time::Instant::now();
    let id = worker.id;
    let (outcome, attached) = match handoff {
        Handoff::NoActiveRequests => (HandoffOutcome::NoActiveRequests, 0),
        Handoff::NoUsableCheckpoint => (HandoffOutcome::NoUsableCheckpoint, 0),
        Handoff::Checkpoint { gpu } => {
            let mut registry = app.checkpoint_keys.lock().unwrap();
            validate_handoff_checkpoint(&registry, app.owner, id, &gpu)?;
            let attached: Vec<_> = registry
                .iter_mut()
                .filter_map(|(request, state)| {
                    if *request != id && state.worker.or(state.last_worker) == Some(id) {
                        state.snapshots.insert(id);
                        Some(*request)
                    } else {
                        None
                    }
                })
                .collect();
            if attached.is_empty() {
                (HandoffOutcome::NoActiveRequests, 0)
            } else {
                let gpu = Arc::new(gpu);
                registry.get_mut(&id).unwrap().gpu = Some(gpu.clone());
                drop(registry);
                let requests = worker.requests.lock().unwrap();
                for request in &attached {
                    if let Some((_, sender)) = requests.pending.get(request) {
                        let _ = sender.send(WorkerEvent::CacheSaved(gpu.clone()));
                    }
                }
                (HandoffOutcome::Published, attached.len())
            }
        }
    };
    let (status, detail) = match outcome {
        HandoffOutcome::Published => (
            PhaseStatus::Done,
            format!("Checkpoint registered for {attached} requests."),
        ),
        HandoffOutcome::NoActiveRequests => (
            PhaseStatus::Skipped,
            "No active requests needed recovery.".into(),
        ),
        HandoffOutcome::NoUsableCheckpoint => (
            PhaseStatus::Skipped,
            "No usable GPU checkpoint was available.".into(),
        ),
    };
    app.metrics
        .checkpoint_handoff(id, matches!(outcome, HandoffOutcome::Published));
    let update = WorkerPhase {
        key: "gpu_export/register".into(),
        title: "Register checkpoint for request recovery".into(),
        status,
        elapsed_ms: began.elapsed().as_millis() as u64,
        measured_start_ms: None,
        detail: Some(detail),
        transfer: None,
    };
    // Telemetry can wait for SQLite after the checkpoint has been attached.
    let app = app.clone();
    tokio::task::spawn_blocking(move || record_spot(app.store.worker_phase(id, update)));
    Ok(outcome)
}

pub(crate) fn release_handoff_checkpoint(app: &Shared, id: Uuid) {
    let mut registry = app.checkpoint_keys.lock().unwrap();
    if !registry.values().any(|state| state.snapshots.contains(&id))
        && let Some(cache) = registry.remove(&id)
    {
        delete_checkpoints(app, id, cache);
    }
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
        let limit = if access.request == worker {
            GPU_CACHE_BLOCK_LIMIT
        } else {
            WORKER_MESSAGE_LIMIT + 256 * 1024
        };
        object.key
            == format!(
                "checkpoints/{}/{}/{worker}/{}",
                app.owner, access.request, object.sha256
            )
            && (1..=limit).contains(&object.bytes)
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
                    async move {
                        let result = cloud.artifacts.delete_checkpoint(owner, id, &key).await;
                        (key, result)
                    }
                })
                .buffer_unordered(8);
            while let Some((key, result)) = results.next().await {
                if let Err(error) = result {
                    tracing::warn!(request = %id, %error, "checkpoint cleanup failed");
                } else {
                    record_spot(app.store.cost_checkpoint(
                        Uuid::new_v4(),
                        id,
                        &key,
                        "delete",
                        0,
                        false,
                    ));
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
    let runner = headers
        .get(SESSION_HEADER)
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| Uuid::try_parse(value).ok())
                .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "Invalid worker control session"))
        })
        .transpose()?;
    let planned_drain = runner.is_some()
        && headers
            .get(PLANNED_DRAIN_HEADER)
            .is_some_and(|value| value == "1");
    app.with_connectable_slot(id, |slot| {
        let slot =
            slot.ok_or_else(|| api_error(StatusCode::FORBIDDEN, "Worker is shutting down"))?;
        if slot
            .control
            .as_ref()
            .is_some_and(|control| control.runner != runner)
        {
            return Err(api_error(
                StatusCode::FORBIDDEN,
                "Worker control session does not match",
            ));
        }
        if slot.connected {
            return Err(api_error(
                StatusCode::CONFLICT,
                "worker control connection is still attached",
            ));
        }
        Ok(())
    })?;
    Ok(ws
        .max_message_size(WORKER_MESSAGE_LIMIT)
        .max_frame_size(WORKER_MESSAGE_LIMIT)
        .on_upgrade(move |socket| worker_socket(app, id, runner, planned_drain, socket)))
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

async fn send_worker(
    sink: &mut futures::stream::SplitSink<WebSocket, Message>,
    command: &Command,
) -> Result<()> {
    sink.send(Message::Text(serde_json::to_string(command)?.into()))
        .await?;
    Ok(())
}

async fn worker_socket(
    app: Shared,
    id: Uuid,
    runner: Option<Uuid>,
    planned_drain: bool,
    socket: WebSocket,
) {
    let Some((events, generation, control, fresh)) = app.with_connectable_slot(id, |slot| {
        let slot = slot.filter(|slot| !slot.connected)?;
        if slot
            .control
            .as_ref()
            .is_some_and(|control| control.runner != runner)
        {
            return None;
        }
        let fresh = slot.control.is_none();
        let control = slot
            .control
            .clone()
            .unwrap_or_else(|| Arc::new(ControlSession::new(id, runner)));
        if runner.is_some() {
            slot.control = Some(control.clone());
        }
        slot.connected = true;
        slot.generation += 1;
        if slot.generation > 1 && !control.worker.requests.lock().unwrap().assigned {
            let _ = slot.reports.0.send(SlotEvent::StartupAttached);
        }
        control
            .worker
            .planned_drain
            .store(planned_drain, Ordering::Release);
        Some((slot.reports.clone(), slot.generation, control, fresh))
    }) else {
        return;
    };
    let worker = control.worker.clone();
    record_spot(app.store.worker_connected(id));
    let manifest = app.manifest.lock().unwrap().clone();
    let Some(manifest) = manifest else {
        events.failed("the gateway has no verified artifact manifest".into());
        return;
    };
    if fresh {
        let _ = worker.send.send(Command::Artifacts {
            manifest,
            urls: Default::default(),
            owner: app.owner,
        });
    }
    let (mut sink, mut source) = socket.split();
    let writer = async {
        let mut commands = control.commands.lock().await;
        let mut reports = control.reports_applied.subscribe();
        if runner.is_some() {
            let applied = *reports.borrow_and_update();
            if applied > 0
                && send_worker(&mut sink, &Command::ControlAck { sequence: applied })
                    .await
                    .is_err()
            {
                return Some("Gateway could not acknowledge worker replay".into());
            }
            let replay = control
                .outbox
                .lock()
                .unwrap()
                .replay()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            for message in replay {
                if sink.send(Message::Text(message.into())).await.is_err() {
                    return Some("Gateway could not replay worker commands".into());
                }
            }
        }
        let mut ping = tokio::time::interval(Duration::from_secs(15));
        loop {
            let message = tokio::select! {
                _ = ping.tick() => Message::Ping(Default::default()),
                result = reports.changed(), if runner.is_some() => {
                    result.ok()?;
                    let sequence = *reports.borrow_and_update();
                    Message::Text(serde_json::to_string(&Command::ControlAck { sequence }).ok()?.into())
                }
                command = commands.recv() => {
                    let command = command?;
                    let encoded = if runner.is_some() {
                        let mut outbox = control.outbox.lock().unwrap();
                        let sequence = outbox.next();
                        let encoded = serde_json::to_string(&Command::Reliable { sequence, message: Box::new(command) }).ok()?;
                        if !outbox.push(sequence, encoded.clone()) {
                            events.failed("Worker command replay budget exhausted".into());
                            return None;
                        }
                        encoded
                    } else {
                        serde_json::to_string(&command).ok()?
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
                    let (report, applied) = match report {
                        Report::ControlAck { sequence } if runner.is_some() => {
                            if !control.outbox.lock().unwrap().acknowledge(sequence) {
                                return Some("Worker acknowledged an unsent command".into());
                            }
                            continue;
                        }
                        Report::Reliable { sequence, message } if runner.is_some() => {
                            let last = *control.reports_applied.borrow();
                            if sequence <= last {
                                continue;
                            }
                            if sequence != last + 1 {
                                return Some("Worker report replay is out of order".into());
                            }
                            (*message, Some(sequence))
                        }
                        report => (report, None),
                    };
                    let report = match report {
                        Report::Attempt {
                            id,
                            attempt,
                            message,
                        } => {
                            if !worker.current_attempt(id, attempt)
                                || message.inference_request() != Some(id)
                                || matches!(*message, Report::Attempt { .. })
                            {
                                if let Some(sequence) = applied {
                                    control.reports_applied.send_replace(sequence);
                                }
                                continue;
                            }
                            *message
                        }
                        report => report,
                    };
                    match report {
                        Report::EngineRecovering => {
                            app.metrics.clear_worker_sample(id);
                            worker.online(false);
                            app.ready.send_if_modified(|ready| {
                                if ready
                                    .as_ref()
                                    .is_some_and(|candidate| Arc::ptr_eq(candidate, &worker))
                                {
                                    ready.take();
                                    true
                                } else {
                                    false
                                }
                            });
                            let _ = events.0.send(SlotEvent::EngineRecovering);
                            worker.announce(|| WorkerEvent::EngineRestart);
                        }
                        Report::CheckpointMeasurement {
                            id,
                            pressure,
                            recovery,
                        } => {
                            deliver(
                                &worker,
                                id,
                                WorkerEvent::CheckpointMeasurement { pressure, recovery },
                            )
                            .await;
                        }
                        Report::RequestWait { id, kind, active } => {
                            deliver(&worker, id, WorkerEvent::Wait { kind, active }).await;
                        }
                        Report::BenchmarkAvailable => {
                            worker.benchmark_available.store(true, Ordering::Release);
                        }
                        Report::Benchmark { id, event } => {
                            crate::benchmarks::report(&app, &worker, id, event).await;
                        }
                        Report::Resources { sample } => {
                            app.metrics.worker_sample(id, sample);
                            record_spot(app.store.record_worker_resources(
                                id,
                                crate::store::benchmarks::utc_ms(),
                                sample,
                            ));
                        }
                        Report::Ready { context } => {
                            if context == app.inference_limits().context_window {
                                worker.online(true);
                                worker.announce(|| WorkerEvent::Wait {
                                    kind: WaitKind::WorkerReconnect,
                                    active: false,
                                });
                                let _ = events.0.send(SlotEvent::Connected(worker.clone()));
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
                            let mut label = phase.replace('_', " ");
                            if let Some(detail) = detail.as_deref().filter(|text| !text.is_empty())
                            {
                                label.push_str(" · ");
                                label.extend(detail.chars().filter(|c| !c.is_control()).take(512));
                            }
                            record_spot(app.store.worker_log(
                                id,
                                "phase",
                                &label,
                                Some(elapsed_ms),
                                bytes,
                            ));
                        }
                        Report::WorkerPhase { update } => {
                            record_spot(app.store.worker_phase(id, update));
                        }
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
                            checkpoint,
                            engine_error,
                        } => {
                            if checkpoint {
                                app.metrics.checkpoint_failed();
                            }
                            deliver(
                                &worker,
                                id,
                                WorkerEvent::Failed {
                                    message,
                                    retryable,
                                    engine_error,
                                },
                            )
                            .await;
                        }
                        Report::Draining { id } => {
                            deliver(&worker, id, WorkerEvent::Draining).await;
                        }
                        Report::Frame {
                            id,
                            ordinal,
                            pending,
                        } => {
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
                        Report::InputSaved { id, object } => {
                            deliver(&worker, id, WorkerEvent::InputSaved(object)).await
                        }
                        Report::CheckpointUsage {
                            event,
                            id: turn,
                            key,
                            write,
                            bytes,
                            stored,
                        } => {
                            let allowed = {
                                let registry = app.checkpoint_keys.lock().unwrap();
                                registry
                                    .get(&turn)
                                    .filter(|request| request.worker == Some(id))
                                    .is_some_and(|request| {
                                        let snapshot = !write
                                            && request.snapshots.iter().any(|snapshot| {
                                                registry
                                                    .get(snapshot)
                                                    .is_some_and(|cache| cache.keys.contains(&key))
                                            });
                                        let limit = if turn == id || snapshot {
                                            GPU_CACHE_BLOCK_LIMIT
                                        } else {
                                            WORKER_MESSAGE_LIMIT + 256 * 1024
                                        };
                                        bytes <= limit && (request.keys.contains(&key) || snapshot)
                                    })
                            };
                            if allowed {
                                record_spot(app.store.cost_checkpoint(
                                    event,
                                    turn,
                                    &key,
                                    if write { "put" } else { "get" },
                                    bytes,
                                    write && stored,
                                ));
                            }
                        }
                        Report::BatchSaved { id, batch } => {
                            deliver(&worker, id, WorkerEvent::BatchSaved(batch)).await
                        }
                        Report::SessionSnapshots { snapshots } => {
                            if let Err(error) = crate::session_cache::publish(&app, id, snapshots) {
                                tracing::warn!(worker = %id, %error, "could not publish session checkpoints");
                            }
                        }
                        Report::Preempting => {
                            preempting = true;
                            worker.stop_accepting();
                            prepare_handoff(&app, id);
                            record_spot(app.store.worker_shutdown_notice(id));
                            let _ = events.0.send(SlotEvent::Preempting);
                        }
                        Report::Handoff { gpu } => {
                            let handoff = gpu.map_or(Handoff::NoUsableCheckpoint, |gpu| {
                                Handoff::Checkpoint { gpu }
                            });
                            match register_handoff(&app, &worker, handoff) {
                                Ok(outcome) => {
                                    let _ = events.0.send(SlotEvent::Handoff(outcome));
                                }
                                Err(_) => events.failed("Invalid GPU checkpoint manifest".into()),
                            }
                            return None;
                        }
                        _ => return Some("Worker sent a report unexpected for its mode".into()),
                    }
                    if let Some(sequence) = applied {
                        control.reports_applied.send_replace(sequence);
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
        _ = events.0.closed() => None,
    };
    app.metrics.clear_worker_sample(id);
    worker.online(false);
    let benchmarking = app
        .benchmark
        .lock()
        .unwrap()
        .current
        .as_ref()
        .is_some_and(|(_, reserved)| reserved.id == id);
    if let Some(reason) = disconnect.as_ref()
        && !benchmarking
        && !preempting
        && runner.is_some()
    {
        let detached = app.with_connectable_slot(id, |slot| {
            let Some(slot) = slot.filter(|slot| slot.generation == generation) else {
                return false;
            };
            slot.connected = false;
            let assigned = worker.requests.lock().unwrap().assigned;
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
            if assigned {
                worker.announce(|| WorkerEvent::Wait {
                    kind: WaitKind::WorkerReconnect,
                    active: true,
                });
            }
            let event = if assigned {
                SlotEvent::ControlDetached(reason.clone())
            } else {
                SlotEvent::StartupDetached(reason.clone())
            };
            let _ = events.0.send(event);
            true
        });
        if detached {
            return;
        }
    }
    let (pending, assigned) = worker.disconnect();
    crate::benchmarks::worker_lost(
        &app,
        id,
        if preempting {
            "Worker received SIGTERM"
        } else {
            "Worker control connection lost"
        },
    );

    if !preempting && !app.draining.lock().unwrap().contains_key(&id) {
        release_handoff_checkpoint(&app, id);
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
        {
            record_spot(app.store.worker_log(
                id,
                "connection",
                &format!("{reason} · {pending} requests assigned at disconnect"),
                None,
                None,
            ));
        }
        let startup_detached = app.with_connectable_slot(id, |slot| {
            if let Some(slot) = slot.filter(|slot| slot.generation == generation)
                && !assigned
                && !benchmarking
                && !preempting
            {
                slot.connected = false;
                let _ = slot
                    .reports
                    .0
                    .send(SlotEvent::StartupDetached(reason.clone()));
                return true;
            }
            false
        });
        if !startup_detached {
            let _ = events.0.send(SlotEvent::Disconnected(reason));
        }
    }
}

pub(crate) async fn deliver(worker: &Worker, id: Uuid, event: WorkerEvent) {
    let sender = worker
        .requests
        .lock()
        .unwrap()
        .pending
        .get(&id)
        .map(|(_, sender)| sender.clone());
    if let Some(sender) = sender {
        let _ = sender.send(event);
    }
}
