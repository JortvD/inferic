mod activity;

use self::activity::{CheckpointWindow, EngineCounters, RecentTimings, TimingWindow};
use crate::app::Shared;
use crate::{request_timing::RequestTiming, store::dashboard::DashboardTotals};
use axum::{
    Json,
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
};
use inferic_protocol::{EngineResources, WorkerResources, checkpoints::Pressure};
use serde::{Deserialize, Serialize};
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
const COST_WINDOW: Duration = Duration::from_secs(300);
const LATENCY_WINDOW: Duration = Duration::from_secs(60);
const RETENTION: Duration = Duration::from_secs(15 * 60);
const MAX_SAMPLES: usize = (RETENTION.as_secs() / PERIOD.as_secs()) as usize + 1;

#[derive(Default)]
pub struct LiveMetrics {
    tokens: AtomicU64,
    dispatched: AtomicU64,
    reconnects: AtomicU64,
    queued_since: Mutex<HashMap<Uuid, Instant>>,
    idle_deadline: Mutex<Option<(Uuid, Instant)>>,
    timings: Mutex<RecentTimings>,
    history: Mutex<VecDeque<Sample>>,
    first_output: Mutex<RecentLatencies>,
    first_model_token: Mutex<RecentLatencies>,
    checkpoint: Mutex<CheckpointActivity>,
    pressure: Mutex<CheckpointPressure>,
    resources: Mutex<HashMap<Uuid, (Instant, WorkerResources)>>,
}

#[derive(Default)]
struct CheckpointPressure {
    attempts: HashMap<Uuid, Pressure>,
    interval: CheckpointWindow,
}

#[derive(Default)]
struct RecentLatencies(VecDeque<(Instant, u64)>);

impl RecentLatencies {
    fn prune(&mut self, now: Instant, retention: Duration) {
        while self
            .0
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= retention)
        {
            self.0.pop_front();
        }
    }

    fn record(&mut self, now: Instant, latency_ms: u64) {
        self.0.push_back((now, latency_ms));
    }

    fn percentiles(&self, end: Instant, window: Duration) -> LatencyPercentiles {
        let mut sorted: Vec<_> = self
            .0
            .iter()
            .rev()
            .skip_while(|(at, _)| *at > end)
            .take_while(|(at, _)| end.duration_since(*at) < window)
            .map(|(_, latency)| *latency)
            .collect();
        if sorted.is_empty() {
            return LatencyPercentiles::default();
        }
        sorted.sort_unstable();
        let rank = |percent: usize| Some(sorted[(sorted.len() * percent).div_ceil(100) - 1]);
        LatencyPercentiles {
            p50_ms: rank(50),
            p95_ms: rank(95),
            p99_ms: rank(99),
        }
    }
}

#[derive(Clone, Copy, Default, Serialize)]
struct LatencyPercentiles {
    p50_ms: Option<u64>,
    p95_ms: Option<u64>,
    p99_ms: Option<u64>,
}

#[derive(Default)]
struct CheckpointActivity {
    batches: u64,
    bytes: u64,
    confirmed_at: Option<u64>,
    failed_at: Option<u64>,
    handoff: Option<Handoff>,
    operations: CheckpointOperations,
}

#[derive(Clone, Copy, Default, Serialize)]
struct CheckpointOperations {
    put: OperationCount,
    get: OperationCount,
    delete: OperationCount,
}

#[derive(Clone, Copy, Default, Serialize)]
struct OperationCount {
    attempts: u64,
    succeeded: u64,
    failed: u64,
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
    replay_memory_bytes: usize,
    replay_memory_limit_bytes: usize,
    replay_memory_exhausted_streams: u64,
}

#[derive(Clone, Copy, Serialize)]
struct Sample {
    #[serde(skip)]
    sampled_at: Instant,
    timestamp_ms: u64,
    tokens_per_second: f64,
    live_requests: usize,
    dispatched_requests: usize,
    queued_requests: usize,
    oldest_queued_ms: Option<u64>,
    stream_reconnects: u64,
    idle_deadline_ms: Option<u64>,
    decode_p10: Option<f64>,
    decode_p50: Option<f64>,
    #[serde(skip)]
    engine_counters: EngineCounters,
    #[serde(skip)]
    engine_baseline: Option<EngineResources>,
    prefix_cache_hit_percent: Option<f64>,
    #[serde(skip)]
    checkpoint_interval: CheckpointWindow,
    checkpoint_lag_ms: Option<f64>,
    output_cost_per_million_usd: Option<f64>,
    first_useful_output_p50_ms: Option<u64>,
    first_useful_output_p95_ms: Option<u64>,
    first_model_token_p50_ms: Option<u64>,
    first_model_token_p95_ms: Option<u64>,
    first_model_token_p99_ms: Option<u64>,
    gateway: GatewayStats,
    checkpoint_operations: CheckpointOperations,
    worker_checkpoint_buffer_bytes: u64,
    worker_checkpoint_peak_bytes: u64,
    confirmed_checkpoint_batches: u64,
    confirmed_checkpoint_bytes: u64,
    checkpoint_confirmed_at: Option<u64>,
    checkpoint_failed_at: Option<u64>,
    gpu_checkpoint_handoff: Option<Handoff>,
    output_tokens_per_second: Option<f64>,
    prefill_tokens_per_second: Option<f64>,
    prompt_tokens_per_second: Option<f64>,
    kv_cache_percent: Option<f64>,
    worker_id: Option<Uuid>,
    worker: Option<WorkerResources>,
}

