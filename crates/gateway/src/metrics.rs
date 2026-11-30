use crate::app::Shared;
use axum::{Json, extract::State, http::header, response::IntoResponse};
use inferic_protocol::WorkerResources;
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use uuid::Uuid;

const PERIOD: Duration = Duration::from_secs(2);
const RETENTION: Duration = Duration::from_secs(15 * 60);
const MAX_SAMPLES: usize = (RETENTION.as_secs() / PERIOD.as_secs()) as usize + 1;

#[derive(Default)]
pub struct LiveMetrics {
    tokens: AtomicU64,
    pending: AtomicU64,
    dispatched: AtomicU64,
    history: Mutex<VecDeque<Sample>>,
    resources: Mutex<HashMap<Uuid, (Instant, WorkerResources)>>,
}

#[derive(Clone, Copy, Serialize)]
struct Sample {
    timestamp_ms: u64,
    tokens_per_second: f64,
    live_requests: usize,
    dispatched_requests: usize,
    pending_checkpoint_bytes: u64,
    worker_id: Option<Uuid>,
    worker: Option<WorkerResources>,
}

impl LiveMetrics {
    pub fn record_tokens(&self, count: usize) {
        self.tokens.fetch_add(count as u64, Ordering::Relaxed);
    }

    pub fn add_pending(&self, bytes: usize) {
        self.pending.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn remove_pending(&self, bytes: usize) {
        self.pending.fetch_sub(bytes as u64, Ordering::Relaxed);
    }

    pub fn dispatched(&self) {
        self.dispatched.fetch_add(1, Ordering::Relaxed);
    }

    pub fn undispatched(&self) {
        self.dispatched.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn worker_sample(&self, worker: Uuid, sample: WorkerResources) {
        self.resources
            .lock()
            .unwrap()
            .insert(worker, (Instant::now(), sample));
    }

    pub fn worker_disconnected(&self, worker: Uuid) {
        self.resources.lock().unwrap().remove(&worker);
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
    let dispatched_requests = app.metrics.dispatched.load(Ordering::Relaxed) as usize;
    let slot_id = |slot: &Mutex<Option<crate::worker::Slot>>| {
        slot.lock()
            .unwrap()
            .as_ref()
            .filter(|slot| !slot.record.staging)
            .map(|slot| slot.record.id)
    };
    let primary = slot_id(&app.slot);
    let draining = slot_id(&app.draining);
    let resources = app.metrics.resources.lock().unwrap();
    let worker = primary.into_iter().chain(draining).find_map(|id| {
        let (received, sample) = resources.get(&id)?;
        (received.elapsed() <= Duration::from_secs(12)).then_some((id, *sample))
    });
    app.metrics.push(Sample {
        timestamp_ms,
        tokens_per_second,
        live_requests,
        dispatched_requests: dispatched_requests.min(live_requests),
        pending_checkpoint_bytes: app.metrics.pending.load(Ordering::Relaxed),
        worker_id: worker.map(|(id, _)| id),
        worker: worker.map(|(_, sample)| sample),
    });
}
