use super::{LaunchWait, Metrics, TimelineEntry, TimelineKind as Kind};
use crate::{request_timing::RequestTiming, store::checkpoints::Measurement};
use anyhow::Result;
use inferic_protocol::{PhaseStatus, WorkerPhase, checkpoints::Decision};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Lane {
    Gateway,
    WorkerStartup,
    Inference,
    Recovery,
}

#[derive(Serialize)]
pub(super) struct Stage {
    id: String,
    lane: Lane,
    label: String,
    start_ms: i64,
    end_ms: i64,
    duration_ms: f64,
    outcome: String,
    worker: Option<String>,
    attempt: Option<u32>,
    approximate: bool,
    #[serde(skip_serializing_if = "Metrics::is_empty")]
    metrics: Metrics,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<Decision>,
}

impl Stage {
    fn new(id: String, lane: Lane, label: impl Into<String>, start_ms: i64) -> Self {
        Self {
            id,
            lane,
            label: label.into(),
            start_ms,
            end_ms: start_ms,
            duration_ms: 0.0,
            outcome: "completed".into(),
            worker: None,
            attempt: None,
            approximate: false,
            metrics: Metrics::default(),
            decision: None,
        }
    }

    fn finish(&mut self, end: i64, outcome: &str) {
        self.end_ms = end.max(self.start_ms);
        self.duration_ms = (self.end_ms - self.start_ms) as f64;
        self.outcome = outcome.into();
    }

    fn event(index: usize, entry: &TimelineEntry, lane: Lane, label: &str) -> Self {
        let mut stage = Self::new(format!("event-{index}"), lane, label, entry.at_ms);
        stage.worker = entry.event.worker.map(|worker| worker.to_string());
        stage.attempt = entry.event.attempt;
        stage.metrics = entry.event.metrics;
        stage.decision = entry.event.decision;
        stage
    }
}

#[derive(Default)]
pub(super) struct TimelineStages {
    stages: Vec<Stage>,
    open: BTreeMap<(Option<u32>, String), Stage>,
    // The attempt end and its last model token can be recorded in either order.
    attempts: BTreeMap<u32, (i64, String)>,
    active_attempt: Option<u32>,
    handoffs: Vec<Stage>,
    handoff: Option<Stage>,
}