impl LiveMetrics {
    pub fn record_tokens(&self, count: usize) {
        self.tokens.fetch_add(count as u64, Ordering::Relaxed);
    }

    pub fn record_first_output(&self, latency_ms: u64) {
        let mut recent = self.first_output.lock().unwrap();
        recent.record(Instant::now(), latency_ms);
    }

    pub fn record_first_model_token(&self, latency_ms: u64) {
        let mut recent = self.first_model_token.lock().unwrap();
        recent.record(Instant::now(), latency_ms);
    }

    pub fn checkpoint_pressure(&self, id: Uuid, report: Pressure) {
        let mut pressure = self.pressure.lock().unwrap();
        let CheckpointPressure { attempts, interval } = &mut *pressure;
        interval.observe(attempts.entry(id).or_default(), report);
    }

    pub fn remove_checkpoint_pressure(&self, id: Uuid) {
        self.pressure.lock().unwrap().attempts.remove(&id);
    }

    pub fn request_timing(&self, timing: &RequestTiming) {
        self.timings.lock().unwrap().record(timing);
    }

    pub fn stream_reconnected(&self) {
        self.reconnects.fetch_add(1, Ordering::Relaxed);
    }

    pub fn queued(&self, id: Uuid) {
        self.queued_since.lock().unwrap().insert(id, Instant::now());
    }

    pub fn unqueued(&self, id: Uuid) {
        self.queued_since.lock().unwrap().remove(&id);
    }

    pub fn idle_deadline(&self, worker: Uuid, deadline: Option<Instant>) {
        *self.idle_deadline.lock().unwrap() = deadline.map(|deadline| (worker, deadline));
    }

