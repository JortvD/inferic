use super::Store;
use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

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

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TimelineKind {
    Admitted,
    WaitingForWorker,
    DispatchUnavailable,
    Dispatched,
    Retried,
    Replaced,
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
}

impl TimelineEvent {
    pub(crate) fn new(kind: TimelineKind) -> Self {
        Self {
            kind,
            worker: None,
            attempt: None,
            code: None,
        }
    }

    pub(crate) fn attempt(mut self, worker: Uuid, attempt: u32) -> Self {
        self.worker = Some(worker);
        self.attempt = Some(attempt);
        self
    }

    pub(crate) fn code(mut self, code: &'static str) -> Self {
        self.code = Some(code.into());
        self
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
}

#[derive(Serialize)]
pub(crate) struct RequestTimeline {
    entries: Vec<TimelineEntry>,
    launches: Vec<LaunchWait>,
    checkpoints: Vec<super::checkpoints::Measurement>,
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
        let db = self.0.lock().unwrap();
        if let Err(error) = insert(&db, &id.to_string(), utc_ms(), event) {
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
        while let Some(row) = rows.next()? {
            let at_ms = row.get(0)?;
            let event: TimelineEvent = serde_json::from_str(&row.get::<_, String>(1)?)?;
            match event.kind {
                TimelineKind::WaitingForWorker => {
                    waiting.get_or_insert(at_ms);
                }
                TimelineKind::Dispatched
                | TimelineKind::Retried
                | TimelineKind::Replaced
                | TimelineKind::Terminal => {
                    if let Some(start_ms) = waiting.take() {
                        launches.extend(launch_waits(&db, start_ms, at_ms)?);
                    }
                }
                _ => {}
            }
            entries.push(TimelineEntry { at_ms, event });
        }
        if let Some(start_ms) = waiting {
            launches.extend(launch_waits(&db, start_ms, utc_ms())?);
        }
        let checkpoints = super::checkpoints::for_request(&db, &id)?;
        Ok(Some(RequestTimeline {
            entries,
            launches,
            checkpoints,
        }))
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

fn launch_waits(db: &Connection, start: i64, end: i64) -> Result<Vec<LaunchWait>> {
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
    fn only_overlapping_unready_launches_appear_in_the_wait_window() {
        let dir = TestDir::new();
        let db_path = dir.0.join("timeline.sqlite");
        let store = Store::open(&db_path).unwrap();
        let id = Uuid::new_v4();
        let key = store
            .create_api_key("timeline", None, false, None)
            .unwrap()
            .unwrap();
        assert!(store.admit_request(id, &key.id.to_string()).unwrap());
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
                    db.execute(
                        "INSERT INTO spot_worker_phases(worker_id,key,started_at_ms,body)
                         VALUES (?1,?2,?3,'{}')",
                        params![name, key, at],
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

        drop(store);
        let reopened = Store::open(&db_path).unwrap();
        let timeline = reopened.request_timeline(id, None).unwrap().unwrap();
        assert_eq!(
            timeline.entries.last().unwrap().event.code.as_deref(),
            Some("gateway_restarted")
        );
    }
}
