pub(crate) mod export;
mod results;

use crate::{
    admin::same_origin,
    app::{App, Shared},
    http::{ApiError, api_error, internal},
    worker::Worker,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
};
use inferic_protocol::{
    Command,
    benchmark::{Event, Evidence, Mode, SCHEMA_VERSION},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::Ordering};
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Default)]
pub struct Reservation {
    pub current: Option<(Uuid, Arc<Worker>)>,
    pub idle_since: Option<Instant>,
    pub(crate) cold_start_request: Option<Uuid>,
}

fn eligible(app: &App, reservation: &Reservation) -> Result<Arc<Worker>, &'static str> {
    if reservation.current.is_some() {
        return Err("A benchmark already reserves the worker");
    }
    if app.budget.borrow().blocked() {
        return Err("A spending limit is blocking inference");
    }
    if app.paused.load(Ordering::Acquire) {
        return Err("Inference is paused");
    }
    if app.demand.load(Ordering::Acquire) != 0 {
        return Err("Inference requests are active, queued, or recovering");
    }
    app.ready
        .borrow()
        .as_ref()
        .filter(|worker| worker.benchmark_eligible())
        .cloned()
        .ok_or("A connected, ready inference worker is required")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    mode: Mode,
}

#[derive(Deserialize)]
pub struct Page {
    before: Option<i64>,
}

#[derive(Deserialize)]
pub struct Feed {
    after: Option<i64>,
    limit: Option<u32>,
    kind: Option<String>,
}

pub async fn start(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<Start>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    same_origin(&headers)?;
    let id = Uuid::new_v4();
    let mut reservation = app.benchmark.lock().unwrap();
    let budget = crate::budget::check(&app).map_err(internal)?;
    if budget.blocked() {
        return Err(crate::budget::rejection(&budget));
    }
    let worker =
        eligible(&app, &reservation).map_err(|reason| api_error(StatusCode::CONFLICT, reason))?;
    app.store
        .benchmark_create(id, worker.id, request.mode)
        .map_err(internal)?;
    if worker
        .send
        .send(Command::BenchmarkStart {
            id,
            mode: request.mode,
        })
        .is_err()
    {
        app.store
            .benchmark_interrupt(id, "Worker control connection closed during reservation")
            .map_err(internal)?;
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Worker connection closed",
        ));
    }
    reservation.current = Some((id, worker));
    app.wake.notify_one();
    Ok((StatusCode::ACCEPTED, Json(json!({"id":id}))))
}

pub fn rejection(app: &Shared, id: Uuid) -> Response {
    if let Err(error) = app.store.benchmark_reject(id) {
        tracing::error!(%error, %id, "could not count a request rejected by benchmark reservation");
    }
    let (status, body) = api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Inferic is benchmarking the current GPU worker. Retry after the benchmark finishes.",
    );
    (status, [(RETRY_AFTER, "30")], body).into_response()
}

pub async fn list(
    State(app): State<Shared>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, ApiError> {
    let (eligibility, offer) = {
        let reservation = app.benchmark.lock().unwrap();
        let eligibility = eligible(&app, &reservation);
        let offer = app.status.lock().unwrap().placement.clone();
        (eligibility.err(), offer)
    };
    let mut page = app.store.benchmark_runs(page.before).map_err(internal)?;
    page["eligible"] = json!(eligibility.is_none());
    page["eligibility_reason"] = json!(eligibility);
    page["offer"] = json!(offer);
    let rates = app
        .store
        .get::<crate::store::costs::Rates>(crate::store::costs::SETTING)
        .map_err(internal)?
        .unwrap_or_default();
    page["tax_percent"] = json!(rates.tax_percent);
    Ok(Json(page))
}

pub async fn cancel(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    same_origin(&headers)?;
    let reservation = app.benchmark.lock().unwrap();
    let worker = reservation
        .current
        .as_ref()
        .filter(|(active, _)| *active == id)
        .map(|(_, worker)| worker)
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "Benchmark is no longer active"))?;
    app.store.benchmark_cancelling(id).map_err(internal)?;
    worker
        .send
        .send(Command::BenchmarkCancel { id })
        .map_err(|_| api_error(StatusCode::SERVICE_UNAVAILABLE, "Worker connection closed"))?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn events(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    Query(feed): Query<Feed>,
) -> Result<Json<Value>, ApiError> {
    require_run(&app, id)?;
    let records = app
        .store
        .benchmark_records(
            id,
            feed.after.unwrap_or(0).max(0),
            feed.limit.unwrap_or(200).clamp(1, 1000),
            feed.kind.as_deref(),
        )
        .map_err(internal)?;
    let cursor = records.last().map(|last| last.cursor);
    Ok(Json(
        json!({"schema_version":SCHEMA_VERSION,"events":records,"next_cursor":cursor}),
    ))
}

pub fn require_run(app: &App, id: Uuid) -> Result<crate::store::benchmarks::Run, ApiError> {
    app.store
        .benchmark_run(id)
        .map_err(internal)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Benchmark run not found"))
}

pub async fn report(app: &Shared, worker: &Arc<Worker>, id: Uuid, event: Event) {
    let terminal = match &event.evidence {
        Evidence::Terminal(terminal) => Some(terminal.clone()),
        _ => None,
    };
    let sequence = event.sequence;
    let worker_id = worker.id;
    let db = app.clone();
    let ack =
        match tokio::task::spawn_blocking(move || db.store.benchmark_append(id, worker_id, &event))
            .await
        {
            Ok(Ok(ack)) => ack,
            Ok(Err(error)) => {
                tracing::warn!(%id, %error, "could not commit benchmark event");
                return;
            }
            Err(error) => {
                tracing::error!(%id, %error, "benchmark commit task stopped");
                return;
            }
        };
    let mut reservation = app.benchmark.lock().unwrap();
    let _ = worker
        .send
        .send(Command::BenchmarkAck { id, sequence: ack });
    if ack == sequence
        && let Some(terminal) = terminal
        && reservation
            .current
            .as_ref()
            .is_some_and(|(active, _)| *active == id)
    {
        if !terminal.restored {
            worker.stop_accepting();
            app.clear_ready_if(|w| w.id == worker_id);
            if let Some(slot) = app
                .slot
                .lock()
                .unwrap()
                .as_ref()
                .filter(|slot| slot.record.id == worker_id)
                && terminal.status != inferic_protocol::benchmark::Status::Interrupted
            {
                slot.reports
                    .failed("Could not restore the serving profile after benchmark".into());
            }
        }
        reservation.current = None;
        reservation.idle_since = Some(Instant::now());
        app.wake.notify_one();
    }
}

pub fn worker_lost(app: &App, worker: Uuid, reason: &str) {
    let mut reservation = app.benchmark.lock().unwrap();
    if let Some((id, connection)) = reservation.current.as_ref().filter(|(_, w)| w.id == worker) {
        connection.stop_accepting();
        if let Err(error) = app.store.benchmark_interrupt(*id, reason) {
            tracing::error!(%error, %id, "could not record benchmark interruption");
        }
        reservation.current = None;
        app.wake.notify_one();
    }
}
