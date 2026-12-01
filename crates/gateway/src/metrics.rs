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
    checkpoint: Mutex<CheckpointActivity>,
    pressure: Mutex<HashMap<Uuid, inferic_protocol::checkpoints::Pressure>>,
    resources: Mutex<HashMap<Uuid, (Instant, WorkerResources)>>,
}

#[derive(Default)]
struct CheckpointActivity {
    batches: u64,
    bytes: u64,
    confirmed_at: Option<u64>,
    failed_at: Option<u64>,
    handoff: Option<Handoff>,
}

#[derive(Clone, Copy, Serialize)]
struct Handoff {
    worker_id: Uuid,
    at: u64,
    saved: bool,
}

#[derive(Clone, Copy, Serialize)]
struct GatewayStats {
    cpu_percent: Option<f64>,
    resident_memory_bytes: Option<u64>,
    admission_limit: usize,
}

#[derive(Clone, Copy, Serialize)]
struct Sample {
    timestamp_ms: u64,
    tokens_per_second: f64,
    live_requests: usize,
    dispatched_requests: usize,
    gateway: GatewayStats,
    pending_checkpoint_bytes: u64,
    worker_checkpoint_buffer_bytes: u64,
    worker_checkpoint_peak_bytes: u64,
    confirmed_checkpoint_batches: u64,
    confirmed_checkpoint_bytes: u64,
    checkpoint_confirmed_at: Option<u64>,
    checkpoint_failed_at: Option<u64>,
    gpu_checkpoint_handoff: Option<Handoff>,
    output_tokens_per_second: Option<f64>,
    prefill_tokens_per_second: Option<f64>,
    worker_id: Option<Uuid>,
    worker: Option<WorkerResources>,
}

impl LiveMetrics {
    pub fn record_tokens(&self, count: usize) {
        self.tokens.fetch_add(count as u64, Ordering::Relaxed);
    }

    pub fn checkpoint_pressure(&self, id: Uuid, pressure: inferic_protocol::checkpoints::Pressure) {
        self.pressure.lock().unwrap().insert(id, pressure);
    }

    pub fn remove_checkpoint_pressure(&self, id: Uuid) {
        self.pressure.lock().unwrap().remove(&id);
    }

    pub fn add_pending(&self, bytes: usize) {
        self.pending.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn remove_pending(&self, bytes: usize) {
        self.pending.fetch_sub(bytes as u64, Ordering::Relaxed);
    }

    pub fn checkpoint_confirmed(&self, bytes: usize) {
        let mut checkpoint = self.checkpoint.lock().unwrap();
        checkpoint.batches += 1;
        checkpoint.bytes += bytes as u64;
        checkpoint.confirmed_at = Some(crate::store::now());
    }

    pub fn checkpoint_failed(&self) {
        self.checkpoint.lock().unwrap().failed_at = Some(crate::store::now());
    }

    pub fn checkpoint_handoff(&self, worker_id: Uuid, saved: bool) {
        self.checkpoint.lock().unwrap().handoff = Some(Handoff {
            worker_id,
            saved,
            at: crate::store::now(),
        });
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
    push_snapshot(&app, started_at, 0.0, None);
    let mut previous_cpu = process_cpu_seconds();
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
        let current_cpu = process_cpu_seconds();
        let cpu_percent = current_cpu.zip(previous_cpu).map(|(current, previous)| {
            (current - previous).max(0.0) / elapsed.as_secs_f64() * 100.0
        });
        push_snapshot(&app, timestamp_ms, tokens_per_second, cpu_percent);
        previous_cpu = current_cpu;
        previous = now;
    }
}

fn push_snapshot(
    app: &Shared,
    timestamp_ms: u64,
    tokens_per_second: f64,
    cpu_percent: Option<f64>,
) {
    let gateway = GatewayStats {
        cpu_percent,
        resident_memory_bytes: resident_memory_bytes(),
        admission_limit: app.capacity.lock().unwrap().total_requests,
    };
    let live_requests = app.demand.load(Ordering::Relaxed);
    let dispatched_requests = app.metrics.dispatched.load(Ordering::Relaxed) as usize;
    let worker_id = app.current_worker_id();
    let worker = worker_id.and_then(|id| {
        let resources = app.metrics.resources.lock().unwrap();
        let (received, sample) = resources.get(&id)?;
        (received.elapsed() <= Duration::from_secs(12)).then_some(*sample)
    });
    let reserved = app
        .benchmark
        .lock()
        .unwrap()
        .current
        .as_ref()
        .is_some_and(|(_, worker)| Some(worker.id) == worker_id);
    let rates = worker.filter(|_| !reserved);
    let (worker_checkpoint_buffer_bytes, worker_checkpoint_peak_bytes) = {
        let pressure = app.metrics.pressure.lock().unwrap();
        pressure.values().fold((0u64, 0), |(bytes, peak), sample| {
            (
                bytes.saturating_add(sample.buffered_bytes),
                peak.max(sample.high_water_bytes),
            )
        })
    };
    let mut checkpoint = app.metrics.checkpoint.lock().unwrap();
    app.metrics.push(Sample {
        timestamp_ms,
        tokens_per_second,
        live_requests,
        dispatched_requests: dispatched_requests.min(live_requests),
        gateway,
        pending_checkpoint_bytes: app.metrics.pending.load(Ordering::Relaxed),
        worker_checkpoint_buffer_bytes,
        worker_checkpoint_peak_bytes,
        confirmed_checkpoint_batches: std::mem::take(&mut checkpoint.batches),
        confirmed_checkpoint_bytes: std::mem::take(&mut checkpoint.bytes),
        checkpoint_confirmed_at: checkpoint.confirmed_at,
        checkpoint_failed_at: checkpoint.failed_at,
        gpu_checkpoint_handoff: checkpoint.handoff,
        output_tokens_per_second: rates.and_then(|sample| sample.output_tokens_per_second),
        prefill_tokens_per_second: rates.and_then(|sample| sample.prefill_tokens_per_second),
        worker_id,
        worker,
    });
}

#[cfg(unix)]
fn process_cpu_seconds() -> Option<f64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // getrusage initializes the struct on success.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return None;
    }
    let usage = unsafe { usage.assume_init() };
    let seconds = |value: libc::timeval| value.tv_sec as f64 + value.tv_usec as f64 / 1_000_000.0;
    Some(seconds(usage.ru_utime) + seconds(usage.ru_stime))
}

#[cfg(not(unix))]
fn process_cpu_seconds() -> Option<f64> {
    None
}

#[cfg(target_os = "linux")]
fn resident_memory_bytes() -> Option<u64> {
    // procfs generates this small file from the current process counters.
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let rss = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    rss.split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(target_os = "macos")]
fn resident_memory_bytes() -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    // The kernel fills proc_taskinfo when the return value matches its size.
    let result = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    (result == size).then(|| unsafe { info.assume_init() }.pti_resident_size)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn resident_memory_bytes() -> Option<u64> {
    None
}
