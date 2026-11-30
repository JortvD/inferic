mod gateway;
mod journal;
mod metrics;
mod runtime;
mod store;

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{SinkExt, StreamExt};
use inferic_artifacts as artifacts;
use inferic_installer as cloud;
use inferic_protocol as protocol;
use protocol::{Command, Report, StageStep, Transfer};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::{Notify, Semaphore, mpsc, watch};
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

type Shared = Arc<App>;
type ApiError = (StatusCode, Json<Value>);

struct App {
    store: store::Store,
    metrics: metrics::LiveMetrics,
    gateway_key: String,
    encryption_key: [u8; 32],
    origin: String,
    owner: Uuid,
    installed: tokio::sync::Mutex<Option<Arc<cloud::Cloud>>>,
    slot: Mutex<Option<Slot>>,
    ready: watch::Sender<Option<Arc<Worker>>>,
    manifest: Mutex<Option<Value>>,
    demand: AtomicUsize,
    wake: Notify,
    admission: Arc<Semaphore>,
    active: Arc<Semaphore>,
    paused: AtomicBool,
    installing: AtomicBool,
    staging_requested: AtomicBool,
    idle_secs: Mutex<u64>,
    status: Mutex<Dashboard>,
}

struct Slot {
    record: SlotRecord,
    token: String,
    reports: SlotReports,
    connected: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct SlotRecord {
    id: Uuid,
    project: String,
    staging: bool,
}

#[derive(Clone)]
enum SlotReports {
    Staging(cloud::StagingReporter),
    Inference(mpsc::UnboundedSender<SlotEvent>),
}

impl SlotReports {
    async fn closed(&self) {
        match self {
            Self::Staging(reports) => reports.closed().await,
            Self::Inference(reports) => reports.closed().await,
        }
    }

    fn failed(&self, message: String) {
        match self {
            Self::Staging(reports) => reports.send(cloud::StagingEvent::Failed(message)),
            Self::Inference(reports) => {
                let _ = reports.send(SlotEvent::Failed(message));
            }
        }
    }

