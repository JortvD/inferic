use crate::{
    app::Shared,
    capacity::{self, CapacitySettings},
    dashboard_auth::{self, Auth, Listener, Principal},
    env,
    http::{ApiError, api_error, internal},
    inference, metrics, runtime, store,
    store::{
        request_history::{
            DEFAULT_PAGE_SIZE, Filters, MAX_PAGE_SIZE, Status as RequestStatus, Trigger,
        },
        spot_penalties,
    },
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use inferic_installer as installer;
use inferic_protocol::HandoffSettings;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

pub(crate) fn dashboard_router(app: Shared, auth: Auth, secure: bool) -> Router {
    dashboard_routes(app.clone()).layer(axum::middleware::from_fn_with_state(
        Listener { auth, app, secure },
        dashboard_auth::guard,
    ))
}

#[cfg(test)]
pub(crate) fn admin_router(app: Shared) -> Router {
    dashboard_routes(app).layer(Extension(Principal::Admin))
}

#[cfg(test)]
pub(crate) fn remote_dashboard_router(app: Shared, password: &str) -> Router {
    dashboard_router(
        app.clone(),
        Auth::new(password.to_owned(), Some(app.origin.clone())),
        true,
    )
}

fn dashboard_routes(app: Shared) -> Router {
    let web = env("INFERIC_WEB", "web/dist");
    Router::new()
        .route("/api/status", get(dashboard))
        .route("/api/inference/settings", post(save_inference))
        .route(
            "/api/auth/login",
            post(dashboard_auth::login).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/auth/signup",
            post(dashboard_auth::signup).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route("/api/auth/session", get(dashboard_auth::current))
        .route("/api/auth/logout", post(dashboard_auth::logout))
        .route("/api/users", get(dashboard_auth::list_users))
        .route(
            "/api/users/{username}/disable",
            post(dashboard_auth::disable_user),
        )
        .route("/api/invites", post(dashboard_auth::create_invite))
        .route(
            "/api/invites/{id}/revoke",
            post(dashboard_auth::revoke_invite),
        )
        .route(
            "/api/benchmarks",
            get(crate::benchmarks::list).post(crate::benchmarks::start),
        )
        .route(
            "/api/benchmarks/{id}/cancel",
            post(crate::benchmarks::cancel),
        )
        .route(
            "/api/benchmarks/{id}/events",
            get(crate::benchmarks::events),
        )
        .route(
            "/api/benchmarks/{id}",
            get(crate::benchmarks::export::detail),
        )
        .route(
            "/api/benchmarks/{id}/export",
            get(crate::benchmarks::export::export),
        )
        .route("/api/keys", get(api_keys).post(create_api_key))
        .route("/api/keys/{id}", post(edit_api_key))
        .route("/api/keys/codex", post(create_codex_api_key))
        .route("/api/keys/revoke-batch", post(revoke_api_keys))
        .route("/api/keys/{id}/revoke", post(revoke_api_key))
        .route("/api/requests", get(request_history))
        .route("/api/costs", get(costs))
        .route("/api/costs/rates", post(save_cost_rates))
        .route(
            "/api/budget",
            get(crate::budget::status).post(crate::budget::save),
        )
        .route(
            "/api/webhooks",
            get(crate::webhooks::list).post(crate::webhooks::create),
        )
        .route(
            "/api/webhooks/{id}",
            post(crate::webhooks::edit).delete(crate::webhooks::remove),
        )
        .route("/api/webhooks/{id}/rotate", post(crate::webhooks::rotate))
        .route("/api/requests/{id}/timeline", get(request_timeline))
        .route("/api/metrics", get(metrics::history))
        .route("/api/install", post(install))
        .route("/api/install/projects", post(discover_projects))
        .route("/api/install/check-gateway", post(check_gateway))
        .route("/api/install/retry", post(retry_staging))
        .route("/api/worker/pause", post(pause))
        .route("/api/worker/placement", get(placement).post(save_placement))
        .route("/api/worker/settings", post(settings))
        .route(
            "/api/worker/allocation-timeout",
            post(save_allocation_timeout),
        )
        .route("/api/worker/schedule", post(save_warm_schedule))
        .route("/api/worker/capacity", post(save_capacity))
        .route("/api/worker/handoff", post(save_handoff))
        .route("/api/worker/startup-warm", post(save_startup_warm))
        .route("/api/worker/migration", post(save_migration))
        .route("/api/worker/gpu-scores", post(gpu_scores))
        .route("/api/worker/spot-penalty", post(save_spot_penalty))
        .route("/api/workers", get(workers))
        .route("/api/workers/history", get(filtered_workers))
        .route("/api/workers/{id}", get(worker_history))
        .route("/api/workers/{id}/stop", post(stop_worker))
        .route("/api/workers/{id}/resources", get(worker_resources))
        .route_service("/", ServeFile::new(format!("{web}/index.html")))
        .route_service("/benchmarks", ServeFile::new(format!("{web}/index.html")))
        .route_service(
            "/benchmarks/{id}",
            ServeFile::new(format!("{web}/index.html")),
        )
        .route_service("/login", ServeFile::new(format!("{web}/index.html")))
        .route_service("/signup", ServeFile::new(format!("{web}/index.html")))
        .route_service("/settings", ServeFile::new(format!("{web}/index.html")))
        .route_service(
            "/settings/benchmarks/{id}",
            ServeFile::new(format!("{web}/index.html")),
        )
        .route_service("/requests", ServeFile::new(format!("{web}/index.html")))
        .route_service("/keys", ServeFile::new(format!("{web}/index.html")))
        .route_service("/workers", ServeFile::new(format!("{web}/index.html")))
        .route_service("/workers/{id}", ServeFile::new(format!("{web}/index.html")))
        .nest_service("/assets", ServeDir::new(format!("{web}/assets")))
        .with_state(app)
}

fn current_worker(app: &Shared) -> Result<Option<store::WorkerRecord>, ApiError> {
    match app.current_worker_id() {
        Some(id) => app.store.worker_summary(id).map_err(internal),
        None => Ok(None),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PlacementSettings {
    max_gpu_hour_cents: u32,
    allowed_regions: Vec<String>,
}

async fn placement(State(app): State<Shared>) -> Result<Json<Option<PlacementSettings>>, ApiError> {
    let config = app
        .store
        .unseal::<installer::NebiusSetup>(&app.encryption_key, "provider")
        .map_err(internal)?;
    Ok(Json(config.map(|config| PlacementSettings {
        max_gpu_hour_cents: config.max_gpu_hour_cents,
        allowed_regions: config.allowed_regions,
    })))
}

async fn save_placement(
    State(app): State<Shared>,
    Json(mut input): Json<PlacementSettings>,
) -> Result<StatusCode, ApiError> {
    if input.max_gpu_hour_cents == 0
        || input.allowed_regions.len() > 100
        || input.allowed_regions.iter().any(|region| {
            region != "eu-*"
                && (region.is_empty()
                    || region.len() > 64
                    || !region.as_bytes()[0].is_ascii_alphanumeric()
                    || !region.as_bytes()[region.len() - 1].is_ascii_alphanumeric()
                    || !region.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    }))
        })
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Use a positive hourly limit and valid region codes (or eu-*).",
        ));
    }
    input.allowed_regions.sort();
    input.allowed_regions.dedup();
    let mut installed = app.installed.lock().await;
    if app.installing.load(Ordering::Acquire) {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Wait for Nebius setup to finish.",
        ));
    }
    let previous = installed.as_ref().ok_or_else(|| {
        api_error(
            StatusCode::CONFLICT,
            "Connect Nebius before changing placement settings.",
        )
    })?;
    let mut config = app
        .store
        .unseal::<installer::NebiusSetup>(&app.encryption_key, "provider")
        .map_err(internal)?
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "Nebius setup is required."))?;
    config.allowed_regions = input.allowed_regions;
    config.max_gpu_hour_cents = input.max_gpu_hour_cents;
    let provider = Arc::new(installer::placement_provider(app.owner, &config).map_err(internal)?);
    let next = Arc::new(installer::Installation {
        provider,
        artifacts: previous.artifacts.clone(),
        bucket_project: previous.bucket_project.clone(),
    });
    app.store
        .seal(&app.encryption_key, "provider", &config)
        .map_err(internal)?;
    *installed = Some(next.clone());
    {
        let mut status = app.status.lock().unwrap();
        status.offers.clear();
        status.offers_updated_at = None;
    }
    drop(installed);
    app.wake.notify_one();
    tokio::spawn(async move { runtime::refresh_cloud_offers(&app, &next).await });
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct WorkerHistoryQuery {
    before: Option<i64>,
}

