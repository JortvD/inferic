use std::{
    sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    time::{Duration, Instant},
};

const BASE: usize = 8;
const MAX: usize = 16;
const MIN_FREE_BYTES: u64 = 34 * 1024 * 1024 * 1024;
const WINDOW: Duration = Duration::from_secs(5);

pub(crate) struct RangeTuning {
    limit: AtomicUsize,
    pub(super) active: AtomicUsize,
    pub(super) changed: tokio::sync::Notify,
    pub(super) read_ms: AtomicU64,
    pub(super) hash_ms: AtomicU64,
    pub(super) write_ms: AtomicU64,
    pub(super) ordered_ms: AtomicU64,
    pub(super) read_bytes: AtomicU64,
    pub(super) retries: AtomicU64,
}

impl Default for RangeTuning {
    fn default() -> Self {
        Self {
            limit: AtomicUsize::new(BASE),
            active: AtomicUsize::default(),
            changed: tokio::sync::Notify::new(),
            read_ms: AtomicU64::default(),
            hash_ms: AtomicU64::default(),
            write_ms: AtomicU64::default(),
            ordered_ms: AtomicU64::default(),
            read_bytes: AtomicU64::default(),
            retries: AtomicU64::default(),
        }
    }
}

impl RangeTuning {
    pub(super) fn limit(&self) -> usize {
        self.limit.load(Relaxed)
    }

    pub(super) fn failed_read(&self, throttled: bool) {
        self.retries.fetch_add(1, Relaxed);
        if throttled {
            self.limit.store(BASE, Relaxed);
        }
    }

    pub(crate) fn detail(&self) -> String {
        format!(
            "{} active ranges · up to {} per file · {} retries",
            self.active.load(Relaxed),
            self.limit(),
            self.retries.load(Relaxed)
        )
    }

    pub(crate) async fn sample(&self, window: &mut RangeWindow) {
        let elapsed = window.since.elapsed();
        if elapsed < WINDOW {
            return;
        }
        let (cpu, memory) = tokio::join!(
            tokio::fs::read_to_string("/proc/stat"),
            tokio::fs::read_to_string("/proc/meminfo"),
        );
        let current_cpu = cpu.ok().and_then(|text| crate::resources::cpu_ticks(&text));
        let busy = current_cpu
            .zip(window.cpu)
            .and_then(|(current, previous)| crate::resources::cpu_percent(current, previous));
        let free = memory
            .ok()
            .and_then(|text| crate::startup_storage::memory_available(&text));
        let now = Counters {
            read_ms: self.read_ms.load(Relaxed),
            hash_ms: self.hash_ms.load(Relaxed),
            write_ms: self.write_ms.load(Relaxed),
            ordered_ms: self.ordered_ms.load(Relaxed),
            bytes: self.read_bytes.load(Relaxed),
            retries: self.retries.load(Relaxed),
        };
        let observed = now.since(&window.counters);
        let active = self.active.load(Relaxed);
        let under_pressure = !busy.is_some_and(|busy| busy < 85.)
            || !free.is_some_and(|free| free >= MIN_FREE_BYTES);
        let write_stalled = observed.write_ms.saturating_mul(2) >= elapsed.as_millis() as u64;
        let local_ms = observed.hash_ms.saturating_add(observed.write_ms);
        let slow_read = active >= BASE
            && observed.bytes as f64 / elapsed.as_secs_f64() < 450. * 1024. * 1024.
            && (observed.read_ms > local_ms.saturating_mul(2) || observed.bytes == 0);
        let prior = self.limit();
        let limit = window.update(
            prior,
            slow_read,
            under_pressure || write_stalled || observed.retries > 0,
        );
        self.limit.store(limit, Relaxed);
        if limit != prior {
            self.changed.notify_waiters();
        }
        tracing::info!(
            active,
            limit_per_file = limit,
            read_ms = observed.read_ms,
            hash_ms = observed.hash_ms,
            write_ms = observed.write_ms,
            ordered_write_wait_ms = observed.ordered_ms,
            retries = observed.retries,
            bytes = observed.bytes,
            under_pressure,
            write_stalled,
            "model artifact transfer window"
        );
        window.since = Instant::now();
        window.cpu = current_cpu;
        window.counters = now;
    }
}

#[derive(Default)]
struct Counters {
    read_ms: u64,
    hash_ms: u64,
    write_ms: u64,
    ordered_ms: u64,
    bytes: u64,
    retries: u64,
}

impl Counters {
    fn since(&self, old: &Self) -> Self {
        Self {
            read_ms: self.read_ms - old.read_ms,
            hash_ms: self.hash_ms - old.hash_ms,
            write_ms: self.write_ms - old.write_ms,
            ordered_ms: self.ordered_ms - old.ordered_ms,
            bytes: self.bytes - old.bytes,
            retries: self.retries - old.retries,
        }
    }
}

pub(crate) struct RangeWindow {
    since: Instant,
    cpu: Option<(u64, u64)>,
    counters: Counters,
    slow_windows: u8,
}

impl RangeWindow {
    pub(crate) fn new() -> Self {
        Self {
            since: Instant::now(),
            cpu: None,
            counters: Counters::default(),
            slow_windows: 0,
        }
    }

    fn update(&mut self, current: usize, slow_read: bool, under_pressure: bool) -> usize {
        if under_pressure {
            self.slow_windows = 0;
            return BASE;
        }
        if !slow_read {
            self.slow_windows = 0;
            return current;
        }
        self.slow_windows += 1;
        if self.slow_windows < 2 {
            return current;
        }
        self.slow_windows = 0;
        (current + 4).min(MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sustained_slow_reads_raise_the_range_limit() {
        let mut window = RangeWindow::new();
        assert_eq!(window.update(BASE, true, false), BASE);
        assert_eq!(window.update(BASE, false, false), BASE);
        assert_eq!(window.update(BASE, true, false), BASE);
        assert_eq!(window.update(BASE, true, false), 12);
        assert_eq!(window.update(MAX, true, false), MAX);
        assert_eq!(window.update(MAX, true, false), MAX);
        assert_eq!(window.update(MAX, true, true), BASE);
    }
}
