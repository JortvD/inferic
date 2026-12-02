use super::{Store, benchmarks::utc_ms, decrypt, encrypt};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS webhook_destination (
        id TEXT PRIMARY KEY, config TEXT NOT NULL, enabled INTEGER NOT NULL,
        events TEXT NOT NULL, last_result TEXT, last_attempt_ms INTEGER
    );
    CREATE TABLE IF NOT EXISTS webhook_delivery (
        destination TEXT NOT NULL, event TEXT NOT NULL, body TEXT NOT NULL,
        created_ms INTEGER NOT NULL, due_ms INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(destination, event)
    );
    CREATE INDEX IF NOT EXISTS webhook_delivery_due ON webhook_delivery(due_ms);
    CREATE INDEX IF NOT EXISTS webhook_delivery_by_destination ON webhook_delivery(destination,due_ms);
    CREATE TABLE IF NOT EXISTS webhook_once (key TEXT PRIMARY KEY, created_ms INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS webhook_incident (
        kind TEXT PRIMARY KEY, id TEXT NOT NULL, healthy_windows INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS inference_health_window (
        start_ms INTEGER PRIMARY KEY, eligible INTEGER NOT NULL, failed INTEGER NOT NULL
    );
";

pub(crate) const DELIVERY_WINDOW_MS: i64 = 86_400_000;
pub(super) const HEALTH_WINDOW_MS: i64 = 300_000;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Event {
    DailyBudgetWarning,
    DailyBudgetReached,
    MonthlyBudgetWarning,
    MonthlyBudgetReached,
    InferenceUnblocked,
    SpendingLimitsChanged,
    SpendEstimateDegraded,
    SpendEstimateRestored,
    WorkerReady,
    WorkerStopped,
    SpotInterruption,
    ProvisioningFailed,
    WorkerLost,
    WorkerShutdownFailed,
    WorkerUnavailable,
    WorkerCapacityRestored,
    CheckpointSaveFailed,
    CheckpointRestoreFailed,
    InferenceErrorsElevated,
    InferenceErrorsRecovered,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DestinationInput {
    pub name: String,
    pub url: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_events")]
    pub events: Vec<Event>,
}

fn default_enabled() -> bool {
    true
}

fn default_events() -> Vec<Event> {
    vec![Event::DailyBudgetReached, Event::MonthlyBudgetReached]
}

#[derive(Deserialize, Serialize)]
struct Config {
    name: String,
    url: String,
    secret: String,
}

#[derive(Serialize)]
pub(crate) struct Destination {
    id: String,
    #[serde(flatten)]
    input: DestinationInput,
    last_result: Option<String>,
    last_attempt_ms: Option<i64>,
}

pub(crate) struct Delivery {
    pub destination: String,
    pub event: String,
    pub body: String,
    pub created_ms: i64,
    pub attempts: u32,
    pub url: String,
    pub secret: String,
}

pub(super) fn emit(db: &Connection, event: Event, data: Value, now: i64) -> Result<()> {
    let kind = serde_json::to_value(event)?;
    let subscribers: usize = db.query_row(
        "SELECT count(*) FROM webhook_destination d WHERE d.enabled=1 AND ? IN (SELECT value FROM json_each(d.events))",
        [kind.as_str()],
        |row| row.get::<_, u32>(0),
    )? as usize;
    if subscribers == 0 {
        return Ok(());
    }
    let id = Uuid::new_v4().to_string();
    let body = json!({
        "version": 1,
        "id": id,
        "type": kind,
        "timestamp": jiff::Timestamp::from_millisecond(now)?.to_string(),
        "data": data,
    })
    .to_string();
    let added = db.execute(
        "INSERT INTO webhook_delivery(destination,event,body,created_ms,due_ms)
         SELECT d.id,?2,?3,?4,?4 FROM webhook_destination d
         WHERE d.enabled=1 AND ?1 IN (SELECT value FROM json_each(d.events))
         AND (SELECT count(*) FROM webhook_delivery q WHERE q.destination=d.id) < 128",
        params![kind.as_str(), id, body, now],
    )?;
    if added < subscribers {
        tracing::warn!(event = ?kind, dropped = subscribers - added, "webhook queue is full");
    }
    Ok(())
}

pub(super) fn once(db: &Connection, key: &str, event: Event, data: Value, now: i64) -> Result<()> {
    if db.execute(
        "INSERT OR IGNORE INTO webhook_once VALUES (?,?)",
        params![key, now],
    )? > 0
    {
        emit(db, event, data, now)?;
    }
    Ok(())
}

pub(super) fn incident(
    db: &Connection,
    kind: &str,
    open: bool,
    event: Event,
    mut data: Value,
    now: i64,
) -> Result<()> {
    let id = if open {
        let id = Uuid::new_v4().to_string();
        (db.execute(
            "INSERT OR IGNORE INTO webhook_incident(kind,id) VALUES (?,?)",
            params![kind, id],
        )? > 0)
            .then_some(id)
    } else {
        db.query_row(
            "DELETE FROM webhook_incident WHERE kind=? RETURNING id",
            [kind],
            |row| row.get(0),
        )
        .optional()?
    };
    if let Some(id) = id {
        data["incident_id"] = json!(id);
        emit(db, event, data, now)?;
    }
    Ok(())
}

impl Store {
    pub(crate) fn capacity_unavailable(
        &self,
        reason: &str,
        provisioning: bool,
        worker: Option<Uuid>,
    ) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        incident(
            &tx,
            "capacity",
            true,
            Event::WorkerUnavailable,
            json!({"reason": reason, "worker_id": worker}),
            utc_ms(),
        )?;
        if provisioning {
            incident(
                &tx,
                "provisioning",
                true,
                Event::ProvisioningFailed,
                json!({"reason": reason, "worker_id": worker}),
                utc_ms(),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn webhook_destinations(&self, key: &[u8; 32]) -> Result<Vec<Destination>> {
        let db = self.0.lock().unwrap();
        let mut stmt = db.prepare("SELECT id,config,enabled,events,last_result,last_attempt_ms FROM webhook_destination ORDER BY rowid")?;
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get(2)?,
                row.get::<_, String>(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })?
        .map(|row| {
            let (id, encrypted, enabled, events, last_result, last_attempt_ms) = row?;
            let config: Config = decrypt(key, &encrypted)?;
            Ok(Destination {
                id,
                input: DestinationInput {
                    name: config.name,
                    url: config.url,
                    enabled,
                    events: serde_json::from_str(&events)?,
                },
                last_result,
                last_attempt_ms,
            })
        })
        .collect()
    }

    pub(crate) fn save_webhook(
        &self,
        key: &[u8; 32],
        id: Uuid,
        input: DestinationInput,
        create_secret: Option<String>,
    ) -> Result<bool> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let previous: Option<String> = tx
            .query_row(
                "SELECT config FROM webhook_destination WHERE id=?",
                [id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let id = id.to_string();
        let events = serde_json::to_string(&input.events)?;
        if let Some(secret) = create_secret {
            let count: u32 =
                tx.query_row("SELECT count(*) FROM webhook_destination", [], |row| {
                    row.get(0)
                })?;
            if count >= 32 {
                return Ok(false);
            }
            let config = Config {
                name: input.name,
                url: input.url,
                secret,
            };
            tx.execute(
                "INSERT INTO webhook_destination(id,config,enabled,events) VALUES (?,?,?,?)",
                params![id, encrypt(key, &config)?, input.enabled, events],
            )?;
        } else {
            let Some(previous) = previous else {
                return Ok(false);
            };
            let mut config: Config = decrypt(key, &previous)?;
            let changed_url = config.url != input.url;
            config.url = input.url;
            config.name = input.name;
            tx.execute(
                "UPDATE webhook_destination SET config=?,enabled=?,events=?,
                last_result=CASE WHEN ?4 THEN NULL ELSE last_result END,
                last_attempt_ms=CASE WHEN ?4 THEN NULL ELSE last_attempt_ms END WHERE id=?5",
                params![
                    encrypt(key, &config)?,
                    input.enabled,
                    events,
                    changed_url,
                    id
                ],
            )?;
            if changed_url || !input.enabled {
                tx.execute("DELETE FROM webhook_delivery WHERE destination=?", [&id])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn rotate_webhook(&self, key: &[u8; 32], id: Uuid, secret: String) -> Result<bool> {
        let db = self.0.lock().unwrap();
        let id = id.to_string();
        let current: Option<String> = db
            .query_row(
                "SELECT config FROM webhook_destination WHERE id=?",
                [&id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            return Ok(false);
        };
        let mut config: Config = decrypt(key, &current)?;
        config.secret = secret;
        db.execute(
            "UPDATE webhook_destination SET config=? WHERE id=?",
            params![encrypt(key, &config)?, id],
        )?;
        Ok(true)
    }

    pub(crate) fn delete_webhook(&self, id: Uuid) -> Result<bool> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        tx.execute("DELETE FROM webhook_delivery WHERE destination=?", [&id])?;
        let deleted = tx.execute("DELETE FROM webhook_destination WHERE id=?", [&id])? > 0;
        tx.commit()?;
        Ok(deleted)
    }

    pub(crate) fn due_webhooks(
        &self,
        key: &[u8; 32],
        now: i64,
        busy: &std::collections::HashSet<String>,
        available: usize,
    ) -> Result<Vec<Delivery>> {
        let mut connection = self.0.lock().unwrap();
        let db = connection.transaction()?;
        let running = serde_json::to_string(busy)?;
        let mut expire = db.prepare(
            "DELETE FROM webhook_delivery WHERE created_ms<=? AND destination NOT IN (SELECT value FROM json_each(?))
             RETURNING destination",
        )?;
        let expired = expire
            .query_map(params![now - DELIVERY_WINDOW_MS, running], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(expire);
        if !expired.is_empty() {
            tracing::warn!(expired = expired.len(), "webhook deliveries expired");
            db.execute(
                "UPDATE webhook_destination SET last_result='Delivery expired',last_attempt_ms=?1
                 WHERE id IN (SELECT value FROM json_each(?2))",
                params![now, serde_json::to_string(&expired)?],
            )?;
        }
        db.commit()?;
        let mut stmt = connection.prepare(
            "SELECT q.destination,q.event,q.body,q.created_ms,q.attempts,d.config
             FROM webhook_delivery q JOIN webhook_destination d ON d.id=q.destination
             WHERE q.due_ms<=?1 AND q.created_ms>?2 AND d.enabled=1 AND q.rowid=(
                 SELECT q2.rowid FROM webhook_delivery q2 WHERE q2.destination=q.destination AND q2.due_ms<=?1 AND q2.created_ms>?2
                 ORDER BY q2.due_ms,q2.rowid LIMIT 1
             ) AND q.destination NOT IN (SELECT value FROM json_each(?3))
             ORDER BY q.due_ms,q.rowid LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![now, now - DELIVERY_WINDOW_MS, running, available as i64],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )?;
        let mut deliveries = Vec::new();
        for row in rows {
            let (destination, event, body, created_ms, attempts, encrypted) = row?;
            match decrypt::<Config>(key, &encrypted) {
                Ok(config) => deliveries.push(Delivery {
                    destination,
                    event,
                    body,
                    created_ms,
                    attempts,
                    url: config.url,
                    secret: config.secret,
                }),
                Err(_) => tracing::error!(destination, "could not decrypt webhook destination"),
            }
        }
        Ok(deliveries)
    }

    pub(crate) fn finish_webhook(
        &self,
        delivery: &Delivery,
        now: i64,
        retry_at: Option<i64>,
        result: &str,
    ) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let updated = if let Some(at) = retry_at {
            ensure!(
                at < delivery.created_ms + DELIVERY_WINDOW_MS,
                "webhook retry exceeds delivery window"
            );
            tx.execute("UPDATE webhook_delivery SET due_ms=?,attempts=attempts+1 WHERE destination=? AND event=?", params![at,delivery.destination,delivery.event])?
        } else {
            tx.execute(
                "DELETE FROM webhook_delivery WHERE destination=? AND event=?",
                params![delivery.destination, delivery.event],
            )?
        };
        if updated > 0 {
            tx.execute(
                "UPDATE webhook_destination SET last_result=?,last_attempt_ms=? WHERE id=?",
                params![result, now, delivery.destination],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn evaluate_inference_health(&self, now: i64) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let current = now.div_euclid(HEALTH_WINDOW_MS) * HEALTH_WINDOW_MS;
        let mut stmt = tx.prepare(
            "SELECT start_ms,eligible,failed FROM inference_health_window WHERE start_ms<? ORDER BY start_ms",
        )?;
        let windows = stmt
            .query_map([current], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        for (start, eligible, failed) in windows {
            let data = json!({"window_started_ms":start,"requests":eligible,"failed":failed});
            if eligible >= 20 && failed * 5 >= eligible {
                incident(
                    &tx,
                    "inference_health",
                    true,
                    Event::InferenceErrorsElevated,
                    data.clone(),
                    now,
                )?;
            }
            let healthy = eligible >= 20 && failed * 10 < eligible;
            // A gap (including a restart or an empty window) breaks the consecutive run.
            let previous: Option<i64> = tx
                .query_row(
                    "SELECT CAST(value AS INTEGER) FROM settings WHERE key='inference_health_last_window'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            if healthy {
                tx.execute(
                    "UPDATE webhook_incident SET healthy_windows=CASE WHEN ? THEN healthy_windows+1 ELSE 1 END WHERE kind='inference_health'",
                    [previous == Some(start - HEALTH_WINDOW_MS)],
                )?;
                let recovered = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM webhook_incident WHERE kind='inference_health' AND healthy_windows>=2)",
                    [], |row| row.get::<_,bool>(0),
                )?;
                if recovered {
                    incident(
                        &tx,
                        "inference_health",
                        false,
                        Event::InferenceErrorsRecovered,
                        data,
                        now,
                    )?;
                }
            } else {
                tx.execute(
                    "UPDATE webhook_incident SET healthy_windows=0 WHERE kind='inference_health'",
                    [],
                )?;
            }
            tx.execute("INSERT INTO settings VALUES ('inference_health_last_window',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [start.to_string()])?;
        }
        tx.execute(
            "DELETE FROM inference_health_window WHERE start_ms<?",
            [current],
        )?;
        tx.execute(
            "DELETE FROM webhook_once WHERE created_ms<?",
            [now - 90 * DELIVERY_WINDOW_MS],
        )?;
        tx.commit()?;
        Ok(())
    }
}

pub(super) fn capacity_restored(db: &Connection, worker: &str, now: i64) -> Result<()> {
    incident(
        db,
        "capacity",
        false,
        Event::WorkerCapacityRestored,
        json!({"worker_id": worker}),
        now,
    )?;
    db.execute("DELETE FROM webhook_incident WHERE kind='provisioning'", [])?;
    Ok(())
}

pub(super) fn inference_outcome(db: &Connection, failed: bool, now: i64) -> Result<()> {
    let start = now.div_euclid(HEALTH_WINDOW_MS) * HEALTH_WINDOW_MS;
    db.execute(
        "INSERT INTO inference_health_window VALUES (?,1,?) ON CONFLICT(start_ms)
         DO UPDATE SET eligible=eligible+1,failed=failed+excluded.failed",
        params![start, failed],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::TestDir;
    use std::collections::HashSet;

    fn destination(store: &Store, id: Uuid, event: Vec<Event>) {
        assert!(
            store
                .save_webhook(
                    &[0; 32],
                    id,
                    DestinationInput {
                        name: "fixture".into(),
                        url: "https://example.com/events".into(),
                        enabled: true,
                        events: event,
                    },
                    Some("secret".into())
                )
                .unwrap()
        );
    }

    #[test]
    fn subscriptions_fan_out_and_retries_survive_restart_with_the_same_body() {
        let dir = TestDir::new();
        let path = dir.0.join("webhooks.sqlite");
        let store = Store::open(&path).unwrap();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        destination(&store, first, vec![Event::WorkerReady]);
        destination(
            &store,
            second,
            vec![Event::WorkerReady, Event::WorkerStopped],
        );
        destination(&store, Uuid::new_v4(), vec![Event::MonthlyBudgetWarning]);
        let now = utc_ms();
        let queue = |store: &Store, now| {
            store
                .due_webhooks(&[0; 32], now, &HashSet::new(), 8)
                .unwrap()
        };
        {
            let db = store.0.lock().unwrap();
            once(
                &db,
                "ready",
                Event::WorkerReady,
                json!({"worker_id":"fixture"}),
                now,
            )
            .unwrap();
            once(
                &db,
                "ready",
                Event::WorkerReady,
                json!({"worker_id":"fixture"}),
                now,
            )
            .unwrap();
        }
        let deliveries = queue(&store, now);
        assert_eq!(deliveries.len(), 2);
        let delivery = deliveries
            .iter()
            .find(|job| job.destination == first.to_string())
            .unwrap();
        assert!(
            deliveries
                .iter()
                .all(|job| job.event == delivery.event && job.body == delivery.body)
        );
        store
            .finish_webhook(delivery, now, Some(now + 10_000), "HTTP 503")
            .unwrap();
        assert_eq!(queue(&store, now).len(), 1);
        drop(store);

        let store = Store::open(&path).unwrap();
        let deliveries = queue(&store, now + 10_000);
        let retry = deliveries
            .iter()
            .find(|job| job.destination == first.to_string())
            .unwrap();
        assert_eq!(
            (retry.attempts, &retry.event, &retry.body),
            (1, &delivery.event, &delivery.body)
        );
        store
            .save_webhook(
                &[0; 32],
                second,
                DestinationInput {
                    name: "fixture".into(),
                    url: "https://example.org/replacement".into(),
                    enabled: true,
                    events: vec![Event::WorkerReady],
                },
                None,
            )
            .unwrap();
        assert_eq!(queue(&store, now + 10_000).len(), 1);
        assert!(queue(&store, now + DELIVERY_WINDOW_MS).is_empty());
        let serialized =
            serde_json::to_string(&store.webhook_destinations(&[0; 32]).unwrap()).unwrap();
        assert!(!serialized.contains("\"secret\""));
        assert!(serialized.contains("Delivery expired"));
    }

    #[test]
    fn request_health_requires_two_consecutive_eligible_recovery_windows() {
        let dir = TestDir::new();
        let store = Store::open(&dir.0.join("health.sqlite")).unwrap();
        destination(
            &store,
            Uuid::new_v4(),
            vec![
                Event::InferenceErrorsElevated,
                Event::InferenceErrorsRecovered,
            ],
        );
        let now = utc_ms().div_euclid(HEALTH_WINDOW_MS) * HEALTH_WINDOW_MS;
        {
            let db = store.0.lock().unwrap();
            for (window, total, failures) in
                [(0, 20, 4), (1, 20, 1), (3, 19, 0), (4, 20, 0), (5, 20, 0)]
            {
                for request in 0..total {
                    inference_outcome(&db, request < failures, now + window * HEALTH_WINDOW_MS)
                        .unwrap();
                }
            }
        }
        store
            .evaluate_inference_health(now + 5 * HEALTH_WINDOW_MS)
            .unwrap();
        assert_eq!(
            store
                .0
                .lock()
                .unwrap()
                .query_row("SELECT count(*) FROM webhook_delivery", [], |row| row
                    .get::<_, u32>(0))
                .unwrap(),
            1
        );
        store
            .evaluate_inference_health(now + 6 * HEALTH_WINDOW_MS)
            .unwrap();
        let db = store.0.lock().unwrap();
        let mut stmt = db.prepare("SELECT json_extract(body,'$.type'), json_extract(body,'$.data.incident_id') FROM webhook_delivery ORDER BY rowid").unwrap();
        let events = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(events[0].0, "inference_errors_elevated");
        assert_eq!(events[1].0, "inference_errors_recovered");
        assert_eq!(events[0].1, events[1].1);
    }
}