#[derive(Serialize)]
struct WorkerListing<T> {
    #[serde(flatten)]
    page: T,
    placement_notes: Vec<String>,
    current_worker: Option<store::WorkerRecord>,
}

async fn workers(
    State(app): State<Shared>,
    Query(query): Query<WorkerHistoryQuery>,
) -> Result<Json<WorkerListing<store::WorkerPage>>, ApiError> {
    let page = app.store.workers(query.before).map_err(internal)?;
    let placement_notes = if query.before.is_none() {
        app.status.lock().unwrap().attempts.clone()
    } else {
        Vec::new()
    };
    Ok(Json(WorkerListing {
        page,
        placement_notes,
        current_worker: current_worker(&app)?,
    }))
}

#[derive(Deserialize)]
struct WorkerPageQuery {
    before: Option<i64>,
    snapshot: Option<i64>,
    page: Option<u32>,
    page_size: Option<u32>,
    status: Option<String>,
    gpu: Option<String>,
    region: Option<String>,
    preempted: Option<bool>,
    started_from: Option<String>,
    started_to: Option<String>,
}

async fn filtered_workers(
    State(app): State<Shared>,
    Query(query): Query<WorkerPageQuery>,
) -> Result<Json<WorkerListing<store::WorkerHistoryPage>>, ApiError> {
    let page_size = query.page_size.unwrap_or(25);
    if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Choose between 1 and 100 workers per page.",
        ));
    }
    if query.status.as_deref().is_some_and(|state| {
        !matches!(
            state,
            "allocating" | "booting" | "ready" | "draining" | "releasing" | "released" | "failed"
        )
    }) {
        return Err(api_error(StatusCode::BAD_REQUEST, "Invalid worker status."));
    }
    let (started_from, started_until) =
        date_range(query.started_from.as_deref(), query.started_to.as_deref())?;
    let filters = store::WorkerFilters {
        state: query.status,
        gpu: query.gpu,
        region: query.region,
        preempted: query.preempted,
        started_from,
        started_until,
    };
    let store_app = app.clone();
    let page = tokio::task::spawn_blocking(move || {
        store_app.store.find_workers(
            query.page.unwrap_or(1),
            page_size,
            query.snapshot,
            query.before,
            filters,
        )
    })
    .await
    .map_err(|error| internal(error.into()))?
    .map_err(internal)?;
    let placement_notes = app.status.lock().unwrap().attempts.clone();
    Ok(Json(WorkerListing {
        page,
        placement_notes,
        current_worker: current_worker(&app)?,
    }))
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

