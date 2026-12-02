use inferic_protocol::{EngineResources, checkpoints::Pressure};
use serde::Serialize;
use std::{collections::VecDeque, time::Duration};
use tokio::time::Instant;

use crate::request_timing::RequestTiming;

#[derive(Clone, Copy, Default, Serialize)]
pub(super) struct CheckpointWindow {
    pub(super) batches: u64,
    pub(super) batch_age_ms: u64,
    pub(super) upload_ms: u64,
    credit_wait_ms: u64,
    retries: u64,
    peak_buffer_bytes: u64,
}

impl CheckpointWindow {
    pub(super) fn observe(&mut self, previous: &mut Pressure, current: Pressure) {
        // Several worker tasks can report pressure. Older snapshots must not move
        // a cumulative counter backwards and cause the next report to count it twice.
        fn delta(old: &mut u64, new: u64) -> u64 {
            let change = new.saturating_sub(*old);
            *old = (*old).max(new);
            change
        }
        let latest = current.batches >= previous.batches
            && current.credit_wait_ms >= previous.credit_wait_ms
            && current.retries >= previous.retries
            && current.acknowledged_frames >= previous.acknowledged_frames;
        if latest {
            previous.buffered_bytes = current.buffered_bytes;
            previous.acknowledged_frames = current.acknowledged_frames;
        }
        self.batches += delta(&mut previous.batches, current.batches);
        self.batch_age_ms += delta(&mut previous.batch_age_ms, current.batch_age_ms);
        self.upload_ms += delta(&mut previous.upload_ms, current.upload_ms);
        self.credit_wait_ms += delta(&mut previous.credit_wait_ms, current.credit_wait_ms);
        self.retries += delta(&mut previous.retries, current.retries);
        self.peak_buffer_bytes = self.peak_buffer_bytes.max(current.high_water_bytes);
        previous.high_water_bytes = previous.high_water_bytes.max(current.high_water_bytes);
    }

    pub(super) fn add(&mut self, other: Self) {
        self.batches += other.batches;
        self.batch_age_ms += other.batch_age_ms;
        self.upload_ms += other.upload_ms;
        self.credit_wait_ms += other.credit_wait_ms;
        self.retries += other.retries;
        self.peak_buffer_bytes = self.peak_buffer_bytes.max(other.peak_buffer_bytes);
    }
}

#[derive(Clone, Copy, Default, Serialize)]
pub(super) struct EngineCounters {
    preemptions: Option<u64>,
    drafts: Option<u64>,
    draft_tokens: Option<u64>,
    accepted_tokens: Option<u64>,
    finish_stop: Option<u64>,
    finish_length: Option<u64>,
    finish_abort: Option<u64>,
}

impl EngineCounters {
    pub(super) fn delta(previous: EngineResources, current: EngineResources) -> Self {
        // Missing series and counters reset by an engine restart leave gaps.
        let delta = |old: Option<u64>, new: Option<u64>| {
            let (old, new) = old.zip(new)?;
            new.checked_sub(old)
        };
        Self {
            preemptions: delta(previous.preemptions, current.preemptions),
            drafts: delta(previous.drafts, current.drafts),
            draft_tokens: delta(previous.draft_tokens, current.draft_tokens),
            accepted_tokens: delta(previous.accepted_tokens, current.accepted_tokens),
            finish_stop: delta(previous.finish_stop, current.finish_stop),
            finish_length: delta(previous.finish_length, current.finish_length),
            finish_abort: delta(previous.finish_abort, current.finish_abort),
        }
    }

    pub(super) fn add(&mut self, other: Self) {
        fn add(total: &mut Option<u64>, value: Option<u64>) {
            if let Some(value) = value {
                *total = Some(total.unwrap_or_default() + value);
            }
        }
        add(&mut self.preemptions, other.preemptions);
        add(&mut self.drafts, other.drafts);
        add(&mut self.draft_tokens, other.draft_tokens);
        add(&mut self.accepted_tokens, other.accepted_tokens);
        add(&mut self.finish_stop, other.finish_stop);
        add(&mut self.finish_length, other.finish_length);
        add(&mut self.finish_abort, other.finish_abort);
    }
}

#[derive(Default)]
pub(super) struct RecentTimings(VecDeque<(Instant, RequestObservation)>);

struct RequestObservation {
    decode: Option<f64>,
    queue: Option<f64>,
    prefill: Option<f64>,
}

#[derive(Default, Serialize)]
pub(super) struct TimingWindow {
    pub(super) decode_p10: Option<f64>,
    pub(super) decode_p50: Option<f64>,
    queue_p95_ms: Option<f64>,
    prefill_p95_ms: Option<f64>,
}

impl RecentTimings {
    pub(super) fn record(&mut self, timing: &RequestTiming) {
        let valid = |value: &f64| value.is_finite() && *value >= 0.0;
        let observation = RequestObservation {
            decode: timing.decode_tokens_per_second.filter(valid),
            queue: timing.vllm_queue_ms.filter(valid),
            prefill: timing.vllm_prefill_ms.filter(valid),
        };
        if observation.decode.is_some()
            || observation.queue.is_some()
            || observation.prefill.is_some()
        {
            self.0.push_back((Instant::now(), observation));
        }
    }

    pub(super) fn prune(&mut self, end: Instant, window: Duration) {
        while self
            .0
            .front()
            .is_some_and(|(at, _)| end.duration_since(*at) >= window)
        {
            self.0.pop_front();
        }
    }

    pub(super) fn summarize(&self, end: Instant, window: Duration) -> TimingWindow {
        let mut decode = Vec::new();
        let mut queue = Vec::new();
        let mut prefill = Vec::new();
        for (_, observation) in self
            .0
            .iter()
            .rev()
            .skip_while(|(at, _)| *at > end)
            .take_while(|(at, _)| end.duration_since(*at) < window)
        {
            decode.extend(observation.decode);
            queue.extend(observation.queue);
            prefill.extend(observation.prefill);
        }
        fn rank(sorted: &[f64], percent: usize) -> Option<f64> {
            (!sorted.is_empty()).then(|| sorted[(sorted.len() * percent).div_ceil(100) - 1])
        }
        decode.sort_unstable_by(f64::total_cmp);
        queue.sort_unstable_by(f64::total_cmp);
        prefill.sort_unstable_by(f64::total_cmp);
        TimingWindow {
            decode_p10: rank(&decode, 10),
            decode_p50: rank(&decode, 50),
            queue_p95_ms: rank(&queue, 95),
            prefill_p95_ms: rank(&prefill, 95),
        }
    }
}
