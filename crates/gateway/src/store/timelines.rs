use super::Store;
use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[path = "timeline_stages.rs"]
mod stages;
use stages::{Stage, TimelineStages};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS request_timeline (
        sequence INTEGER PRIMARY KEY,
        request_id TEXT NOT NULL REFERENCES request_timings(id) ON DELETE CASCADE,
        at_ms INTEGER NOT NULL,
        event TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS request_timeline_order
        ON request_timeline(request_id, sequence);
    CREATE INDEX IF NOT EXISTS request_timeline_recovered_at
        ON request_timeline(at_ms) WHERE json_extract(event,'$.kind')='recovered';
";

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TimelineKind {
    Admitted,
    Intake,
    BodyRead,
    WorkerAvailable,
    DispatchStarted,
    DispatchInterrupted,
    RequestReceived,
    EngineRequested,
    RecoveryDecision,
    FirstModelToken,
    GenerationEnded,
    DeliveryStarted,
    Delivered,
    WaitingForWorker,
    DispatchUnavailable,
    Dispatched,
    Retried,
    Replaced,
    FirstClientOutput,
    FirstUsefulOutput,
    InputSaved,
    CheckpointSaved,
    GpuCheckpointSaved,
    ReplayMemoryExhausted,
    AttemptFailed,
    Recovering,
    WaitStarted,
    WaitEnded,
    Recovered,
    Terminal,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct TimelineEvent {
    pub(crate) kind: TimelineKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) worker: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) attempt: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(default, skip_serializing_if = "Metrics::is_empty")]
    pub(crate) metrics: Metrics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) decision: Option<inferic_protocol::checkpoints::Decision>,
}

impl TimelineEvent {
    pub(crate) fn new(kind: TimelineKind) -> Self {
        Self {
            kind,
            worker: None,
            attempt: None,
            code: None,
            metrics: Metrics::default(),
            decision: None,
        }
    }

    pub(crate) fn attempt(mut self, worker: Uuid, attempt: u32) -> Self {
        self.worker = Some(worker);
        self.attempt = Some(attempt);
        self
    }

    pub(crate) fn metrics(mut self, metrics: Metrics) -> Self {
        self.metrics = metrics;
        self
    }

    pub(crate) fn code(mut self, code: &'static str) -> Self {
        self.code = Some(code.into());
        self
    }
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
pub(crate) struct Metrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prompt_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cached_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) queue_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prefill_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) files: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) total_files: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) replay_frames: Option<u64>,
}

impl Metrics {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Serialize)]
pub(crate) struct TimelineEntry {
    at_ms: i64,
    #[serde(flatten)]
    event: TimelineEvent,
}

#[derive(Serialize)]
pub(crate) struct LaunchWait {
    worker: String,
    start_ms: i64,
    end_ms: i64,
    outcome: &'static str,
    attempt: Option<u32>,
}

#[derive(Serialize)]
pub(crate) struct RequestTimeline {
    entries: Vec<TimelineEntry>,
    launches: Vec<LaunchWait>,
    checkpoints: Vec<super::checkpoints::Measurement>,
    stages: Vec<Stage>,
}

pub(super) fn insert(db: &Connection, id: &str, at_ms: i64, event: TimelineEvent) -> Result<()> {
    db.execute(
        "INSERT INTO request_timeline(request_id, at_ms, event) VALUES (?, ?, ?)",
        params![id, at_ms, serde_json::to_string(&event)?],
    )?;
    Ok(())
}

pub(super) fn close_interrupted(db: &Connection) -> Result<()> {
    let event = TimelineEvent::new(TimelineKind::Terminal).code("gateway_restarted");
    db.execute(
        "INSERT INTO request_timeline(request_id, at_ms, event)
         SELECT id, ?, ? FROM request_timings WHERE outcome IS NULL",
        params![utc_ms(), serde_json::to_string(&event)?],
    )?;
    Ok(())
}

pub(crate) fn response_id(id: Uuid) -> String {
    format!("resp_{}", id.simple())
}

