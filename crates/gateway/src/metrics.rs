use crate::app::Shared;
use axum::{Json, extract::State, http::header, response::IntoResponse};
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{Instant, MissedTickBehavior, interval_at};

const PERIOD: Duration = Duration::from_secs(2);
const RETENTION: Duration = Duration::from_secs(15 * 60);
const MAX_SAMPLES: usize = (RETENTION.as_secs() / PERIOD.as_secs()) as usize + 1;

#[derive(Default)]
pub struct LiveMetrics {
    tokens: AtomicU64,
    history: Mutex<VecDeque<Sample>>,
}

#[derive(Clone, Copy, Serialize)]
struct Sample {
    timestamp_ms: u64,
    tokens_per_second: f64,
    live_requests: usize,
    dispatched_requests: usize,
    cache_bytes: u64,
}

impl LiveMetrics {
    pub fn record_tokens(&self, count: usize) {
        self.tokens.fetch_add(count as u64, Ordering::Relaxed);
    }

    fn push(&self, sample: Sample) {
        let mut history = self.history.lock().unwrap();
        let cutoff = sample
            .timestamp_ms
            .saturating_sub(RETENTION.as_millis() as u64);
        while history.len() >= MAX_SAMPLES
            || history
                .front()
                .is_some_and(|point| point.timestamp_ms < cutoff)
        {
            history.pop_front();
        }
        history.push_back(sample);
    }
}

pub async fn history(State(app): State<Shared>) -> impl IntoResponse {
    let points: Vec<_> = app
        .metrics
        .history
        .lock()
        .unwrap()
        .iter()
        .copied()
        .collect();
    ([(header::CACHE_CONTROL, "no-store")], Json(points))
}

pub async fn sample(app: Shared) {
    let start = Instant::now();
    let started_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    push_snapshot(&app, started_at, 0.0);
    let mut previous = start;
    let mut ticks = interval_at(start + PERIOD, PERIOD);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let now = Instant::now();
        let elapsed = now.duration_since(previous);
        if elapsed.is_zero() {
            continue;
        }
        let tokens = app.metrics.tokens.swap(0, Ordering::Relaxed);
        let timestamp_ms = started_at + now.duration_since(start).as_millis() as u64;
        let tokens_per_second = tokens as f64 / elapsed.as_secs_f64();
        push_snapshot(&app, timestamp_ms, tokens_per_second);
        previous = now;
    }
}

fn push_snapshot(app: &Shared, timestamp_ms: u64, tokens_per_second: f64) {
    let live_requests = app.demand.load(Ordering::Relaxed);
    let worker = app.ready.borrow().clone();
    let dispatched_requests = worker
        .map_or(0, |worker| worker.pending.lock().unwrap().len())
        .min(live_requests);
    app.metrics.push(Sample {
        timestamp_ms,
        tokens_per_second,
        live_requests,
        dispatched_requests,
        cache_bytes: app.store.cached_bytes(),
    });
}
