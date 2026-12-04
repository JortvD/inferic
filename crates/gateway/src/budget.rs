use crate::{
    app::{App, Shared},
    http::{ApiError, api_error, internal},
    store::budget::{Gate, Limits, Status},
};
use axum::{Json, extract::State, http::StatusCode};
use jiff::Timestamp;
use std::time::Duration;
use tokio::sync::watch;

pub(crate) fn evaluate(app: &App, limits: Option<Limits>) -> anyhow::Result<Status> {
    let status = app.store.evaluate_budget(Timestamp::now(), limits)?;
    publish(app, &status);
    Ok(status)
}

pub(crate) fn publish(app: &App, status: &Status) {
    if status.blocked {
        app.startup_warm.lock().unwrap().take();
    }
    if app.budget.send_if_modified(|gate| {
        if *gate == status.gate {
            return false;
        }
        *gate = status.gate.clone();
        true
    }) {
        app.wake.notify_one();
    }
}

// Call under the admission lock so a settings change and dispatch cannot pass each other.
pub(crate) fn check(app: &App) -> anyhow::Result<Gate> {
    let gate = app.budget.borrow().clone();
    if gate.configured || gate.blocked() {
        return Ok(evaluate(app, None)?.gate);
    }
    Ok(gate)
}

pub(crate) fn refresh(app: &App) -> anyhow::Result<Status> {
    let _admission = app.benchmark.lock().unwrap();
    evaluate(app, None)
}

pub(crate) fn rejection(gate: &Gate) -> ApiError {
    let (status, mut body) = api_error(StatusCode::SERVICE_UNAVAILABLE, gate.message());
    body.0["error"]["code"] = serde_json::json!("inferic_spending_limit");
    (status, body)
}

pub(crate) async fn wait_for_block(receiver: &mut watch::Receiver<Gate>) -> Gate {
    receiver
        .wait_for(Gate::blocked)
        .await
        .expect("application owns the budget sender")
        .clone()
}

pub(crate) async fn status(State(app): State<Shared>) -> Result<Json<Status>, ApiError> {
    Ok(Json(refresh(&app).map_err(internal)?))
}

pub(crate) async fn save(
    State(app): State<Shared>,
    Json(limits): Json<Limits>,
) -> Result<Json<Status>, ApiError> {
    if [limits.daily_microusd, limits.monthly_microusd]
        .into_iter()
        .flatten()
        .any(|limit| !(1..=1_000_000_000_000).contains(&limit))
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Enter a positive spending limit up to $1,000,000 USD, or leave it disabled.",
        ));
    }
    let _admission = app.benchmark.lock().unwrap();
    Ok(Json(evaluate(&app, Some(limits)).map_err(internal)?))
}

pub(crate) async fn monitor(app: Shared) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut health_window = None;
    loop {
        tick.tick().await;
        if let Err(error) = refresh(&app) {
            tracing::error!(%error,"could not evaluate spending limits");
        }
        let now = crate::store::benchmarks::utc_ms();
        let window = now.div_euclid(300_000);
        if health_window != Some(window) {
            match app.store.evaluate_inference_health(now) {
                Ok(()) => health_window = Some(window),
                Err(error) => tracing::error!(%error,"could not evaluate inference health"),
            }
        }
    }
}