async fn stop_worker(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    let _admission = app.benchmark.lock().unwrap();
    let mut active = app.slot.lock().unwrap();
    let slot = active
        .as_mut()
        .filter(|slot| slot.record.id == id && !slot.record.staging)
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "That worker is no longer active."))?;
    slot.reports
        .0
        .send(crate::worker::SlotEvent::StopRequested)
        .map_err(|_| {
            api_error(
                StatusCode::CONFLICT,
                "That worker is already shutting down.",
            )
        })?;
    slot.stop_requested = true;
    if let Some(candidate) = app.candidate.lock().unwrap().as_mut() {
        candidate.stop_requested = true;
        let _ = candidate
            .reports
            .0
            .send(crate::worker::SlotEvent::StopRequested);
    }
    app.startup_warm.lock().unwrap().take();
    app.wake.notify_one();
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
struct WorkerResourcesQuery {
    minutes: Option<u16>,
    #[serde(default)]
    summary: bool,
}

async fn worker_resources(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    Query(query): Query<WorkerResourcesQuery>,
) -> Result<impl IntoResponse, ApiError> {
    if query
        .minutes
        .is_some_and(|minutes| !(1..=1440).contains(&minutes))
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Choose a range from 1 to 1440 minutes.",
        ));
    }
    let history = tokio::task::spawn_blocking(move || {
        app.store.worker_resources(id, query.minutes, query.summary)
    })
    .await
    .map_err(|error| internal(error.into()))?
    .map_err(internal)?
    .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "spot worker not found"))?;
    let headers = [(axum::http::header::CACHE_CONTROL, "no-store")];
    Ok(if query.summary {
        (headers, Json(history)).into_response()
    } else {
        (headers, Json(history.samples)).into_response()
    })
}

