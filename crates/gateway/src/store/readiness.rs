use super::{Store, now};
use anyhow::Result;
use inferic_provider::Offer;
use rusqlite::{Connection, params};
use serde::Serialize;
use std::collections::HashMap;
use uuid::Uuid;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS spot_readiness (
        worker TEXT PRIMARY KEY REFERENCES spot_workers(id) ON DELETE CASCADE,
        provider TEXT NOT NULL, project TEXT NOT NULL, region TEXT NOT NULL,
        platform TEXT NOT NULL, preset TEXT NOT NULL, started INTEGER NOT NULL,
        ready INTEGER, resolved_at INTEGER
    );
    CREATE INDEX IF NOT EXISTS spot_readiness_window ON spot_readiness(provider, started);
";

const FAILURE_WINDOW_SECS: i64 = 30 * 60;
const COOLDOWN_SECS: i64 = 10 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct ReadinessEstimate {
    pub(crate) basis_points: u32,
    samples: u32,
    pub(crate) cooldown_until: Option<i64>,
}

impl Default for ReadinessEstimate {
    fn default() -> Self {
        Self {
            basis_points: 5_000,
            samples: 0,
            cooldown_until: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Readiness(HashMap<OfferKey, ReadinessEstimate>);

type OfferKey = (String, String, String, String);

impl Readiness {
    pub(crate) fn for_offer(&self, offer: &Offer) -> ReadinessEstimate {
        self.get(
            &offer.project_id,
            &offer.region,
            &offer.platform,
            &offer.preset,
        )
    }

    pub(crate) fn get(
        &self,
        project: &str,
        region: &str,
        platform: &str,
        preset: &str,
    ) -> ReadinessEstimate {
        self.0
            .get(&(
                project.to_owned(),
                region.to_owned(),
                platform.to_owned(),
                preset.to_owned(),
            ))
            .copied()
            .unwrap_or_default()
    }
}

pub(super) fn upgrade(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)?;
    let has_resolved_at: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('spot_readiness') WHERE name='resolved_at')",
        [],
        |row| row.get(0),
    )?;
    if !has_resolved_at {
        db.execute(
            "ALTER TABLE spot_readiness ADD COLUMN resolved_at INTEGER",
            [],
        )?;
    }
    Ok(())
}

pub(super) fn start(db: &Connection, worker: Uuid, provider: &str, offer: &Offer) -> Result<()> {
    db.execute(
        "INSERT INTO spot_readiness(worker,provider,project,region,platform,preset,started)
            VALUES (?,?,?,?,?,?,?)",
        params![
            worker.to_string(),
            provider,
            offer.project_id,
            offer.region,
            offer.platform,
            offer.preset,
            now() as i64
        ],
    )?;
    Ok(())
}

pub(super) fn finish(db: &Connection, worker: &str, ready: bool) -> Result<()> {
    db.execute(
        "UPDATE spot_readiness SET ready=?1, resolved_at=?2 WHERE worker=?3 AND ready IS NULL",
        params![ready, now() as i64, worker],
    )?;
    Ok(())
}

pub(super) fn record_failed_probes(db: &Connection, worker: Option<&str>) -> Result<()> {
    db.execute(
        "UPDATE spot_readiness
         SET ready=0, resolved_at=CASE WHEN ?1 IS NOT NULL THEN ?2
             ELSE coalesce((SELECT ended_at FROM spot_workers WHERE id=spot_readiness.worker), started)
         END
         WHERE ready IS NULL AND (?1 IS NULL OR worker=?1)
           AND EXISTS (SELECT 1 FROM spot_workers w
             JOIN spot_worker_phases p ON p.worker_id=w.id
             WHERE w.id=spot_readiness.worker AND w.failed=1
               AND p.key GLOB 'engine_*/probes' AND json_extract(p.body,'$.status')='failed'
               AND json_extract(p.body,'$.detail') LIKE 'vLLM startup probes failed%')",
        params![worker, now() as i64],
    )?;
    Ok(())
}

impl Store {
    pub(crate) fn record_unready(&self, worker: Uuid) -> Result<()> {
        finish(&self.0.lock().unwrap(), &worker.to_string(), false)
    }

    pub(crate) fn readiness(&self, provider: &str) -> Result<Readiness> {
        self.readiness_at(provider, now() as i64)
    }