    fn disconnected(&self) {
        match self {
            Self::Staging(reports) => reports.send(cloud::StagingEvent::Disconnected),
            Self::Inference(reports) => {
                let _ = reports.send(SlotEvent::Disconnected);
            }
        }
    }
}

enum SlotEvent {
    Connected(Arc<Worker>),
    Disconnected,
    Failed(String),
}

struct Worker {
    id: Uuid,
    send: mpsc::UnboundedSender<Command>,
    pending: Mutex<HashMap<Uuid, mpsc::Sender<WorkerEvent>>>,
}

enum WorkerEvent {
    Frame(protocol::Frame),
    Failed { message: String, retryable: bool },
}

#[derive(Default, Clone, Serialize)]
struct Dashboard {
    state: String,
    detail: Option<String>,
    projects: Vec<inferic_provider::ProjectStatus>,
    placement: Option<Value>,
    attempts: Vec<String>,
    phases: Vec<Value>,
    staging: Option<StagingStatus>,
}

#[derive(Clone, Serialize)]
struct StagingStatus {
    step: StageStep,
    transfer: Option<Transfer>,
    started_at: u64,
    updated_at: u64,
    failure: Option<String>,
}

impl Dashboard {
    fn staging_step(&mut self, step: StageStep, transfer: Option<Transfer>) {
        let now = store::now();
        let previous = self.staging.as_ref();
        self.staging = Some(StagingStatus {
            step,
            transfer,
            started_at: previous.map_or(now, |status| status.started_at),
            updated_at: now,
            failure: previous.and_then(|status| status.failure.clone()),
        });
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().init();
    let origin = env("INFERIC_ORIGIN", "https://inferic.jortvd.com");
    let origin = origin.trim_end_matches('/').to_owned();
    let authority = origin
        .strip_prefix("https://")
        .context("INFERIC_ORIGIN must use HTTPS")?;
    ensure!(
        !authority.is_empty()
            && authority
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b)),
        "INFERIC_ORIGIN must be an HTTPS origin"
    );
    let key = std::env::var("INFERIC_API_KEY").context("set INFERIC_API_KEY")?;
    ensure!(
        key.len() >= 24 && key.bytes().all(|b| b.is_ascii_graphic()),
        "INFERIC_API_KEY must contain at least 24 visible characters"
    );
    let encryption_key: [u8; 32] = STANDARD
        .decode(std::env::var("INFERIC_CONFIG_KEY").context("set INFERIC_CONFIG_KEY")?)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("INFERIC_CONFIG_KEY must encode 32 bytes"))?;
    let store = store::Store::open(std::path::Path::new(&env("INFERIC_DB", "inferic.sqlite3")))?;
    let owner = store.get("owner")?.unwrap_or_else(Uuid::new_v4);
    store.put("owner", &owner)?;
    let idle_secs = store.get("idle_secs")?.unwrap_or(300);
    let paused = store.get("paused")?.unwrap_or(false);
    let manifest = store::cached_manifest(&store)?;
    let install = store.unseal::<cloud::Install>(&encryption_key, "provider")?;
    let app = Arc::new(App {
        store,
        metrics: metrics::LiveMetrics::default(),
        gateway_key: key,
        encryption_key,
        origin,
        owner,
        installed: tokio::sync::Mutex::new(None),
        slot: Mutex::new(None),
        ready: watch::channel(None).0,
        manifest: Mutex::new(manifest),
        demand: AtomicUsize::new(0),
        wake: Notify::new(),
        admission: Arc::new(Semaphore::new(20)),
        active: Arc::new(Semaphore::new(4)),
        paused: AtomicBool::new(paused),
        installing: AtomicBool::new(false),
        staging_requested: AtomicBool::new(false),
        idle_secs: Mutex::new(idle_secs),
        status: Mutex::new(Dashboard::default()),
    });
    tokio::spawn(runtime::supervise(app.clone(), install));
    tokio::spawn(metrics::sample(app.clone()));
    let expiration = app.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Err(error) = expiration.store.expire() {
                tracing::error!(%error, "transcript expiry failed");
            }
        }
    });
    let mut public = public_router(app.clone());
    if let Ok(password) = std::env::var("INFERIC_DASHBOARD_KEY")
        && !password.is_empty()
    {
        ensure!(
            password.len() >= 24
                && password.bytes().all(|byte| byte.is_ascii_graphic())
                && !bool::from(password.as_bytes().ct_eq(app.gateway_key.as_bytes())),
            "INFERIC_DASHBOARD_KEY must be a separate password of at least 24 visible characters"
        );
        public = public.merge(remote_dashboard_router(app.clone(), &password));
    }
    let admin = admin_router(app);
    let public_addr: SocketAddr = env("INFERIC_PUBLIC_BIND", "127.0.0.1:8780").parse()?;
    let admin_addr: SocketAddr = env("INFERIC_ADMIN_BIND", "127.0.0.1:8781").parse()?;
    let public_listener = tokio::net::TcpListener::bind(public_addr).await?;
    let admin_listener = tokio::net::TcpListener::bind(admin_addr).await?;
    tracing::info!(%public_addr, %admin_addr, "Inferic listening");
    tokio::try_join!(
        axum::serve(public_listener, public),
        axum::serve(admin_listener, admin)
    )?;
    Ok(())
}

fn public_router(app: Shared) -> Router {
    Router::new()
        .route("/v1/models", get(gateway::models))
        .route("/v1/responses", post(gateway::responses))
        .route("/worker/{id}/connect", get(connect))
        .route("/worker/{id}/files/{name}", get(worker_file))
        .route("/worker/{id}/sign", post(sign_artifact))
        .layer(DefaultBodyLimit::max(24 * 1024 * 1024))
        .with_state(app)
}

fn admin_router(app: Shared) -> Router {
    let web = env("INFERIC_WEB", "web/dist");
    dashboard_routes(app)
        .fallback_service(
            ServeDir::new(&web).not_found_service(ServeFile::new(format!("{web}/index.html"))),
        )
        .layer(axum::middleware::from_fn(admin_loopback))
}

fn dashboard_routes(app: Shared) -> Router {
    let web = env("INFERIC_WEB", "web/dist");
    Router::new()
        .route("/api/status", get(dashboard))
        .route("/api/metrics", get(metrics::history))
        .route("/api/install", post(install))
        .route("/api/install/projects", post(discover_projects))
        .route("/api/install/check-gateway", post(check_gateway))
        .route("/api/install/retry", post(retry_staging))
        .route("/api/worker/pause", post(pause))
        .route("/api/worker/settings", post(settings))
        .route("/api/workers", get(workers))
        .route("/api/workers/{id}", get(worker_history))
        .route_service("/", ServeFile::new(format!("{web}/index.html")))
        .route_service("/workers", ServeFile::new(format!("{web}/index.html")))
        .route_service("/workers/{id}", ServeFile::new(format!("{web}/index.html")))
        .nest_service("/assets", ServeDir::new(format!("{web}/assets")))
        .with_state(app)
}