async fn dashboard(State(app): State<Shared>) -> Result<Json<Value>, ApiError> {
    let (bucket_project, provider) = app
        .installed
        .lock()
        .await
        .as_ref()
        .map_or((None, "Nebius"), |cloud| {
            (Some(cloud.bucket_project.clone()), cloud.provider.name())
        });
    let scores = crate::gpu_scores::Scores::load(&app.store).map_err(internal)?;
    let mut worker = app.status.lock().unwrap().clone();
    let spot_penalty = spot_penalties::Settings::load(&app.store).map_err(internal)?;
    let penalties = app
        .store
        .spot_penalties(provider, spot_penalty)
        .map_err(internal)?;
    worker.sort_offers(&scores, &penalties);
    let (paused, requests) = {
        let _admission = app.benchmark.lock().unwrap();
        (
            app.paused.load(Ordering::Relaxed),
            app.demand.load(Ordering::Relaxed),
        )
    };
    let (schedule, schedule_status) = {
        let schedule = app.warm_schedule.lock().unwrap();
        (
            schedule.settings.clone(),
            schedule.status(jiff::Timestamp::now()),
        )
    };
    let (capacity, effective_capacity, inference_settings, inference_limits) = {
        let capacity = *app.capacity.lock().unwrap();
        let settings = *app.inference.lock().unwrap();
        let effective = capacity.effective(
            app.ready
                .borrow()
                .as_ref()
                .and_then(|worker| worker.engine_capacity()),
        );
        (
            capacity,
            effective,
            settings,
            settings.limits(capacity.worker),
        )
    };
    let current = current_worker(&app)?;
    let planned_migration = app.migration.lock().unwrap().settings;
    let migration_candidate = app
        .candidate
        .lock()
        .unwrap()
        .as_ref()
        .map(|slot| slot.record.id);
    let offer_penalty = current
        .as_ref()
        .map(|worker| penalties.for_offer(&worker.offer));
    Ok(Json(json!({
        "schedule": schedule,
        "schedule_status": schedule_status,
        "gateway": format!("{}/v1", app.origin),
        "current_worker": current,
        "current_worker_penalty_percent": offer_penalty,
        "worker": worker,
        "gpu_scores": scores.values(),
        "spot_penalty": spot_penalty,
        "artifact_ready": app.manifest.lock().unwrap().is_some(),
        "configured": bucket_project.is_some(),
        "bucket_project": bucket_project,
        "installing": app.installing.load(Ordering::Relaxed),
        "paused": paused,
        "requests": requests,
        "idle_seconds": *app.idle_secs.lock().unwrap(),
        "startup_warm_timeout_seconds": *app.startup_warm_secs.lock().unwrap(),
        "allocation_timeout_seconds": *app.allocation_timeout_secs.lock().unwrap(),
        "handoff": *app.handoff.lock().unwrap(),
        "planned_migration": planned_migration,
        "migration_candidate": migration_candidate,
        "capacity": capacity,
        "effective_capacity": effective_capacity,
        "inference_settings": inference_settings,
        "inference_limits": inference_limits,
    })))
}

async fn api_keys(
    State(app): State<Shared>,
    Extension(principal): Extension<Principal>,
) -> Result<impl IntoResponse, ApiError> {
    Ok((
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(app.store.api_keys(principal.owner()).map_err(internal)?),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeySettings {
    name: String,
    expires_at: Option<i64>,
    replacement_for: Option<Uuid>,
    revoke_on_inactive: Option<bool>,
}

impl KeySettings {
    fn validate(&self) -> Result<(&str, Option<i64>), ApiError> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Use a name of 1–80 characters.",
            ));
        }
        let now = store::now() as i64;
        if self
            .expires_at
            .is_some_and(|expiry| expiry <= now || expiry > 253_402_300_799)
        {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Choose a future expiry date.",
            ));
        }
        Ok((name, self.expires_at))
    }
}

