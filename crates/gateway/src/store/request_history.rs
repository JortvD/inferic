use super::{RequestPage, RequestTiming, Store, timelines};
use anyhow::Result;
use rusqlite::named_params;
use serde::Deserialize;
use uuid::Uuid;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Running,
    Completed,
    Incomplete,
    Failed,
    Cancelled,
    BudgetBlocked,
    GatewayRestarted,
}

impl Status {
    fn value(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Completed => "Completed",
            Self::Incomplete => "Incomplete",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
            Self::BudgetBlocked => "Budget blocked",
            Self::GatewayRestarted => "Gateway restarted",
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Trigger {
    Yes,
    No,
    Unknown,
}

impl Trigger {
    fn value(self) -> i32 {
        match self {
            Self::Yes => 1,
            Self::No => 0,
            Self::Unknown => -1,
        }
    }
}

pub(crate) const DEFAULT_PAGE_SIZE: u32 = 10;
pub(crate) const MAX_PAGE_SIZE: u32 = 100;

#[derive(Default)]
pub(crate) struct Filters {
    pub id: Option<Uuid>,
    pub started_from: Option<i64>,
    pub started_until: Option<i64>,
    pub status: Option<Status>,
    pub key: Option<Uuid>,
    pub recovered: Option<bool>,
    pub worker: Option<Uuid>,
    pub trigger: Option<Trigger>,
    pub waited_for_launch: Option<bool>,
    pub min_first_output_ms: Option<u32>,
    pub min_worker_wait_ms: Option<u32>,
    pub min_attempts: Option<u32>,
}

impl Store {
    #[cfg(test)]
    pub(crate) fn timings(
        &self,
        page: u32,
        snapshot: Option<i64>,
        owner: Option<&str>,
    ) -> Result<RequestPage> {
        self.find_timings(page, DEFAULT_PAGE_SIZE, snapshot, owner, Filters::default())
    }

    pub(crate) fn find_timings(
        &self,
        page: u32,
        page_size: u32,
        snapshot: Option<i64>,
        owner: Option<&str>,
        filters: Filters,
    ) -> Result<RequestPage> {
        let db = self.0.lock().unwrap();
        let scope =
            "(:owner IS NULL OR r.api_key_id IN (SELECT id FROM api_keys WHERE owner=:owner))";
        let newest: i64 = db.query_row(
            &format!("SELECT coalesce(max(r.rowid), 0) FROM request_timings r WHERE {scope}"),
            named_params! { ":owner": owner },
            |row| row.get(0),
        )?;
        let snapshot = snapshot.unwrap_or(newest).clamp(0, newest);
        let matching = format!(
            "WITH launches AS ({})
             SELECT r.id, r.started, r.first_output_ms, r.recovery_ms, r.recoveries,
                    r.outcome, t.numeric_json, k.name, r.triggered_worker_start, r.rowid AS seq
             FROM request_timings r LEFT JOIN request_telemetry t ON t.id=r.id
             LEFT JOIN api_keys k ON k.id=r.api_key_id
             WHERE {scope} AND r.rowid <= :snapshot
               AND (:id IS NULL OR r.id=:id)
               AND (:started_from IS NULL OR r.started >= :started_from)
               AND (:started_until IS NULL OR r.started < :started_until)
               AND (:status IS NULL OR coalesce(r.outcome, 'Running')=:status)
               AND (:key IS NULL OR r.api_key_id=:key)
               AND (:recovered IS NULL OR (r.recoveries > 0)=:recovered)
               AND (:trigger IS NULL OR coalesce(r.triggered_worker_start, -1)=:trigger)
               AND (:min_first_output IS NULL OR
                    coalesce(json_extract(t.numeric_json, '$.first_useful_output_ms'), r.first_output_ms) >= :min_first_output)
               AND (:min_worker_wait IS NULL OR json_extract(t.numeric_json, '$.worker_wait_ms') >= :min_worker_wait)
               AND (:worker IS NULL OR EXISTS (
                    SELECT 1 FROM request_timeline e WHERE e.request_id=r.id
                    AND json_extract(e.event, '$.worker')=:worker
                    AND json_extract(e.event, '$.kind') IN ('dispatched','retried','replaced')
               ))
               AND (:min_attempts IS NULL OR :min_attempts <= (
                    SELECT count(*) FROM request_timeline e WHERE e.request_id=r.id
                    AND json_extract(e.event, '$.kind') IN ('dispatched','retried','replaced')
               ))
               AND (:waited IS NULL OR :waited = EXISTS (
                    SELECT 1
                    FROM request_timeline w
                    JOIN launches l ON coalesce(l.ready,l.stopped,:now) >= w.at_ms
                    WHERE w.request_id=r.id AND json_extract(w.event,'$.kind')='waiting_for_worker'
                      AND l.began <= coalesce((
                        SELECT e.at_ms FROM request_timeline e
                        WHERE e.request_id=r.id AND e.sequence>w.sequence
                          AND json_extract(e.event,'$.kind') IN ('dispatched','retried','replaced','terminal')
                        ORDER BY e.sequence LIMIT 1
                      ), :now)
               ))",
            timelines::LAUNCH_WINDOWS,
        );
        let id = filters.id.map(|value| value.to_string());
        let key = filters.key.map(|value| value.to_string());
        let worker = filters.worker.map(|value| value.to_string());
        let status = filters.status.map(Status::value);
        let trigger = filters.trigger.map(Trigger::value);
        let now = timelines::utc_ms();
        let bindings = named_params! {
            ":owner": owner, ":snapshot": snapshot, ":id": id, ":key": key, ":worker": worker,
            ":status": status, ":trigger": trigger, ":now": now,
            ":started_from": filters.started_from, ":started_until": filters.started_until,
            ":recovered": filters.recovered, ":waited": filters.waited_for_launch,
            ":min_first_output": filters.min_first_output_ms, ":min_worker_wait": filters.min_worker_wait_ms,
            ":min_attempts": filters.min_attempts,
        };
        let total: u32 = db.query_row(
            &format!("SELECT count(*) FROM ({matching})"),
            bindings,
            |row| row.get(0),
        )?;
        let page = page.clamp(1, total.div_ceil(page_size).max(1));
        let offset = (page - 1) * page_size;
        let mut query = db.prepare(&format!(
            "{matching} ORDER BY r.started DESC, seq DESC LIMIT {page_size} OFFSET {offset}"
        ))?;
        let requests = query
            .query_map(bindings, |row| {
                Ok(RequestTiming {
                    id: row.get(0)?,
                    api_key_name: row.get(7)?,
                    started: row.get(1)?,
                    first_output_ms: row.get(2)?,
                    recovery_ms: row.get(3)?,
                    recoveries: row.get(4)?,
                    outcome: row.get(5)?,
                    timing: row
                        .get::<_, Option<String>>(6)?
                        .map(|encoded| {
                            serde_json::from_str(&encoded).map_err(|error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    6,
                                    rusqlite::types::Type::Text,
                                    Box::new(error),
                                )
                            })
                        })
                        .transpose()?,
                    triggered_worker_start: row.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(RequestPage {
            requests,
            page,
            total,
            snapshot,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{request_timing::RequestTiming, tests::TestDir};
    use inferic_provider::Offer;
    use timelines::{TimelineEvent, TimelineKind};

    #[test]
    fn combines_worker_timing_and_launch_filters_before_pagination() {
        let dir = TestDir::new();
        let db = Store::open(&dir.0.join("requests.sqlite3")).unwrap();
        let key = db
            .create_api_key("fixture", None, false, None)
            .unwrap()
            .unwrap()
            .id;
        let worker = Uuid::new_v4();
        let trigger = Uuid::new_v4();
        let follower = Uuid::new_v4();
        for id in [trigger, follower] {
            db.admit_request(id, &key.to_string(), None).unwrap();
            db.record_timeline(id, TimelineEvent::new(TimelineKind::WaitingForWorker));
        }
        let offer = Offer {
            project_id: "fixture".into(),
            region: "region".into(),
            platform: "gpu".into(),
            preset: "preset".into(),
            gpu: "GPU".into(),
            count: 1,
            vram_gb_per_gpu: 96,
            gpu_hour_microusd: 500_000,
        };
        db.start_spot_worker(worker, &(), "Nebius", &offer, Some(trigger))
            .unwrap();
        db.worker_ready(worker, 20).unwrap();
        for (id, output, waits, recoveries) in [(trigger, 400, 200, 1), (follower, 200, 100, 0)] {
            db.record_timeline(
                id,
                TimelineEvent::new(TimelineKind::Dispatched).attempt(worker, 1),
            );
            if recoveries > 0 {
                db.record_timeline(
                    id,
                    TimelineEvent::new(TimelineKind::Retried).attempt(worker, 2),
                );
            }
            let mut timing = RequestTiming::default();
            timing.first_useful_output_ms = Some(output);
            timing.worker_wait_ms = Some(waits);
            timing.recoveries = recoveries;
            db.end_with_timing(id, "Completed", 1, Some(&timing))
                .unwrap();
        }
        let found = db
            .find_timings(
                9,
                DEFAULT_PAGE_SIZE,
                None,
                None,
                Filters {
                    started_from: Some(0),
                    started_until: Some(super::super::now() as i64 + 1),
                    status: Some(Status::Completed),
                    key: Some(key),
                    worker: Some(worker),
                    trigger: Some(Trigger::Yes),
                    waited_for_launch: Some(true),
                    recovered: Some(true),
                    min_first_output_ms: Some(300),
                    min_worker_wait_ms: Some(150),
                    min_attempts: Some(2),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!((found.page, found.total), (1, 1));
        assert_eq!(found.requests[0].id, trigger.to_string());
        assert_eq!(found.requests[0].triggered_worker_start, Some(true));

        let found = db
            .find_timings(
                1,
                DEFAULT_PAGE_SIZE,
                None,
                None,
                Filters {
                    trigger: Some(Trigger::No),
                    waited_for_launch: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(found.total, 1);
        assert_eq!(found.requests[0].id, follower.to_string());
    }
}