    pub fn checkpoint_operation(&self, operation: &str, success: Option<bool>) {
        let mut checkpoint = self.checkpoint.lock().unwrap();
        let count = match operation {
            "put" => &mut checkpoint.operations.put,
            "get" => &mut checkpoint.operations.get,
            "delete" => &mut checkpoint.operations.delete,
            _ => return,
        };
        match success {
            None => count.attempts += 1,
            Some(true) => count.succeeded += 1,
            Some(false) => count.failed += 1,
        }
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

    pub fn clear_worker_sample(&self, worker: Uuid) {
        self.resources.lock().unwrap().remove(&worker);
    }

    fn push(&self, mut sample: Sample) {
        let mut history = self.history.lock().unwrap();
        if let Some(engine) = sample.engine_baseline
            && let Some(previous) = history
                .back()
                .filter(|previous| previous.worker_id == sample.worker_id)
                .and_then(|previous| previous.engine_baseline)
        {
            sample.engine_counters = EngineCounters::delta(previous, engine);
        }
        let mut checkpoint = sample.checkpoint_interval;
        for previous in history
            .iter()
            .rev()
            .take_while(|point| sample.sampled_at.duration_since(point.sampled_at) < LATENCY_WINDOW)
        {
            checkpoint.add(previous.checkpoint_interval);
        }
        sample.checkpoint_lag_ms = (checkpoint.batches > 0).then(|| {
            (checkpoint.batch_age_ms + checkpoint.upload_ms) as f64 / checkpoint.batches as f64
        });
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

#[derive(Deserialize)]
pub struct HistoryQuery {
    minutes: Option<u64>,
}

#[derive(Default, Serialize)]
struct WindowHistory {
    samples: Vec<Sample>,
    latency: LatencyPercentiles,
    useful_output: LatencyPercentiles,
    timing: TimingWindow,
    checkpoint: CheckpointWindow,
    engine: EngineCounters,
    stream_reconnects: u64,
    totals: Option<DashboardTotals>,
    tax_percent: Option<f64>,
}

pub async fn history(State(app): State<Shared>, Query(query): Query<HistoryQuery>) -> Response {
    let headers = [(header::CACHE_CONTROL, "no-store")];
    let rates = match app
        .store
        .get::<crate::store::costs::Rates>(crate::store::costs::SETTING)
    {
        Ok(rates) => rates.unwrap_or_default(),
        Err(error) => return crate::http::internal(error).into_response(),
    };
    let multiplier = rates.multiplier();
    let taxed = |mut point: Sample| {
        point.output_cost_per_million_usd = point
            .output_cost_per_million_usd
            .map(|cost| cost * multiplier);
        point
    };
    let Some(minutes) = query.minutes else {
        let points: Vec<_> = app
            .metrics
            .history
            .lock()
            .unwrap()
            .iter()
            .copied()
            .map(taxed)
            .collect();
        return (headers, Json(points)).into_response();
    };
    if !(1..=RETENTION.as_secs() / 60).contains(&minutes) {
        return axum::http::StatusCode::BAD_REQUEST.into_response();
    }
    let window = Duration::from_secs(minutes * 60);
    let response = {
        let useful_output = app.metrics.first_output.lock().unwrap();
        let recent = app.metrics.first_model_token.lock().unwrap();
        let timings = app.metrics.timings.lock().unwrap();
        let history = app.metrics.history.lock().unwrap();
        let mut response = WindowHistory {
            tax_percent: rates.tax_percent,
            ..Default::default()
        };
        if let Some(last) = history.back() {
            response.latency = recent.percentiles(last.sampled_at, window);
            response.useful_output = useful_output.percentiles(last.sampled_at, window);
            response.timing = timings.summarize(last.sampled_at, window);
            for point in history
                .iter()
                .filter(|point| last.sampled_at.duration_since(point.sampled_at) < window)
            {
                response.samples.push(taxed(*point));
                response.checkpoint.add(point.checkpoint_interval);
                response.engine.add(point.engine_counters);
                response.stream_reconnects += point.stream_reconnects;
            }
        }
        response
    };
    let mut response = response;
    if let Some(last) = response.samples.last().copied() {
        let store = app.clone();
        let totals = tokio::task::spawn_blocking(move || {
            store
                .store
                .dashboard_totals(last.timestamp_ms, minutes * 60_000, last.worker_id)
        })
        .await;
        match totals {
            Ok(Ok(mut totals)) => {
                totals.worker_spend_microusd =
                    totals.worker_spend_microusd.map(|cost| cost * multiplier);
                response.totals = Some(totals);
            }
            Ok(Err(error)) => tracing::warn!(%error, "could not load dashboard totals"),
            Err(error) => tracing::warn!(%error, "dashboard totals task stopped"),
        }
    }
    (headers, Json(response)).into_response()
}

pub async fn sample(app: Shared) {
    let start = Instant::now();
    let started_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    push_snapshot(&app, start, started_at, 0.0, None, None);
    let mut rolling_tokens = VecDeque::new();
    let mut rolling_total = 0;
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
        rolling_tokens.push_back((now, tokens));
        rolling_total += tokens;
        while rolling_tokens
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= COST_WINDOW)
        {
            rolling_total -= rolling_tokens.pop_front().unwrap().1;
        }
        let output_cost = if rolling_total > 0 {
            let from = timestamp_ms
                .saturating_sub(COST_WINDOW.as_millis() as u64)
                .max(started_at);
            match app.store.dashboard_gpu_spend(from, timestamp_ms) {
                Ok(spend) => spend.map(|microusd| microusd / rolling_total as f64),
                Err(error) => {
                    tracing::warn!(%error, "could not estimate dashboard GPU cost");
                    None
                }
            }
        } else {
            None
        };
        push_snapshot(
            &app,
            now,
            timestamp_ms,
            tokens_per_second,
            cpu_percent,
            output_cost,
        );
        previous_cpu = current_cpu;
        previous = now;
    }
}

fn push_snapshot(
    app: &Shared,
    sampled_at: Instant,
    timestamp_ms: u64,
    tokens_per_second: f64,
    cpu_percent: Option<f64>,
    output_cost_per_million_usd: Option<f64>,
) {
    let (replay_memory_bytes, replay_memory_limit_bytes, replay_memory_exhausted_streams) =
        app.replay_budget.sample();
    let gateway = GatewayStats {
        cpu_percent,
        resident_memory_bytes: resident_memory_bytes(),
        admission_limit: app.capacity.lock().unwrap().total_requests,
        replay_memory_bytes,
        replay_memory_limit_bytes,
        replay_memory_exhausted_streams,
    };
    let live_requests = app.demand.load(Ordering::Relaxed);
    let dispatched_requests =
        (app.metrics.dispatched.load(Ordering::Relaxed) as usize).min(live_requests);
    let queued_requests = live_requests - dispatched_requests;
    let first_output = {
        let mut recent = app.metrics.first_output.lock().unwrap();
        recent.prune(sampled_at, RETENTION);
        recent.percentiles(sampled_at, LATENCY_WINDOW)
    };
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
    let (worker_checkpoint_buffer_bytes, worker_checkpoint_peak_bytes, checkpoint_interval) = {
        let mut pressure = app.metrics.pressure.lock().unwrap();
        let (bytes, peak) = pressure
            .attempts
            .values()
            .fold((0u64, 0), |(bytes, peak), sample| {
                (
                    bytes.saturating_add(sample.buffered_bytes),
                    peak.max(sample.high_water_bytes),
                )
            });
        (bytes, peak, std::mem::take(&mut pressure.interval))
    };
    let oldest_queued_ms = if queued_requests > 0 {
        app.metrics
            .queued_since
            .lock()
            .unwrap()
            .values()
            .min()
            .map(|since| crate::request_timing::ms(sampled_at.saturating_duration_since(*since)))
    } else {
        None
    };
    let idle_deadline_ms = (*app.metrics.idle_deadline.lock().unwrap())
        .filter(|(id, _)| live_requests == 0 && Some(*id) == worker_id)
        .map(|(_, deadline)| {
            timestamp_ms + crate::request_timing::ms(deadline.saturating_duration_since(sampled_at))
        });
    let mut checkpoint = app.metrics.checkpoint.lock().unwrap();
    let mut recent = app.metrics.first_model_token.lock().unwrap();
    recent.prune(sampled_at, RETENTION);
    let first_model_token = recent.percentiles(sampled_at, LATENCY_WINDOW);
    let mut timings = app.metrics.timings.lock().unwrap();
    timings.prune(sampled_at, RETENTION);
    let timing = timings.summarize(sampled_at, LATENCY_WINDOW);
    app.metrics.push(Sample {
        sampled_at,
        timestamp_ms,
        tokens_per_second,
        live_requests,
        dispatched_requests,
        queued_requests,
        oldest_queued_ms,
        idle_deadline_ms,
        stream_reconnects: app.metrics.reconnects.swap(0, Ordering::Relaxed),
        decode_p10: timing.decode_p10,
        decode_p50: timing.decode_p50,
        engine_counters: EngineCounters::default(),
        engine_baseline: rates.and_then(|sample| sample.engine),
        prefix_cache_hit_percent: rates.and_then(|sample| sample.engine?.prefix_cache_hit_percent),
        checkpoint_interval,
        checkpoint_lag_ms: None,
        output_cost_per_million_usd,
        first_useful_output_p50_ms: first_output.p50_ms,
        first_useful_output_p95_ms: first_output.p95_ms,
        first_model_token_p50_ms: first_model_token.p50_ms,
        first_model_token_p95_ms: first_model_token.p95_ms,
        first_model_token_p99_ms: first_model_token.p99_ms,
        gateway,
        checkpoint_operations: checkpoint.operations,
        worker_checkpoint_buffer_bytes,
        worker_checkpoint_peak_bytes,
        confirmed_checkpoint_batches: std::mem::take(&mut checkpoint.batches),
        confirmed_checkpoint_bytes: std::mem::take(&mut checkpoint.bytes),
        checkpoint_confirmed_at: checkpoint.confirmed_at,
        checkpoint_failed_at: checkpoint.failed_at,
        gpu_checkpoint_handoff: checkpoint.handoff,
        output_tokens_per_second: rates.and_then(|sample| sample.output_tokens_per_second),
        prefill_tokens_per_second: rates.and_then(|sample| sample.prefill_tokens_per_second),
        prompt_tokens_per_second: rates.and_then(|sample| sample.prompt_tokens_per_second),
        kv_cache_percent: worker.and_then(|sample| sample.kv_cache_percent),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_raw_observations_within_the_requested_window() {
        let start = Instant::now();
        let mut recent = RecentLatencies::default();
        assert!(recent.percentiles(start, LATENCY_WINDOW).p50_ms.is_none());
        recent.record(start, 5_000);
        for latency in (1..=100).rev() {
            recent.record(start + Duration::from_secs(1), latency);
        }
        recent.record(start + Duration::from_secs(61), 6_000);
        let end = start + LATENCY_WINDOW;
        let minute = recent.percentiles(end, LATENCY_WINDOW);
        assert_eq!(
            (minute.p50_ms, minute.p95_ms, minute.p99_ms),
            (Some(50), Some(95), Some(99))
        );
        let five = recent.percentiles(end, Duration::from_secs(300));
        assert_eq!(
            (five.p50_ms, five.p95_ms, five.p99_ms),
            (Some(51), Some(96), Some(100))
        );
        let expired = recent.percentiles(end + RETENTION, RETENTION);
        assert_eq!(expired.p50_ms, Some(6_000));
    }
}