async fn create_api_key(
    State(app): State<Shared>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(settings): Json<KeySettings>,
) -> Result<impl IntoResponse, ApiError> {
    same_origin(&headers)?;
    let (name, expiry) = settings.validate()?;
    let replacement_owner = match settings.replacement_for {
        Some(id) => app
            .store
            .key_owner(id, principal.owner())
            .map_err(internal)?
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "API key not found."))?,
        None => principal.owner().map(str::to_owned),
    };
    Ok((
        StatusCode::CREATED,
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(
            app.store
                .create_api_key(
                    name,
                    expiry,
                    settings.revoke_on_inactive.unwrap_or(false),
                    replacement_owner.as_deref(),
                )
                .map_err(internal)?
                .ok_or_else(|| api_error(StatusCode::FORBIDDEN, "Account is disabled."))?,
        ),
    ))
}

async fn create_codex_api_key(
    State(app): State<Shared>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Query(options): Query<QuickStartOptions>,
) -> Result<impl IntoResponse, ApiError> {
    same_origin(&headers)?;
    let name = match options.client.as_deref() {
        None | Some("codex") => "Codex quick start",
        Some("claude-code") => "Claude Code quick start",
        Some("opencode") => "OpenCode quick start",
        Some(_) => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "unknown quick-start client",
            ));
        }
    };
    let created = app
        .store
        .create_quick_start_key(name, principal.owner())
        .map_err(internal)?
        .ok_or_else(|| api_error(StatusCode::FORBIDDEN, "Account is disabled."))?;
    Ok((
        StatusCode::CREATED,
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(json!({
            "id": created.id,
            "key": created.key,
            "inference": app.inference_limits()
        })),
    ))
}

#[derive(Deserialize)]
struct QuickStartOptions {
    client: Option<String>,
}

async fn edit_api_key(
    State(app): State<Shared>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(settings): Json<KeySettings>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    if settings.replacement_for.is_some() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Replacement applies only to new keys.",
        ));
    }
    if settings.revoke_on_inactive.is_some() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Set inactivity revocation when generating a key.",
        ));
    }
    let (name, expiry) = settings.validate()?;
    if !app
        .store
        .edit_api_key(id, name, expiry, principal.owner())
        .map_err(internal)?
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Only active standard keys can be edited.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeKey {}

async fn revoke_api_key(
    State(app): State<Shared>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(_): Json<RevokeKey>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    if !app
        .store
        .revoke_api_key(id, principal.owner())
        .map_err(internal)?
    {
        return Err(api_error(StatusCode::NOT_FOUND, "API key not found."));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeKeys {
    ids: Vec<Uuid>,
}

async fn revoke_api_keys(
    State(app): State<Shared>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(batch): Json<RevokeKeys>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    if batch.ids.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Select at least one API key.",
        ));
    }
    let revoked = tokio::task::spawn_blocking(move || {
        app.store.revoke_api_keys(&batch.ids, principal.owner())
    })
    .await
    .map_err(|error| internal(error.into()))?
    .map_err(internal)?;
    if !revoked {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "One or more API keys were not found.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct RequestQuery {
    response_id: Option<String>,
    page: Option<u32>,
    page_size: Option<u32>,
    snapshot: Option<i64>,
    started_from: Option<String>,
    started_to: Option<String>,
    status: Option<RequestStatus>,
    key: Option<Uuid>,
    recovered: Option<bool>,
    worker: Option<Uuid>,
    trigger: Option<Trigger>,
    waited_for_launch: Option<bool>,
    min_first_output_ms: Option<u32>,
    min_worker_wait_ms: Option<u32>,
    min_attempts: Option<u32>,
}

fn request_date(value: Option<&str>) -> Result<Option<i64>, ApiError> {
    value
        .map(|value| {
            if value.len() != 10 {
                return Err(api_error(StatusCode::BAD_REQUEST, "Use a YYYY-MM-DD date."));
            }
            value
                .parse::<jiff::civil::Date>()
                .and_then(|date| date.to_zoned(jiff::tz::TimeZone::UTC))
                .map(|date| date.timestamp().as_second())
                .map_err(|_| api_error(StatusCode::BAD_REQUEST, "Use a valid YYYY-MM-DD date."))
        })
        .transpose()
}