impl TimelineStages {
    pub(super) fn build(
        db: &Connection,
        request: &str,
        entries: &[TimelineEntry],
        launches: &[LaunchWait],
        checkpoints: &[Measurement],
        now: i64,
    ) -> Result<Vec<Stage>> {
        let mut timeline = Self::default();
        let mut events: Vec<_> = entries.iter().enumerate().collect();
        // Intake evidence is recorded after the row is admitted.
        events.sort_by_key(|(index, entry)| {
            (
                entry.at_ms,
                match entry.event.kind {
                    Kind::Intake => 0,
                    Kind::BodyRead => 1,
                    Kind::Admitted => 2,
                    _ => 3,
                },
                *index,
            )
        });
        let terminal = events
            .iter()
            .find(|(_, entry)| entry.event.kind == Kind::Terminal);
        for (index, entry) in events.iter().copied() {
            timeline.event(index, entry);
        }
        let end = terminal.map_or(now, |(_, entry)| entry.at_ms);
        let outcome = terminal.map_or("running", |(_, entry)| code(entry, "ended"));
        timeline.finish_handoff(end, outcome);
        for (_, mut stage) in std::mem::take(&mut timeline.open) {
            let (end, outcome) = stage
                .attempt
                .and_then(|attempt| timeline.attempts.get(&attempt))
                .map_or((end, outcome), |(end, outcome)| (*end, outcome.as_str()));
            stage.finish(end, outcome);
            timeline.stages.push(stage);
        }
        for stage in &mut timeline.stages {
            if stage.label == "Generation"
                && let Some((_, outcome)) = stage
                    .attempt
                    .and_then(|number| timeline.attempts.get(&number))
            {
                stage.outcome.clone_from(outcome);
            }
        }
        let mut phase_query = db.prepare_cached(
            "SELECT sequence,started_at_ms,body FROM spot_worker_phases
             WHERE worker_id=?1 AND started_at_ms<=?2 ORDER BY sequence",
        )?;
        for (index, launch) in launches.iter().enumerate() {
            let mut stage = Stage::new(
                format!("launch-{index}"),
                Lane::WorkerStartup,
                "Worker launch",
                launch.start_ms,
            );
            stage.attempt = launch.attempt;
            stage.worker = Some(launch.worker.clone());
            let live = terminal.is_none() && launch.outcome == "waiting" && launch.end_ms == now;
            stage.finish(
                launch.end_ms,
                if live {
                    "running"
                } else if launch.outcome == "waiting" {
                    "wait_ended"
                } else {
                    launch.outcome
                },
            );
            timeline
                .stages
                .extend(worker_phases(&mut phase_query, &stage, live, |key| {
                    !key.contains('/')
                        && !matches!(key, "serve" | "release" | "drain" | "gpu_export")
                        && !key.starts_with("benchmark")
                        && !key.starts_with("recovery_engine")
                })?);
            timeline.stages.push(stage);
        }
        for window in &timeline.handoffs {
            let live = terminal.is_none() && window.end_ms == now;
            timeline
                .stages
                .extend(worker_phases(&mut phase_query, window, live, |key| {
                    matches!(key, "drain" | "gpu_export") || key.starts_with("recovery_engine")
                })?);
        }
        timeline.stages.append(&mut timeline.handoffs);
        // Import phases carry the request ID and, on current workers, the attempt.
        for (index, entry) in events.iter().copied().filter(|(_, entry)| {
            matches!(
                entry.event.kind,
                Kind::Dispatched | Kind::Retried | Kind::Replaced
            )
        }) {
            let mut window = Stage::event(index, entry, Lane::Recovery, "");
            let attempt_end = window
                .attempt
                .and_then(|number| timeline.attempts.get(&number));
            let (attempt_end, live) =
                attempt_end.map_or((end, terminal.is_none()), |(at, _)| (*at, false));
            window.finish(attempt_end, "");
            let legacy_key = format!("gpu_import/{request}");
            let key = format!("{legacy_key}/{}", window.attempt.unwrap_or_default());
            timeline
                .stages
                .extend(worker_phases(&mut phase_query, &window, live, |phase| {
                    phase == key || phase == legacy_key
                })?);
        }
        for sample in checkpoints {
            if let Some(recovery) = sample.recovery
                && let Some(decision) = recovery.decision
                && let Some((index, dispatch)) = events.iter().copied().find(|(_, entry)| {
                    entry.event.attempt == Some(sample.attempt)
                        && matches!(entry.event.kind, Kind::Retried | Kind::Replaced)
                })
                && !timeline
                    .stages
                    .iter()
                    .any(|stage| stage.attempt == Some(sample.attempt) && stage.decision.is_some())
            {
                let mut stage = Stage::event(index, dispatch, Lane::Recovery, "Recovery decision");
                stage.id.push_str("-decision");
                stage.approximate = true;
                stage.decision = Some(decision);
                timeline.stages.push(stage);
            }
        }
        if !entries.iter().any(|entry| entry.event.kind == Kind::Intake)
            && let Some((index, terminal)) = terminal
        {
            timeline.historical(db, request, entries, *index, terminal)?;
        }
        timeline
            .stages
            .sort_by_key(|stage| (stage.start_ms, stage.end_ms));
        Ok(timeline.stages)
    }

    fn historical(
        &mut self,
        db: &Connection,
        request: &str,
        entries: &[TimelineEntry],
        index: usize,
        terminal: &TimelineEntry,
    ) -> Result<()> {
        let timing: Option<String> = db
            .query_row(
                "SELECT numeric_json FROM request_telemetry WHERE id=?",
                [request],
                |row| row.get(0),
            )
            .optional()?;
        let Some(timing) =
            timing.and_then(|timing| serde_json::from_str::<RequestTiming>(&timing).ok())
        else {
            return Ok(());
        };
        let Some((terminal_ms, first_ms)) = timing.terminal_ms.zip(timing.first_model_token_ms)
        else {
            return Ok(());
        };
        let before_terminal = |elapsed: u64| {
            terminal.at_ms.saturating_sub(
                i64::try_from(terminal_ms.saturating_sub(elapsed)).unwrap_or(i64::MAX),
            )
        };
        let mut dispatches = entries.iter().filter(|entry| {
            matches!(
                entry.event.kind,
                Kind::Dispatched | Kind::Retried | Kind::Replaced
            )
        });
        let only_attempt = dispatches.next().filter(|_| dispatches.next().is_none());
        let mark = |key: &str, label: &str, at| {
            let mut stage = Stage::new(
                format!("historic-{index}-{key}"),
                Lane::Inference,
                label,
                at,
            );
            stage.approximate = true;
            if let Some(attempt) = only_attempt {
                stage.attempt = attempt.event.attempt;
                stage.worker = attempt.event.worker.map(|worker| worker.to_string());
            }
            stage
        };
        let first = before_terminal(first_ms);
        self.stages.push(mark("token", "First model token", first));
        self.engine_stages(
            mark("engine", "", first),
            timing.vllm_queue_ms,
            timing.vllm_prefill_ms,
        );
        if only_attempt.is_some()
            && let Some(tail) = timing.last_token_to_completion_ms
            && let Ok(tail) = i64::try_from(tail)
        {
            let mut generation = mark("generation", "Generation", first);
            generation.finish(terminal.at_ms.saturating_sub(tail), code(terminal, "ended"));
            generation.metrics.output_tokens = Some(timing.output_tokens);
            self.stages.push(generation);
        }
        Ok(())
    }