pub(crate) fn parse_response_id(id: &str) -> Option<Uuid> {
    let id = id.strip_prefix("resp_")?;
    if id.len() != 32
        || !id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Uuid::try_parse(id).ok()
}

impl Store {
    pub(crate) fn record_timeline(&self, id: Uuid, event: TimelineEvent) {
        self.record_timeline_at(id, tokio::time::Instant::now(), event);
    }

    pub(crate) fn record_timeline_at(
        &self,
        id: Uuid,
        at: tokio::time::Instant,
        event: TimelineEvent,
    ) {
        let age = tokio::time::Instant::now().saturating_duration_since(at);
        let at_ms = utc_ms().saturating_sub(age.as_millis() as i64);
        let db = self.0.lock().unwrap();
        if let Err(error) = insert(&db, &id.to_string(), at_ms, event) {
            tracing::warn!(request = %id, %error, "could not record request timeline event");
        }
    }

    pub(crate) fn request_timeline(
        &self,
        id: Uuid,
        owner: Option<&str>,
    ) -> Result<Option<RequestTimeline>> {
        let db = self.0.lock().unwrap();
        let id = id.to_string();
        let allowed: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM request_timings r
              LEFT JOIN api_keys k ON k.id=r.api_key_id
              WHERE r.id=?1 AND (?2 IS NULL OR k.owner=?2))",
            params![id, owner],
            |row| row.get(0),
        )?;
        if !allowed {
            return Ok(None);
        }
        let mut query = db.prepare(
            "SELECT at_ms, event FROM request_timeline WHERE request_id=? ORDER BY sequence",
        )?;
        let mut rows = query.query([&id])?;
        let mut entries = Vec::new();
        let mut launches = Vec::new();
        let mut waiting = None;
        let now = utc_ms();
        while let Some(row) = rows.next()? {
            let at_ms = row.get(0)?;
            let event: TimelineEvent = serde_json::from_str(&row.get::<_, String>(1)?)?;
            match event.kind {
                TimelineKind::WaitingForWorker => {
                    waiting.get_or_insert(at_ms);
                }
                TimelineKind::WorkerAvailable
                | TimelineKind::Dispatched
                | TimelineKind::Retried
                | TimelineKind::Replaced
                | TimelineKind::Terminal => {
                    if let Some(start_ms) = waiting.take() {
                        launches.extend(launch_waits(&db, start_ms, at_ms, event.attempt)?);
                    }
                }
                _ => {}
            }
            entries.push(TimelineEntry { at_ms, event });
        }
        if let Some(start_ms) = waiting {
            launches.extend(launch_waits(&db, start_ms, now, None)?);
        }
        order_intake(&mut entries);
        let checkpoints = super::checkpoints::for_request(&db, &id)?;
        let stages = TimelineStages::build(&db, &id, &entries, &launches, &checkpoints, now)?;
        Ok(Some(RequestTimeline {
            entries,
            launches,
            checkpoints,
            stages,
        }))
    }
}

fn order_intake(entries: &mut [TimelineEntry]) {
    let position = |kind| entries.iter().position(|entry| entry.event.kind == kind);
    if let (Some(ingress), Some(body), Some(admission)) = (
        position(TimelineKind::Intake),
        position(TimelineKind::BodyRead),
        position(TimelineKind::Admitted),
    ) {
        // Earlier gateways recorded each timestamp against a separate clock
        // sample after admission. Restore the causal order for those rows.
        entries[body].at_ms = entries[body].at_ms.min(entries[admission].at_ms);
        entries[ingress].at_ms = entries[ingress].at_ms.min(entries[body].at_ms);
    }
}

pub(super) const LAUNCH_WINDOWS: &str =
    "SELECT w.id, allocate.started_at_ms AS began, serve.started_at_ms AS ready,
            coalesce(release.started_at_ms, drain.started_at_ms, w.ended_at * 1000) AS stopped,
            w.sequence
     FROM spot_workers w
     JOIN spot_worker_phases allocate ON allocate.worker_id=w.id AND allocate.key='allocate'
     LEFT JOIN spot_worker_phases serve ON serve.worker_id=w.id AND serve.key='serve'
     LEFT JOIN spot_worker_phases release ON release.worker_id=w.id AND release.key='release'
     LEFT JOIN spot_worker_phases drain ON drain.worker_id=w.id AND drain.key='drain'";