#[derive(Clone)]
struct DashboardAccess {
    origin: String,
    credentials: Arc<zeroize::Zeroizing<String>>,
}

fn remote_dashboard_router(app: Shared, password: &str) -> Router {
    let policy = DashboardAccess {
        origin: app.origin.clone(),
        credentials: Arc::new(zeroize::Zeroizing::new(format!("inferic:{password}"))),
    };
    dashboard_routes(app).layer(axum::middleware::from_fn_with_state(
        policy,
        remote_dashboard_access,
    ))
}

async fn remote_dashboard_access(
    State(policy): State<DashboardAccess>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::http::{Method, header};
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    if host.is_none() || host != policy.origin.strip_prefix("https://") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let authorized = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Basic"))
        .and_then(|(_, value)| STANDARD.decode(value).ok())
        .map(zeroize::Zeroizing::new)
        .is_some_and(|decoded| bool::from(decoded.as_slice().ct_eq(policy.credentials.as_bytes())));
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            [
                (
                    header::WWW_AUTHENTICATE,
                    r#"Basic realm="Inferic dashboard""#,
                ),
                (header::CACHE_CONTROL, "no-store"),
            ],
            "Sign in to Inferic",
        )
            .into_response();
    }
    let safe = matches!(*request.method(), Method::GET | Method::HEAD);
    if !safe
        && headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            != Some(policy.origin.as_str())
    {
        return api_error(StatusCode::FORBIDDEN, "dashboard origin mismatch").into_response();
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(
        header::X_FRAME_OPTIONS,
        header::HeaderValue::from_static("DENY"),
    );
    response
}

fn env(key: &str, fallback: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| fallback.into())
}

fn api_error(status: StatusCode, message: impl std::fmt::Display) -> ApiError {
    (
        status,
        Json(json!({"error": {"message": message.to_string(), "type": "inferic_error"}})),
    )
}

fn auth(headers: &HeaderMap, token: &str) -> bool {
    headers
        .get("authorization")
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.strip_prefix("Bearer "))
        .is_some_and(|value| bool::from(value.as_bytes().ct_eq(token.as_bytes())))
}

#[derive(Deserialize)]
struct WorkerHistoryQuery {
    before: Option<i64>,
}

async fn workers(
    State(app): State<Shared>,
    Query(query): Query<WorkerHistoryQuery>,
) -> Result<Json<store::WorkerPage>, ApiError> {
    app.store.workers(query.before).map(Json).map_err(internal)
}

async fn worker_history(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
) -> Result<Json<store::WorkerDetail>, ApiError> {
    app.store
        .worker(id)
        .map_err(internal)?
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "spot worker not found"))
}

fn record_spot(result: Result<()>) {
    if let Err(error) = result {
        tracing::warn!(%error, "could not record spot worker history");
    }
}

async fn dashboard(State(app): State<Shared>) -> Result<Json<Value>, ApiError> {
    let bucket_project = app
        .installed
        .lock()
        .await
        .as_ref()
        .map(|cloud| cloud.bucket_project.clone());
    let recent_requests = app.store.timings().map_err(internal)?;
    Ok(Json(json!({
        "gateway": format!("{}/v1", app.origin),
        "worker": app.status.lock().unwrap().clone(),
        "artifact_ready": app.manifest.lock().unwrap().is_some(),
        "configured": bucket_project.is_some(),
        "bucket_project": bucket_project,
        "installing": app.installing.load(Ordering::Relaxed),
        "paused": app.paused.load(Ordering::Relaxed),
        "requests": app.demand.load(Ordering::Relaxed),
        "idle_seconds": *app.idle_secs.lock().unwrap(),
        "recent_requests": recent_requests,
    })))
}

async fn admin_loopback(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    use axum::http::uri::Authority;
    let host = request
        .headers()
        .get("host")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Authority>().ok());
    if !host.is_some_and(|host| matches!(host.host(), "localhost" | "127.0.0.1" | "[::1]")) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

fn same_origin(headers: &HeaderMap) -> Result<(), ApiError> {
    if let Some(origin) = headers.get("origin").and_then(|value| value.to_str().ok()) {
        let host = headers.get("host").and_then(|value| value.to_str().ok());
        if origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            != host
            || host.is_none()
        {
            return Err(api_error(
                StatusCode::FORBIDDEN,
                "dashboard origin mismatch",
            ));
        }
    }
    Ok(())
}

