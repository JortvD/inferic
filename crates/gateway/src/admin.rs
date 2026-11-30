use crate::{
    app::Shared,
    env,
    http::{ApiError, api_error, internal},
    metrics, runtime, store,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use inferic_installer as installer;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

pub(crate) fn admin_router(app: Shared) -> Router {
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

pub(crate) fn remote_dashboard_router(app: Shared, password: &str) -> Router {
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
    Json(input): Json<installer::ProjectDiscovery>,
) -> Result<Json<installer::DiscoveredProjects>, ApiError> {
    same_origin(&headers)?;
    installer::discover(app.owner, input)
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
    Json(input): Json<installer::NebiusSetup>,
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