    fn readiness_at(&self, provider: &str, at: i64) -> Result<Readiness> {
        let after = at - 30 * 24 * 60 * 60;
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(
            "SELECT project, region, platform, preset, count(*), sum(ready)
               FROM spot_readiness WHERE provider=? AND started>=? AND ready IS NOT NULL
              GROUP BY project, region, platform, preset",
        )?;
        let rows = query.query_map(params![provider, after], |row| {
            let samples: u32 = row.get(4)?;
            let successes: u32 = row.get(5)?;
            // A Beta(2, 2) prior gives new offers a neutral 50% estimate.
            let basis_points =
                ((u64::from(successes) + 2) * 10_000 / (u64::from(samples) + 4)) as u32;
            Ok((
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?),
                ReadinessEstimate {
                    basis_points,
                    samples,
                    cooldown_until: None,
                },
            ))
        })?;
        let mut estimates = Readiness(rows.collect::<rusqlite::Result<_>>()?);
        let mut query = db.prepare(
            "WITH outcomes AS (
                SELECT r.project, r.region, r.platform, r.preset, r.ready,
                       coalesce(r.resolved_at, w.ended_at, r.started) AS resolved,
                       row_number() OVER (
                         PARTITION BY r.project, r.region, r.platform, r.preset
                         ORDER BY coalesce(r.resolved_at, w.ended_at, r.started) DESC, w.sequence DESC
                       ) AS newest
                FROM spot_readiness r JOIN spot_workers w ON w.id=r.worker
                WHERE r.provider=?1 AND r.ready IS NOT NULL
                  AND coalesce(r.resolved_at, w.ended_at, r.started) BETWEEN ?2 AND ?3
             )
             SELECT project, region, platform, preset, max(resolved) + ?4
             FROM outcomes WHERE newest <= 2
             GROUP BY project, region, platform, preset
             HAVING count(*)=2 AND sum(ready)=0
                AND max(resolved)-min(resolved)<=?5 AND max(resolved)+?4>?3",
        )?;
        let rows = query.query_map(
            params![
                provider,
                at - FAILURE_WINDOW_SECS - COOLDOWN_SECS,
                at,
                COOLDOWN_SECS,
                FAILURE_WINDOW_SECS,
            ],
            |row| {
                Ok((
                    (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?),
                    row.get(4)?,
                ))
            },
        )?;
        for entry in rows {
            let (key, cooldown_until) = entry?;
            estimates.0.entry(key).or_default().cooldown_until = Some(cooldown_until);
        }
        Ok(estimates)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TestDir, app};
    use inferic_provider::Placement;

    #[test]
    fn upgrades_legacy_readiness_without_changing_existing_outcomes() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE spot_workers(id TEXT PRIMARY KEY);
             INSERT INTO spot_workers VALUES ('worker');",
        )
        .unwrap();
        db.execute_batch(&SCHEMA.replace(", resolved_at INTEGER", ""))
            .unwrap();
        db.execute(
            "INSERT INTO spot_readiness VALUES ('worker','Nebius','project','region','gpu','preset',123,1)",
            [],
        ).unwrap();
        upgrade(&db).unwrap();
        upgrade(&db).unwrap();
        let row: (i64, i32, Option<i64>) = db
            .query_row(
                "SELECT started, ready, resolved_at FROM spot_readiness WHERE worker='worker'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, (123, 1, None));
    }

    #[test]
    fn counts_failed_worker_readiness_probes_but_leaves_unclassified_faults_out() {
        use inferic_protocol::{PhaseStatus, WorkerPhase};

        let dir = TestDir::new();
        let app = app(&dir);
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
        let observed = Uuid::new_v4();
        let unknown = Uuid::new_v4();
        for worker in [observed, unknown] {
            app.store
                .start_spot_worker(worker, &(), "Nebius", &offer, None)
                .unwrap();
        }
        app.store
            .worker_phase(
                observed,
                WorkerPhase {
                    key: "engine_tuned/probes".into(),
                    title: "Readiness checks".into(),
                    status: PhaseStatus::Failed,
                    elapsed_ms: 500,
                    measured_start_ms: None,
                    detail: Some("vLLM startup probes failed: image probe".into()),
                    transfer: None,
                },
            )
            .unwrap();
        for worker in [observed, unknown] {
            app.store
                .worker_releasing(worker, "startup failed", true)
                .unwrap();
        }
        let estimate = app.store.readiness("Nebius").unwrap().for_offer(&offer);
        assert_eq!((estimate.basis_points, estimate.samples), (4_000, 1));
    }

    #[test]
    fn history_uses_recent_classified_outcomes_and_keeps_success_after_preemption() {
        let dir = TestDir::new();
        let app = app(&dir);
        let offer = |project: &str| Offer {
            project_id: project.into(),
            region: "region".into(),
            platform: "gpu".into(),
            preset: "preset".into(),
            gpu: "GPU".into(),
            count: 1,
            vram_gb_per_gpu: 96,
            gpu_hour_microusd: 500_000,
        };
        let observed = [
            (offer("failed"), Some(false), false),
            (offer("ready"), Some(true), false),
            (offer("unknown"), None, false),
            (offer("unknown"), Some(false), true),
        ];
        for (offer, ready, stale) in observed {
            let id = Uuid::new_v4();
            app.store
                .start_spot_worker(id, &(), "Nebius", &offer, None)
                .unwrap();
            match ready {
                Some(true) => {
                    app.store.worker_ready(id, 50).unwrap();
                    app.store.record_unready(id).unwrap();
                }
                Some(false) => app.store.record_unready(id).unwrap(),
                None => {}
            }
            if stale {
                app.store
                    .0
                    .lock()
                    .unwrap()
                    .execute(
                        "UPDATE spot_readiness SET started=0 WHERE worker=?",
                        [id.to_string()],
                    )
                    .unwrap();
            }
        }
        let readiness = app.store.readiness("Nebius").unwrap();
        let estimates = ["failed", "unknown", "ready"].map(|project| {
            let estimate = readiness.for_offer(&offer(project));
            (estimate.basis_points, estimate.samples)
        });
        assert_eq!(estimates, [(4000, 1), (5000, 0), (6000, 1)]);
        assert_eq!(
            app.store
                .readiness("other")
                .unwrap()
                .for_offer(&offer("ready"))
                .samples,
            0
        );
        let mut placements = ["failed", "unknown", "ready"].map(|project| Placement {
            offer: offer(project),
            subnet_id: "subnet".into(),
        });
        crate::gpu_scores::Scores::default().rank(&mut placements, &readiness);
        assert_eq!(
            placements.map(|p| p.offer.project_id),
            ["failed", "ready", "unknown"]
        );
    }
    #[test]
    fn ranking_orders_by_value_until_repeated_failures_and_recovers_on_expiry() {
        let dir = TestDir::new();
        let app = app(&dir);
        let offer = |project: &str, price| Offer {
            project_id: project.into(),
            region: "region".into(),
            platform: "gpu".into(),
            preset: "preset".into(),
            gpu: "GPU".into(),
            count: 1,
            vram_gb_per_gpu: 96,
            gpu_hour_microusd: price,
        };
        let cheap = offer("cheap", 400_000);
        let expensive = offer("expensive", 1_200_000);
        let now = now() as i64;
        let observe = |offer: &Offer, ready, resolved| {
            let id = Uuid::new_v4();
            app.store
                .start_spot_worker(id, &(), "Nebius", offer, None)
                .unwrap();
            let db = app.store.0.lock().unwrap();
            db.execute(
                "UPDATE spot_readiness SET ready=?1, resolved_at=?2, started=?2-60 WHERE worker=?3",
                params![ready, resolved, id.to_string()],
            )
            .unwrap();
        };
        let rank = |at| {
            let readiness = app.store.readiness_at("Nebius", at).unwrap();
            let mut placements = [&cheap, &expensive].map(|offer| Placement {
                offer: offer.clone(),
                subnet_id: "subnet".into(),
            });
            crate::gpu_scores::Scores::default().rank(&mut placements, &readiness);
            (
                placements[0].offer.project_id.clone(),
                readiness.for_offer(&cheap),
            )
        };

        observe(&expensive, true, now - 60);
        assert_eq!(rank(now).0, "cheap");
        observe(&cheap, false, now - FAILURE_WINDOW_SECS - 26);
        observe(&cheap, false, now - 25);
        assert_eq!(rank(now).0, "cheap");
        observe(&cheap, false, now);
        let (first, estimate) = rank(now);
        assert_eq!(first, "expensive");
        assert_eq!(estimate.cooldown_until, Some(now + COOLDOWN_SECS));
        assert_eq!(rank(now + COOLDOWN_SECS - 1).0, "expensive");
        assert_eq!(rank(now + COOLDOWN_SECS).0, "cheap");

        observe(&cheap, true, now + 5);
        assert_eq!(rank(now + 5).0, "cheap");
        observe(&cheap, false, now + 6);
        assert_eq!(rank(now + 6).0, "cheap");
        observe(&cheap, false, now + 7);
        observe(&expensive, false, now + 6);
        observe(&expensive, false, now + 7);
        assert_eq!(rank(now + 7).0, "cheap");

        let edge = offer("edge", 400_000);
        observe(&edge, false, now - FAILURE_WINDOW_SECS + 1);
        observe(&edge, false, now);
        let sample = app
            .store
            .readiness_at("Nebius", now + COOLDOWN_SECS - 1)
            .unwrap();
        assert_eq!(
            sample.for_offer(&edge).cooldown_until,
            Some(now + COOLDOWN_SECS)
        );
    }
}