    fn engine_stages(&mut self, evidence: Stage, queue: Option<f64>, prefill: Option<f64>) {
        let mut anchor = evidence.start_ms;
        for (suffix, label, duration) in [
            ("prefill", "vLLM prefill", prefill),
            ("queue", "vLLM queue", queue),
        ] {
            let Some(duration) = duration.filter(|ms| (0.0..=86_400_000.0).contains(ms)) else {
                continue;
            };
            let start = anchor.saturating_sub(duration.round() as i64);
            let mut stage = Stage::new(
                format!("{}-{suffix}", evidence.id),
                Lane::Inference,
                label,
                start,
            );
            stage.end_ms = anchor;
            stage.duration_ms = duration;
            stage.approximate = true;
            stage.worker.clone_from(&evidence.worker);
            stage.attempt = evidence.attempt;
            self.stages.push(stage);
            anchor = start;
        }
    }

    fn start(&mut self, key: &str, stage: Stage) {
        self.open
            .entry((stage.attempt, key.into()))
            .or_insert(stage);
    }

    fn end(&mut self, attempt: Option<u32>, key: &str, at: i64, outcome: &str) -> Option<Stage> {
        let mut stage = self.open.remove(&(attempt, key.into()))?;
        stage.finish(at, outcome);
        Some(stage)
    }

    fn close(&mut self, attempt: Option<u32>, key: &str, at: i64, outcome: &str) {
        if let Some(stage) = self.end(attempt, key, at, outcome) {
            self.stages.push(stage);
        }
    }

    fn infer_receipt(&mut self, attempt: Option<u32>, at: i64) {
        if let Some(mut transfer) = self.end(attempt, "receipt", at, "response_received") {
            transfer.approximate = true;
            self.stages.push(transfer);
        }
    }

    fn finish_handoff(&mut self, at: i64, outcome: &str) {
        if let Some(mut handoff) = self.handoff.take() {
            handoff.finish(at, outcome);
            self.handoffs.push(handoff);
        }
    }