async fn discover_projects(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(input): Json<cloud::ProjectDiscovery>,
) -> Result<Json<cloud::DiscoveredProjects>, ApiError> {
    same_origin(&headers)?;
    cloud::discover(app.owner, input)
        .await
        .map(Json)
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, format!("{error:#}")))
}

async fn check_gateway(
    State(app): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    same_origin(&headers)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|error| internal(error.into()))?;
    let origin = &app.origin;
    let (codex, worker) = tokio::join!(
        check_gateway_route(
            &client,
            format!("{origin}/v1/models"),
            "invalid Inferic API key"
        ),
        check_gateway_route(
            &client,
            format!("{origin}/worker/{}/files/inferic", Uuid::nil()),
            "invalid worker credentials",
        ),
    );
    Ok(Json(json!({"codex": codex, "worker": worker})))
}

async fn check_gateway_route(
    client: &reqwest::Client,
    url: String,
    expected_error: &str,
) -> Option<String> {
    let Ok(response) = client.get(url).send().await else {
        return Some("Could not connect over HTTPS.".into());
    };
    let status = response.status();
    if status != StatusCode::UNAUTHORIZED {
        return Some(format!("Received HTTP {status} from the public URL."));
    }
    match response.json::<Value>().await {
        Ok(body) if body["error"]["message"].as_str() == Some(expected_error) => None,
        _ => Some("The public URL returned an unexpected authentication response.".into()),
    }
}

async fn retry_staging(
    State(app): State<Shared>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    if app.manifest.lock().unwrap().is_some() {
        return Err(api_error(
            StatusCode::CONFLICT,
            "artifacts are already ready",
        ));
    }
    if app.installed.lock().await.is_none() {
        return Err(api_error(
            StatusCode::CONFLICT,
            "connect the Nebius service account first",
        ));
    }
    if app.installing.swap(true, Ordering::AcqRel) {
        return Err(api_error(
            StatusCode::CONFLICT,
            "installation is already running",
        ));
    }
    app.staging_requested.store(true, Ordering::Release);
    app.wake.notify_one();
    Ok(StatusCode::ACCEPTED)
}

async fn install(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(input): Json<cloud::Install>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    if app.installing.swap(true, Ordering::AcqRel) {
        return Err(api_error(
            StatusCode::CONFLICT,
            "installation is already running",
        ));
    }
    let result = runtime::install(app.clone(), input).await;
    if result.is_err() {
        app.installing.store(false, Ordering::Release);
    }
    result
        .map(|_| StatusCode::ACCEPTED)
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, format!("{error:#}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pause {
    paused: bool,
}

async fn pause(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(value): Json<Pause>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    app.store.put("paused", &value.paused).map_err(internal)?;
    app.paused.store(value.paused, Ordering::Release);
    app.wake.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    idle_seconds: u64,
}

async fn settings(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(value): Json<Settings>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    if !(30..=3600).contains(&value.idle_seconds) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "idle timeout must be 30 to 3600 seconds",
        ));
    }
    app.store
        .put("idle_secs", &value.idle_seconds)
        .map_err(internal)?;
    *app.idle_secs.lock().unwrap() = value.idle_seconds;
    app.wake.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

fn internal(error: anyhow::Error) -> ApiError {
    tracing::error!(%error, "local Inferic operation failed");
    api_error(StatusCode::INTERNAL_SERVER_ERROR, "gateway storage error")
}

fn authorize_worker(app: &App, id: Uuid, headers: &HeaderMap) -> Result<bool, ApiError> {
    app.slot
        .lock()
        .unwrap()
        .as_ref()
        .filter(|slot| slot.record.id == id && auth(headers, &slot.token))
        .map(|slot| slot.record.staging)
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "invalid worker credentials"))
}

fn worker_binary_path() -> String {
    env("INFERIC_WORKER_BINARY", "/opt/inferic/inferic-linux-amd64")
}

async fn require_worker_binary() -> Result<()> {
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

async fn worker_file(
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
    }
    Ok((response_headers, bytes).into_response())
}

