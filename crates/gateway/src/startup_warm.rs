use crate::{
    app::Shared,
    http::{ApiError, api_error, internal},
};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
};
use std::{sync::atomic::Ordering, time::Duration};
use tokio::time::Instant;

pub(crate) const SETTING: &str = "startup_warm_timeout_secs";
pub(crate) const DEFAULT_SECONDS: u64 = 300;

#[derive(Clone, Copy)]
pub(crate) enum Warm {
    Starting(Instant),
    Ready(Instant),
}

impl Warm {
    pub(crate) fn deadline(self, seconds: u64) -> Instant {
        match self {
            Self::Starting(requested) => {
                requested + Duration::from_secs(crate::runtime::WORKER_STARTUP_TIMEOUT_SECS)
            }
            Self::Ready(ready) => ready + Duration::from_secs(seconds),
        }
    }
}

pub(crate) async fn request(
    State(app): State<Shared>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    crate::serving::authorize(&headers, &app)?;
    let installed = app.installed.lock().await;
    let admission = app.benchmark.lock().unwrap();
    let budget = crate::budget::check(&app).map_err(internal)?;
    if budget.blocked() {
        return Err(crate::budget::rejection(&budget));
    }
    if app.paused.load(Ordering::Acquire) {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Inferic is paused",
        ));
    }
    if installed.is_none()
        || app.installing.load(Ordering::Acquire)
        || app.manifest.lock().unwrap().is_none()
    {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Inferic setup is incomplete",
        ));
    }
    if admission.current.is_some() {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Inferic is benchmarking the current GPU worker",
        ));
    }
    if app.demand.load(Ordering::Acquire) == 0
        && app.slot.lock().unwrap().is_none()
        && app.ready.borrow().is_none()
        && !app.scheduled_worker()
    {
        let now = Instant::now();
        let mut warm = app.startup_warm.lock().unwrap();
        let seconds = *app.startup_warm_secs.lock().unwrap();
        if warm.is_none_or(|warm| warm.deadline(seconds) <= now) {
            *warm = Some(Warm::Starting(now));
            app.wake.notify_one();
        }
    }
    Ok(StatusCode::ACCEPTED)
}