    fn event(&mut self, index: usize, entry: &TimelineEntry) {
        let event = &entry.event;
        let number = event.attempt;
        let at = entry.at_ms;
        let stage = |lane, label| Stage::event(index, entry, lane, label);
        match event.kind {
            Kind::Intake => self.start("body", stage(Lane::Gateway, "Read request body")),
            Kind::BodyRead => {
                self.close(None, "body", at, "completed");
                self.start("admission", stage(Lane::Gateway, "Admit request"));
            }
            Kind::Admitted => {
                self.close(None, "admission", at, "admitted");
                self.stages.push(stage(Lane::Gateway, "Request admitted"));
            }
            Kind::WaitingForWorker => {
                if let Some(previous) = self
                    .open
                    .keys()
                    .find(|(_, key)| key == "capacity")
                    .map(|(number, _)| *number)
                {
                    self.close(previous, "capacity", at, "worker_changed");
                }
                self.start("worker", stage(Lane::Gateway, "Wait for a worker"));
            }
            Kind::WorkerAvailable => {
                self.active_attempt = number;
                if let Some(mut wait) = self.end(None, "worker", at, "ready") {
                    wait.worker = event.worker.map(|worker| worker.to_string());
                    wait.attempt = number;
                    self.stages.push(wait);
                }
                self.start("capacity", stage(Lane::Gateway, "Wait for worker capacity"));
            }
            Kind::DispatchStarted => {
                self.close(number, "capacity", at, "available");
                let (lane, label) = if event.code.as_deref() == Some("replay") {
                    (Lane::Recovery, "Dispatch request and transfer replay")
                } else {
                    (Lane::Gateway, "Dispatch request")
                };
                self.start("dispatch", stage(lane, label));
            }
            Kind::DispatchInterrupted | Kind::DispatchUnavailable => {
                self.close(number, "capacity", at, "worker_unavailable");
                self.close(number, "dispatch", at, code(entry, "interrupted"));
                self.stages
                    .push(stage(Lane::Gateway, "Dispatch interrupted"));
            }
            Kind::Dispatched | Kind::Retried | Kind::Replaced => {
                if let Some(mut wait) = self.end(None, "worker", at, "ready") {
                    wait.worker = event.worker.map(|worker| worker.to_string());
                    wait.attempt = number;
                    self.stages.push(wait);
                }
                self.active_attempt = number;
                if let Some(dispatched) = self.end(number, "dispatch", at, "dispatched") {
                    let mut transfer = stage(dispatched.lane, "Transfer request to worker");
                    self.stages.push(dispatched);
                    transfer.id.push_str("-transfer");
                    self.start("receipt", transfer);
                }
                self.stages.push(stage(Lane::Gateway, "Request dispatched"));
                self.finish_handoff(at, "worker_ready");
            }
            Kind::RequestReceived => self.close(number, "receipt", at, "received"),
            Kind::EngineRequested => {
                self.close(number, "receipt", at, "received");
                self.start("engine", stage(Lane::Inference, "vLLM queue and prefill"))
            }
            Kind::RecoveryDecision => self.stages.push(stage(Lane::Recovery, "Recovery decision")),
            Kind::FirstModelToken => {
                self.infer_receipt(number, at);
                let engine = self.end(number, "engine", at, "first_token");
                self.engine_stages(
                    stage(Lane::Inference, ""),
                    event.metrics.queue_ms,
                    event.metrics.prefill_ms,
                );
                if let Some(engine) = engine
                    && (event.metrics.prefill_ms.is_none() || event.metrics.queue_ms.is_none())
                {
                    self.stages.push(engine);
                }
                self.stages
                    .push(stage(Lane::Inference, "First model token"));
                let mut generation = stage(Lane::Inference, "Generation");
                generation.id.push_str("-generation");
                self.start("generation", generation);
            }
            Kind::GenerationEnded => {
                if let Some(mut generation) = self.end(number, "generation", at, "ended") {
                    generation.metrics = Metrics {
                        output_tokens: event.metrics.output_tokens,
                        ..Default::default()
                    };
                    self.stages.push(generation);
                }
            }
            Kind::FirstClientOutput => self
                .stages
                .push(stage(Lane::Gateway, "First client output")),
            Kind::FirstUsefulOutput => self
                .stages
                .push(stage(Lane::Gateway, "First useful output")),
            Kind::DeliveryStarted => {
                self.infer_receipt(number, at);
                self.close(number, "engine", at, "response_received");
                self.start(
                    "delivery",
                    stage(Lane::Gateway, "Deliver terminal response"),
                );
            }
            Kind::Delivered => {
                if let Some(mut delivery) = self.end(number, "delivery", at, "delivered") {
                    delivery.metrics = event.metrics;
                    self.stages.push(delivery);
                }
                if event.code.as_deref() == Some("json_response") {
                    self.stages
                        .push(stage(Lane::Gateway, "First client output"));
                }
                if let Some(number) = number {
                    self.attempts
                        .entry(number)
                        .or_insert((at, "completed".into()));
                }
            }
            Kind::Terminal => {
                let outcome = code(entry, "ended");
                if let Some(number) = self.active_attempt {
                    let (_, status) = self.attempts.entry(number).or_insert((at, outcome.into()));
                    if status == "completed" {
                        *status = outcome.into();
                    }
                }
                let mut terminal = stage(Lane::Gateway, "Request ended");
                terminal.outcome = outcome.into();
                self.stages.push(terminal);
                self.finish_handoff(at, outcome);
            }
            Kind::Recovering | Kind::AttemptFailed => {
                let outcome = code(entry, "interrupted");
                if let Some(number) = number {
                    self.attempts.entry(number).or_insert((at, outcome.into()));
                }
                let mut failed = stage(
                    Lane::Recovery,
                    if event.kind == Kind::Recovering {
                        "Recovery started"
                    } else {
                        "Attempt failed"
                    },
                );
                failed.outcome = outcome.into();
                self.stages.push(failed);
                if event.kind == Kind::Recovering {
                    let mut handoff = stage(Lane::Recovery, "Worker handoff");
                    handoff.id.push_str("-handoff");
                    self.handoff.get_or_insert(handoff);
                }
            }
            Kind::WaitStarted => {
                let reason = code(entry, "wait");
                if reason == "engine_recovery" {
                    if let Some(number) = number {
                        self.attempts.entry(number).or_insert((at, reason.into()));
                    }
                    self.handoff
                        .get_or_insert_with(|| stage(Lane::Recovery, "Engine restart"));
                }
                // A restart ends on the next attempt, so pair it through the handoff above.
                if reason != "engine_recovery" {
                    self.start(reason, stage(Lane::Recovery, wait_label(reason)));
                }
            }
            Kind::WaitEnded => self.close(number, code(entry, "wait"), at, "completed"),
            Kind::Recovered => self.stages.push(stage(Lane::Recovery, "Output resumed")),
            Kind::InputSaved => self
                .stages
                .push(stage(Lane::Recovery, "Input checkpoint saved")),
            Kind::CheckpointSaved => self
                .stages
                .push(stage(Lane::Recovery, "Output checkpoint saved")),
            Kind::GpuCheckpointSaved => self
                .stages
                .push(stage(Lane::Recovery, "GPU checkpoint saved")),
            Kind::ReplayMemoryExhausted => self
                .stages
                .push(stage(Lane::Recovery, "Replay memory exhausted")),
        }
    }
}