fn date_range(
    from: Option<&str>,
    to: Option<&str>,
) -> Result<(Option<i64>, Option<i64>), ApiError> {
    let from = request_date(from)?;
    let to = request_date(to)?;
    if from.zip(to).is_some_and(|(from, to)| from > to) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "The end date must be on or after the start date.",
        ));
    }
    Ok((from, to.map(|date| date + 86_400)))
}

async fn request_history(
    State(app): State<Shared>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<RequestQuery>,
) -> Result<impl IntoResponse, ApiError> {
    if principal.owner().is_some() && query.worker.is_some() {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "Worker filtering requires administrator access.",
        ));
    }
    let id = query
        .response_id
        .as_deref()
        .map(|id| {
            store::timelines::parse_response_id(id)
                .or_else(|| crate::chat::parse_id(id))
                .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "Invalid response ID."))
        })
        .transpose()?;
    let (started_from, started_until) =
        date_range(query.started_from.as_deref(), query.started_to.as_deref())?;
    if query.min_attempts == Some(0) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Minimum attempts must be at least one.",
        ));
    }
    let page_size = query.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Choose between 1 and 100 requests per page.",
        ));
    }
    let filters = Filters {
        id,
        started_from,
        started_until,
        status: query.status,
        key: query.key,
        recovered: query.recovered,
        worker: query.worker,
        trigger: query.trigger,
        waited_for_launch: query.waited_for_launch,
        min_first_output_ms: query.min_first_output_ms,
        min_worker_wait_ms: query.min_worker_wait_ms,
        min_attempts: query.min_attempts,
    };
    let page = tokio::task::spawn_blocking(move || {
        app.store.find_timings(
            query.page.unwrap_or(1),
            page_size,
            query.snapshot,
            principal.owner(),
            filters,
        )
    })
    .await
    .map_err(|error| internal(error.into()))?
    .map_err(internal)?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(page),
    ))
}

#[derive(Deserialize)]
struct CostQuery {
    days: Option<u8>,
}

async fn costs(
    State(app): State<Shared>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<CostQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let days = query.days.unwrap_or(7);
    if !(1..=90).contains(&days) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Choose a period between 1 and 90 days.",
        ));
    }
    let report =
        tokio::task::spawn_blocking(move || app.store.cost_report(days, principal.owner()))
            .await
            .map_err(|error| internal(error.into()))?
            .map_err(internal)?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(report),
    ))
}

async fn save_cost_rates(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(rates): Json<store::costs::Rates>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    app.store
        .put(store::costs::SETTING, &rates)
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn request_timeline(
    State(app): State<Shared>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let timeline = app
        .store
        .request_timeline(id, principal.owner())
        .map_err(internal)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Request not found."))?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(timeline),
    ))
}

pub(crate) fn same_origin(headers: &HeaderMap) -> Result<(), ApiError> {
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
    #[serde(default)]
    resume_on_restart: bool,
}

async fn pause(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(value): Json<Pause>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    let requests = {
        let _admission = app.benchmark.lock().unwrap();
        let persist_pause = value.paused && !value.resume_on_restart;
        app.store.put("paused", &persist_pause).map_err(internal)?;
        app.paused.store(value.paused, Ordering::Release);
        if value.paused {
            app.startup_warm.lock().unwrap().take();
        }
        app.demand.load(Ordering::Relaxed)
    };
    tracing::info!(
        paused = value.paused,
        resume_on_restart = value.paused && value.resume_on_restart,
        requests,
        "Gateway pause setting updated"
    );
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
    let _admission = app.benchmark.lock().unwrap();
    app.store
        .put("idle_secs", &value.idle_seconds)
        .map_err(internal)?;
    *app.idle_secs.lock().unwrap() = value.idle_seconds;
    app.wake.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupWarmTimeout {
    startup_warm_timeout_seconds: u64,
}

async fn save_startup_warm(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(input): Json<StartupWarmTimeout>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    let seconds = input.startup_warm_timeout_seconds;
    if !(1..=3600).contains(&seconds) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "startup warm timeout must be 1 to 3600 seconds",
        ));
    }
    let mut timeout = app.startup_warm_secs.lock().unwrap();
    app.store
        .put(crate::startup_warm::SETTING, &seconds)
        .map_err(internal)?;
    *timeout = seconds;
    app.wake.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllocationTimeout {
    allocation_timeout_seconds: u64,
}

