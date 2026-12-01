use super::Store;
use anyhow::{Result, ensure};
use inferic_protocol::benchmark::{Event, Evidence, Mode, Status};
use rusqlite::{OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS benchmark_runs (
        position INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, worker_id TEXT NOT NULL,
        mode TEXT NOT NULL, status TEXT NOT NULL, started_ms INTEGER NOT NULL, ended_ms INTEGER,
        reason TEXT, last_ack INTEGER NOT NULL DEFAULT 0, rejected INTEGER NOT NULL DEFAULT 0,
        offer TEXT, instance_id TEXT, hardware TEXT, coverage TEXT
    );
    CREATE TABLE IF NOT EXISTS benchmark_events (
        cursor INTEGER PRIMARY KEY, run_id TEXT NOT NULL REFERENCES benchmark_runs(id),
        sequence INTEGER, kind TEXT NOT NULL, payload TEXT NOT NULL, UNIQUE(run_id, sequence)
    );
    CREATE INDEX IF NOT EXISTS benchmark_event_order ON benchmark_events(run_id, cursor);
    CREATE INDEX IF NOT EXISTS benchmark_event_kind ON benchmark_events(run_id, kind, cursor);
";

const FIELDS: &str = "position, id,worker_id,mode,status,started_ms,ended_ms,reason,
    last_ack,rejected,offer,instance_id,hardware,coverage";

#[derive(Clone, Serialize)]
pub struct Run {
    position: i64,
    pub id: String,
    worker_id: String,
    mode: String,
    pub status: String,
    started_ms: i64,
    ended_ms: Option<i64>,
    reason: Option<String>,
    last_ack: i64,
    rejected: i64,
    offer: Option<Value>,
    instance_id: Option<String>,
    hardware: Option<Value>,
    coverage: Option<Value>,
}

#[derive(Serialize)]
pub struct Record {
    pub cursor: i64,
    #[serde(flatten)]
    pub event: Value,
}

fn decode(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<Value>> {
    row.get::<_, Option<String>>(index)?
        .map(|text| {
            serde_json::from_str(&text).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    index,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        })
        .transpose()
}

fn read_run(row: &Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        position: row.get(0)?,
        id: row.get(1)?,
        worker_id: row.get(2)?,
        mode: row.get(3)?,
        status: row.get(4)?,
        started_ms: row.get(5)?,
        ended_ms: row.get(6)?,
        reason: row.get(7)?,
        last_ack: row.get(8)?,
        rejected: row.get(9)?,
        offer: decode(row, 10)?,
        instance_id: row.get(11)?,
        hardware: decode(row, 12)?,
        coverage: decode(row, 13)?,
    })
}