fn code<'a>(entry: &'a TimelineEntry, fallback: &'a str) -> &'a str {
    entry.event.code.as_deref().unwrap_or(fallback)
}

fn wait_label(reason: &str) -> &'static str {
    match reason {
        "worker_reconnect" => "Reconnect to worker",
        "checkpoint_credits" => "Wait for checkpoint buffer credits",
        "checkpoint_upload" => "Upload checkpoint",
        "checkpoint_acknowledgement" => "Wait for checkpoint acknowledgement",
        _ => "Worker wait",
    }
}

fn worker_phases(
    query: &mut rusqlite::Statement<'_>,
    window: &Stage,
    live: bool,
    include: impl Fn(&str) -> bool,
) -> Result<Vec<Stage>> {
    let mut stages = Vec::new();
    let mut rows = query.query(params![window.worker, window.end_ms])?;
    while let Some(row) = rows.next()? {
        let sequence: i64 = row.get(0)?;
        let start: i64 = row.get(1)?;
        let Ok(phase) = serde_json::from_str::<WorkerPhase>(&row.get::<_, String>(2)?) else {
            continue;
        };
        if !include(&phase.key) {
            continue;
        }
        let measured_end =
            start.saturating_add(i64::try_from(phase.elapsed_ms).unwrap_or(i64::MAX));
        let running = phase.status == PhaseStatus::Running;
        let end = if running { window.end_ms } else { measured_end };
        if end < window.start_ms {
            continue;
        }
        let mut stage = Stage::new(
            format!("{}-phase-{sequence}", window.id),
            window.lane,
            phase.title,
            start.max(window.start_ms),
        );
        stage.worker.clone_from(&window.worker);
        stage.attempt = window.attempt;
        stage.approximate = phase.measured_start_ms.is_none();
        let outcome = match phase.status {
            PhaseStatus::Running if live => "running",
            PhaseStatus::Running => "wait_ended",
            _ if end > window.end_ms => "wait_ended",
            PhaseStatus::Done => "completed",
            PhaseStatus::Failed => "failed",
            PhaseStatus::Interrupted => "interrupted",
            PhaseStatus::Skipped if phase.key.starts_with("gpu_import/") => {
                "fell_back_to_recomputation"
            }
            PhaseStatus::Skipped => "skipped",
        };
        stage.finish(end.min(window.end_ms), outcome);
        if let Some(transfer) = phase.transfer {
            stage.metrics = Metrics {
                bytes: Some(transfer.bytes),
                total_bytes: Some(transfer.total_bytes),
                files: Some(transfer.files),
                total_files: Some(transfer.total_files),
                ..Default::default()
            };
        }
        stages.push(stage);
    }
    Ok(stages)
}