async fn save_allocation_timeout(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(value): Json<AllocationTimeout>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    let seconds = value.allocation_timeout_seconds;
    let maximum = runtime::WORKER_STARTUP_TIMEOUT_SECS;
    if !(1..=maximum).contains(&seconds) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("allocation timeout must be 1 to {maximum} seconds"),
        ));
    }
    let mut timeout = app.allocation_timeout_secs.lock().unwrap();
    app.store
        .put(runtime::ALLOCATION_TIMEOUT_SETTING, &seconds)
        .map_err(internal)?;
    *timeout = seconds;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_migration(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(settings): Json<runtime::migration::Settings>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    if settings.improvement_percent == 0 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Minimum improvement must be a positive whole percentage",
        ));
    }
    let _admission = app.benchmark.lock().unwrap();
    let mut migration = app.migration.lock().unwrap();
    app.store
        .put(runtime::migration::SETTING, &settings)
        .map_err(internal)?;
    migration.settings = settings;
    app.wake.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

async fn save_handoff(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(settings): Json<HandoffSettings>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    settings
        .validate()
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
    let mut handoff = app.handoff.lock().unwrap();
    app.store
        .put(runtime::HANDOFF_SETTING, &settings)
        .map_err(internal)?;
    *handoff = settings;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_warm_schedule(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(settings): Json<crate::warm_schedule::ScheduleSettings>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    let schedule = settings
        .build()
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
    let _admission = app.benchmark.lock().unwrap();
    let mut current = app.warm_schedule.lock().unwrap();
    app.store
        .put(crate::warm_schedule::SETTING, &schedule.settings)
        .map_err(internal)?;
    *current = schedule;
    app.wake.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

async fn save_capacity(
    State(app): State<Shared>,
    Json(settings): Json<CapacitySettings>,
) -> Result<StatusCode, ApiError> {
    settings
        .validate()
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
    let _admission = app.benchmark.lock().unwrap();
    let capacity = *app.capacity.lock().unwrap();
    let inference = *app.inference.lock().unwrap();
    inference
        .validate(settings.worker)
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
    require_context_change_idle(
        &app,
        inference.limits(capacity.worker),
        inference.limits(settings.worker),
    )?;
    app.store
        .put(capacity::SETTING, &settings)
        .map_err(internal)?;
    let mut capacity = app.capacity.lock().unwrap();
    app.apply_capacity(settings, app.ready.borrow().as_deref());
    *capacity = settings;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_inference(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(settings): Json<inference::Settings>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    let _admission = app.benchmark.lock().unwrap();
    let capacity = *app.capacity.lock().unwrap();
    let inference = *app.inference.lock().unwrap();
    settings
        .validate(capacity.worker)
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
    require_context_change_idle(
        &app,
        inference.limits(capacity.worker),
        settings.limits(capacity.worker),
    )?;
    app.store
        .put(inference::SETTING, &settings)
        .map_err(internal)?;
    *app.inference.lock().unwrap() = settings;
    Ok(StatusCode::NO_CONTENT)
}

fn require_context_change_idle(
    app: &Shared,
    current: inference::Limits,
    next: inference::Limits,
) -> Result<(), ApiError> {
    if current.context_window != next.context_window
        && (app.demand.load(Ordering::Acquire) > 0 || app.current_worker_id().is_some())
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Drain and pause the worker before changing the context window.",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GpuScores {
    scores: std::collections::BTreeMap<String, f64>,
}

async fn gpu_scores(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(value): Json<GpuScores>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    let scores = crate::gpu_scores::Scores::from_values(value.scores)
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
    let _admission = app.benchmark.lock().unwrap();
    scores.save(&app.store).map_err(internal)?;
    app.wake.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

async fn save_spot_penalty(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(settings): Json<spot_penalties::Settings>,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    settings
        .validate()
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
    let _admission = app.benchmark.lock().unwrap();
    settings.save(&app.store).map_err(internal)?;
    app.wake.notify_one();
    Ok(StatusCode::NO_CONTENT)
}