fn launch_waits(
    db: &Connection,
    start: i64,
    end: i64,
    attempt: Option<u32>,
) -> Result<Vec<LaunchWait>> {
    let mut query = db.prepare(&format!(
        "WITH launches AS ({LAUNCH_WINDOWS})
         SELECT id, began, ready, stopped FROM launches
         WHERE began <= ?2 AND coalesce(ready, stopped, ?2) >= ?1
         ORDER BY began, sequence"
    ))?;
    Ok(query
        .query_map(params![start, end], |row| {
            let began: i64 = row.get(1)?;
            let ready: Option<i64> = row.get(2)?;
            let stopped: Option<i64> = row.get(3)?;
            let outcome = if ready.is_some_and(|at| at <= end) {
                "ready"
            } else if stopped.is_some_and(|at| at <= end) {
                "ended_before_ready"
            } else {
                "waiting"
            };
            Ok(LaunchWait {
                worker: row.get(0)?,
                start_ms: began.max(start),
                end_ms: ready.or(stopped).unwrap_or(end).min(end).max(start),
                outcome,
                attempt,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn utc_ms() -> i64 {
    super::benchmarks::utc_ms()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::TestDir;

    #[test]
    fn body_read_and_admission_close_in_order_for_live_and_existing_requests() {
        let dir = TestDir::new();
        let store = Store::open(&dir.0.join("intake.sqlite")).unwrap();
        let key = store.seed_api_key("timeline-intake-fixture", None).unwrap();
        let key = key.to_string();
        let recent = Uuid::new_v4();
        let now = tokio::time::Instant::now();
        let ingress = now - std::time::Duration::from_millis(100);
        assert!(
            store
                .admit_request(recent, &key, Some((ingress, now)))
                .unwrap()
        );

        let existing = Uuid::new_v4();
        assert!(store.admit_request(existing, &key, None).unwrap());
        {
            let db = store.0.lock().unwrap();
            let admitted_ms: i64 = db
                .query_row(
                    "SELECT at_ms FROM request_timeline WHERE request_id=?",
                    [existing.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            for (at_ms, kind) in [
                (admitted_ms + 1, TimelineKind::Intake),
                (admitted_ms - 1, TimelineKind::BodyRead),
            ] {
                insert(&db, &existing.to_string(), at_ms, TimelineEvent::new(kind)).unwrap();
            }
        }

        for request in [recent, existing] {
            let timeline = store.request_timeline(request, None).unwrap().unwrap();
            let stages = serde_json::to_value(timeline.stages).unwrap();
            let stage = |label| {
                stages
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|stage| stage["label"] == label)
                    .unwrap()
            };
            let body = stage("Read request body");
            let admission = stage("Admit request");
            assert_eq!(body["outcome"], "completed");
            assert_eq!(admission["outcome"], "admitted");
            assert_eq!(body["end_ms"], admission["start_ms"]);
            assert_eq!(admission["end_ms"], stage("Request admitted")["start_ms"]);
            if request == recent {
                assert_eq!(body["duration_ms"], 100.0);
            }
        }
    }

    #[test]
    fn only_overlapping_unready_launches_appear_in_the_wait_window() {
        let dir = TestDir::new();
        let db_path = dir.0.join("timeline.sqlite");
        let store = Store::open(&db_path).unwrap();
        let id = Uuid::new_v4();
        let key = store
            .create_api_key("timeline", None, false, None)
            .unwrap()
            .unwrap();
        assert!(store.admit_request(id, &key.id.to_string(), None).unwrap());
        {
            let db = store.0.lock().unwrap();
            for (name, start, phase, end) in [
                ("previous", 10, "serve", 20),
                ("failed", 30, "release", 50),
                ("ready", 65, "serve", 80),
                ("later", 110, "serve", 130),
            ] {
                db.execute(
                    "INSERT INTO spot_workers(id, offer, model, revision, state, started_at)
                     VALUES (?1, '{}', 'm', 'r', 'ready', 0)",
                    [name],
                )
                .unwrap();
                for (key, at) in [("allocate", start), (phase, end)] {
                    let update = inferic_protocol::WorkerPhase {
                        key: key.into(),
                        title: "Allocate spot GPU".into(),
                        status: inferic_protocol::PhaseStatus::Done,
                        elapsed_ms: (end - at) as u64,
                        measured_start_ms: Some(at as u64),
                        detail: Some("private worker log".into()),
                        transfer: None,
                    };
                    db.execute(
                        "INSERT INTO spot_worker_phases(worker_id,key,started_at_ms,body)
                         VALUES (?1,?2,?3,?4)",
                        params![name, key, at, serde_json::to_string(&update).unwrap()],
                    )
                    .unwrap();
                }
            }
            insert(
                &db,
                &id.to_string(),
                40,
                TimelineEvent::new(TimelineKind::WaitingForWorker),
            )
            .unwrap();
            insert(
                &db,
                &id.to_string(),
                85,
                TimelineEvent::new(TimelineKind::Dispatched),
            )
            .unwrap();
        }
        let timeline = store.request_timeline(id, None).unwrap().unwrap();
        assert_eq!(timeline.launches.len(), 2);
        assert_eq!(timeline.launches[0].worker, "failed");
        assert_eq!(timeline.launches[0].start_ms, 40);
        assert_eq!(timeline.launches[0].end_ms, 50);
        assert_eq!(timeline.launches[1].outcome, "ready");

        let json = serde_json::to_value(timeline).unwrap();
        let phases: Vec<_> = json["stages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|stage| stage["label"] == "Allocate spot GPU")
            .collect();
        assert_eq!(phases.len(), 2);
        assert_eq!(phases[0]["duration_ms"], 10.0);
        assert_eq!(phases[0]["start_ms"], 40);
        assert_eq!(phases[0]["approximate"], false);
        assert!(!json.to_string().contains("private worker log"));

        drop(store);
        let reopened = Store::open(&db_path).unwrap();
        let timeline = reopened.request_timeline(id, None).unwrap().unwrap();
        assert_eq!(
            timeline.entries.last().unwrap().event.code.as_deref(),
            Some("gateway_restarted")
        );
    }

    #[test]
    fn live_capacity_and_failed_gpu_import_have_attempt_specific_stages() {
        let dir = TestDir::new();
        let store = Store::open(&dir.0.join("stages.sqlite")).unwrap();
        let request = Uuid::new_v4();
        let worker = Uuid::new_v4();
        store.begin(request).unwrap();
        let record = |at, kind| {
            insert(
                &store.0.lock().unwrap(),
                &request.to_string(),
                at,
                TimelineEvent::new(kind).attempt(worker, 2),
            )
            .unwrap();
        };
        record(40, TimelineKind::WorkerAvailable);
        let live =
            serde_json::to_value(store.request_timeline(request, None).unwrap().unwrap()).unwrap();
        assert!(
            live["stages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|stage| stage["label"] == "Wait for worker capacity"
                    && stage["outcome"] == "running"
                    && stage["attempt"] == 2)
        );
        record(100, TimelineKind::DispatchStarted);
        record(120, TimelineKind::Replaced);
        record(125, TimelineKind::RequestReceived);
        let phase = inferic_protocol::WorkerPhase {
            key: format!("gpu_import/{request}/2"),
            title: "Restore GPU checkpoint".into(),
            status: inferic_protocol::PhaseStatus::Skipped,
            elapsed_ms: 60,
            measured_start_ms: Some(130),
            detail: Some("private failure detail".into()),
            transfer: None,
        };
        let db = store.0.lock().unwrap();
        db.execute(
            "INSERT INTO spot_workers(id, offer, model, revision, state, started_at)
             VALUES (?1, '{}', 'm', 'r', 'ready', 0)",
            [worker.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO spot_worker_phases(worker_id,key,started_at_ms,body) VALUES (?1,?2,130,?3)",
            params![worker.to_string(), phase.key, serde_json::to_string(&phase).unwrap()],
        ).unwrap();
        drop(db);
        record(200, TimelineKind::EngineRequested);
        insert(
            &store.0.lock().unwrap(),
            &request.to_string(),
            270,
            TimelineEvent::new(TimelineKind::FirstModelToken)
                .attempt(worker, 2)
                .metrics(Metrics {
                    queue_ms: Some(10.25),
                    prefill_ms: Some(45.75),
                    ..Default::default()
                }),
        )
        .unwrap();
        record(280, TimelineKind::FirstClientOutput);
        record(300, TimelineKind::GenerationEnded);
        insert(
            &store.0.lock().unwrap(),
            &request.to_string(),
            350,
            TimelineEvent::new(TimelineKind::Terminal).code("client_cancelled"),
        )
        .unwrap();

        let timeline =
            serde_json::to_value(store.request_timeline(request, None).unwrap().unwrap()).unwrap();
        let stages = timeline["stages"].as_array().unwrap();
        let stage_ids: std::collections::HashSet<_> = stages
            .iter()
            .map(|stage| stage["id"].as_str().unwrap())
            .collect();
        assert_eq!(stage_ids.len(), stages.len());
        let stage = |label| stages.iter().find(|stage| stage["label"] == label).unwrap();
        assert_eq!(stage("Wait for worker capacity")["duration_ms"], 60.0);
        assert_eq!(stage("Transfer request to worker")["duration_ms"], 5.0);
        assert_eq!(
            stage("Restore GPU checkpoint")["outcome"],
            "fell_back_to_recomputation"
        );
        assert_eq!(stage("Restore GPU checkpoint")["duration_ms"], 60.0);
        assert_eq!(stage("vLLM queue")["duration_ms"], 10.25);
        assert_eq!(stage("vLLM prefill")["approximate"], true);
        assert_eq!(stage("First model token")["start_ms"], 270);
        assert_eq!(stage("First client output")["start_ms"], 280);
        assert_eq!(stage("Generation")["outcome"], "client_cancelled");
        assert!(!timeline.to_string().contains("private failure detail"));
    }

    #[test]
    fn historical_telemetry_places_measured_durations_approximately() {
        let dir = TestDir::new();
        let store = Store::open(&dir.0.join("historical.sqlite")).unwrap();
        let key = store
            .create_api_key("fixture", None, false, None)
            .unwrap()
            .unwrap();
        let request = Uuid::new_v4();
        let worker = Uuid::new_v4();
        store
            .admit_request(request, &key.id.to_string(), None)
            .unwrap();
        store.record_timeline(
            request,
            TimelineEvent::new(TimelineKind::Dispatched).attempt(worker, 1),
        );
        let mut timing = crate::request_timing::RequestTiming::default();
        timing.first_model_token_ms = Some(25);
        timing.terminal_ms = Some(150);
        timing.vllm_prefill_ms = Some(8.75);
        timing.last_token_to_completion_ms = Some(10);
        timing.output_tokens = 20;
        store
            .end_with_timing(request, "Completed", 20, Some(&timing))
            .unwrap();
        let timeline =
            serde_json::to_value(store.request_timeline(request, None).unwrap().unwrap()).unwrap();
        let stages = timeline["stages"].as_array().unwrap();
        let stage = |label| stages.iter().find(|stage| stage["label"] == label).unwrap();
        assert_eq!(stage("vLLM prefill")["duration_ms"], 8.75);
        assert_eq!(stage("vLLM prefill")["approximate"], true);
        assert_eq!(stage("Generation")["duration_ms"], 115.0);
        assert_eq!(stage("Generation")["metrics"]["output_tokens"], 20);
        assert_eq!(stage("Generation")["worker"], worker.to_string());
    }
}