async fn sign_artifact(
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

async fn connect(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    authorize_worker(&app, id, &headers)?;
    Ok(ws
        .max_message_size(48 * 1024 * 1024)
        .max_frame_size(48 * 1024 * 1024)
        .on_upgrade(move |socket| worker_socket(app, id, socket)))
}

async fn worker_socket(app: Shared, id: Uuid, socket: WebSocket) {
    let (events, staging) = {
        let mut slot = app.slot.lock().unwrap();
        let Some(slot) = slot
            .as_mut()
            .filter(|slot| slot.record.id == id && !slot.connected)
        else {
            return;
        };
        slot.connected = true;
        (slot.reports.clone(), slot.record.staging)
    };
    let (send, mut commands) = mpsc::unbounded_channel();
    let worker = Arc::new(Worker {
        id,
        send,
        pending: Mutex::new(HashMap::new()),
    });
    if let SlotReports::Staging(reports) = &events {
        reports.send(cloud::StagingEvent::Connected);
    } else {
        record_spot(app.store.worker_log(
            id,
            "info",
            "Worker connected to the gateway",
            None,
            None,
        ));
        let manifest = app.manifest.lock().unwrap().clone().unwrap_or_default();
        let cloud = app.installed.lock().await.clone();
        let urls = match cloud {
            Some(cloud) => serde_json::from_value(manifest.clone())
                .map_err(anyhow::Error::from)
                .and_then(|parsed| cloud.artifacts.download_urls(&parsed))
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "worker will request artifact URLs individually");
                    Default::default()
                }),
            None => Default::default(),
        };
        let _ = worker.send.send(Command::Artifacts { manifest, urls });
    }
    let (mut sink, mut source) = socket.split();
    let writer = async {
        let mut ping = tokio::time::interval(Duration::from_secs(15));
        loop {
            let message = tokio::select! {
                _ = ping.tick() => Message::Ping(Default::default()),
                command = commands.recv() => {
                    let Some(command) = command else { break; };
                    let Ok(encoded) = serde_json::to_string(&command) else { break; };
                    Message::Text(encoded.into())
                }
            };
            if sink.send(message).await.is_err() {
                break;
            }
        }
    };
    let reader = async {
        while let Ok(Some(Ok(message))) =
            tokio::time::timeout(Duration::from_secs(35), source.next()).await
        {
            match message {
                Message::Text(message) => {
                    let Ok(report) = serde_json::from_str::<Report>(&message) else {
                        break;
                    };
                    match report {
                        Report::Ready { context } => {
                            if let SlotReports::Inference(reports) = &events
                                && context == cloud::CONTEXT_LIMIT
                            {
                                let _ = reports.send(SlotEvent::Connected(worker.clone()));
                            } else {
                                events.failed(
                                    "worker context window differs from the configured profile"
                                        .into(),
                                );
                                break;
                            }
                        }
                        Report::Phase {
                            phase,
                            elapsed_ms,
                            bytes,
                        } => {
                            if !staging {
                                record_spot(app.store.worker_log(
                                    id,
                                    "phase",
                                    &phase.replace('_', " "),
                                    Some(elapsed_ms),
                                    bytes,
                                ));
                            }
                            let mut status = app.status.lock().unwrap();
                            if status.phases.len() == 64 {
                                status.phases.remove(0);
                            }
                            status
                                .phases
                                .push(json!({"phase":phase,"elapsed_ms":elapsed_ms,"bytes":bytes}));
                        }
                        Report::StageProgress { step, transfer } if staging => {
                            app.status.lock().unwrap().staging_step(step, transfer);
                        }
                        Report::StageProgress { .. } => {}
                        Report::Staged { .. } => match &events {
                            SlotReports::Staging(reports) => {
                                reports.send(cloud::StagingEvent::Published)
                            }
                            SlotReports::Inference(_) => break,
                        },
                        Report::Failed {
                            id: None, message, ..
                        } => {
                            events.failed(message);
                            break;
                        }
                        Report::Failed {
                            id: Some(id),
                            message,
                            retryable,
                        } => {
                            deliver(&worker, id, WorkerEvent::Failed { message, retryable }).await;
                        }
                        Report::Frame { id, frame } => {
                            deliver(&worker, id, WorkerEvent::Frame(frame)).await
                        }
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! { _ = writer => {}, _ = reader => {}, _ = events.closed() => {} }
    worker.pending.lock().unwrap().clear();
    app.ready.send_if_modified(|ready| {
        if ready.as_ref().is_some_and(|ready| ready.id == id) {
            ready.take();
            true
        } else {
            false
        }
    });
    events.disconnected();
}

async fn deliver(worker: &Worker, id: Uuid, event: WorkerEvent) {
    let sender = worker.pending.lock().unwrap().get(&id).cloned();
    if let Some(sender) = sender {
        let _ = sender.send(event).await;
    }
}

#[cfg(test)]
mod tests;