pub fn utc_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl Store {
    pub fn benchmark_create(&self, id: Uuid, worker: Uuid, mode: Mode) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO benchmark_runs(id,worker_id,mode,status,started_ms,offer,instance_id)
             VALUES (?1,?2,?3,'running',?4,(SELECT offer FROM spot_workers WHERE id=?2),
                    (SELECT instance_id FROM spot_workers WHERE id=?2))",
            params![
                id.to_string(),
                worker.to_string(),
                match mode {
                    Mode::Simple => "simple",
                    Mode::Deep => "deep",
                },
                utc_ms()
            ],
        )?;
        Ok(())
    }

    pub fn benchmark_interrupt(&self, id: Uuid, reason: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE benchmark_runs SET status='interrupted', reason=?, ended_ms=?
             WHERE id=? AND ended_ms IS NULL",
            params![reason, utc_ms(), id.to_string()],
        )?;
        Ok(())
    }

    pub fn benchmark_cancelling(&self, id: Uuid) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE benchmark_runs SET status='cancelling' WHERE id=? AND status='running'",
            [id.to_string()],
        )?;
        Ok(())
    }

    pub fn benchmark_reject(&self, id: Uuid) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        let now = utc_ms();
        let (count, started) = tx.query_row(
            "UPDATE benchmark_runs SET rejected=rejected+1 WHERE id=? RETURNING rejected,started_ms",
            [&id], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        tx.execute(
            "INSERT INTO benchmark_events(run_id,kind,payload) VALUES (?,'rejection',?)",
            params![
                id,
                json!({"kind":"rejection","phase":"reservation","utc_ms":now,
                "offset_ms": (now-started).max(0), "clock":"gateway_wall_clock",
                "data":{"total":count}})
                .to_string()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Returns the highest contiguous committed worker sequence, including duplicates.
    pub fn benchmark_append(&self, run: Uuid, worker: Uuid, event: &Event) -> Result<u64> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let run = run.to_string();
        let (ack, ended): (i64, Option<i64>) = tx.query_row(
            "SELECT last_ack,ended_ms FROM benchmark_runs WHERE id=? AND worker_id=?",
            params![run, worker.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let sequence = i64::try_from(event.sequence)?;
        ensure!(sequence > 0, "invalid benchmark event sequence");
        if sequence <= ack {
            return Ok(ack as u64);
        }
        ensure!(ended.is_none(), "benchmark run already ended");
        if sequence != ack + 1 {
            return Ok(ack as u64);
        }
        let body = serde_json::to_value(event)?;
        let kind = body["kind"].as_str().unwrap_or_default();
        tx.execute(
            "INSERT INTO benchmark_events(run_id,sequence,kind,payload) VALUES (?,?,?,?)",
            params![run, sequence, kind, body.to_string()],
        )?;
        tx.execute(
            "UPDATE benchmark_runs SET last_ack=? WHERE id=?",
            params![sequence, run],
        )?;
        match &event.evidence {
            Evidence::Hardware(hardware) => {
                tx.execute(
                    "UPDATE benchmark_runs SET hardware=? WHERE id=?",
                    params![hardware.to_string(), run],
                )?;
            }
            Evidence::Plan(coverage) => {
                tx.execute(
                    "UPDATE benchmark_runs SET coverage=? WHERE id=?",
                    params![coverage.to_string(), run],
                )?;
            }
            Evidence::Terminal(terminal) => {
                let status = if !terminal.restored && terminal.status != Status::Interrupted {
                    Status::Failed
                } else {
                    terminal.status
                };
                tx.execute(
                    "UPDATE benchmark_runs SET status=?, ended_ms=?, reason=? WHERE id=?",
                    params![status.as_str(), utc_ms(), terminal.reason, run],
                )?;
            }
            _ => {}
        }
        tx.commit()?;
        Ok(event.sequence)
    }

    pub fn benchmark_runs(&self, before: Option<i64>) -> Result<Value> {
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(&format!(
            "SELECT {FIELDS} FROM benchmark_runs WHERE position<? ORDER BY position DESC LIMIT 21"
        ))?;
        let mut runs = query
            .query_map([before.unwrap_or(i64::MAX)], read_run)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_before = if runs.len() > 20 {
            runs.pop();
            runs.last().map(|run| run.position)
        } else {
            None
        };
        Ok(json!({"runs":runs,"next_before":next_before}))
    }

    pub fn benchmark_run(&self, id: Uuid) -> Result<Option<Run>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row(
                &format!("SELECT {FIELDS} FROM benchmark_runs WHERE id=?"),
                [id.to_string()],
                read_run,
            )
            .optional()?)
    }

    pub fn benchmark_snapshot(&self, id: Uuid) -> Result<Option<(Run, i64)>> {
        let db = self.0.lock().unwrap();
        let run = db
            .query_row(
                &format!("SELECT {FIELDS} FROM benchmark_runs WHERE id=?"),
                [id.to_string()],
                read_run,
            )
            .optional()?;
        let Some(run) = run else { return Ok(None) };
        let cursor = db.query_row(
            "SELECT coalesce(max(cursor),0) FROM benchmark_events WHERE run_id=?",
            [id.to_string()],
            |row| row.get(0),
        )?;
        Ok(Some((run, cursor)))
    }

    pub fn benchmark_ranking_records(&self, id: Uuid, through: i64) -> Result<Vec<Record>> {
        let db = self.0.lock().unwrap();
        let mut query = db.prepare("SELECT cursor,payload FROM benchmark_events
             WHERE run_id=? AND cursor<=? AND kind IN ('transition','scenario','dropped','terminal') ORDER BY cursor")?;
        Ok(query
            .query_map(params![id.to_string(), through], read_record)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn benchmark_records(
        &self,
        id: Uuid,
        after: i64,
        limit: u32,
        kind: Option<&str>,
    ) -> Result<Vec<Record>> {
        self.benchmark_records_through(id, after, i64::MAX, limit, kind)
    }

    pub fn benchmark_records_through(
        &self,
        id: Uuid,
        after: i64,
        through: i64,
        limit: u32,
        kind: Option<&str>,
    ) -> Result<Vec<Record>> {
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(
            "SELECT cursor,payload FROM benchmark_events
             WHERE run_id=? AND cursor>? AND cursor<=? AND (? IS NULL OR kind=?) ORDER BY cursor LIMIT ?",
        )?;
        Ok(query
            .query_map(
                params![id.to_string(), after, through, kind, kind, limit],
                read_record,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

fn read_record(row: &Row<'_>) -> rusqlite::Result<Record> {
    Ok(Record {
        cursor: row.get(0)?,
        event: decode(row, 1)?.unwrap_or(Value::Null),
    })
}
