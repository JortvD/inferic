use super::{Store, now};
use anyhow::{Result, ensure};
use inferic_provider::Offer;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

const SETTING: &str = "spot_penalty_settings";

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub(crate) percent: u32,
    pub(crate) hours: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            percent: 5,
            hours: 24,
        }
    }
}

impl Settings {
    pub(crate) fn load(store: &Store) -> Result<Self> {
        Ok(store.get(SETTING)?.unwrap_or_default())
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(self.percent <= 100, "Use a penalty from 0 to 100 percent.");
        ensure!(self.hours > 0, "Use a positive penalty duration in hours.");
        Ok(())
    }

    pub(crate) fn save(&self, store: &Store) -> Result<()> {
        store.put(SETTING, self)
    }
}

type OfferKey = (String, String, String, String);

#[derive(Default)]
pub(crate) struct Penalties(HashMap<OfferKey, u32>);

impl Penalties {
    pub(crate) fn for_offer(&self, offer: &Offer) -> u32 {
        self.get(
            &offer.project_id,
            &offer.region,
            &offer.platform,
            &offer.preset,
        )
    }

    pub(crate) fn get(&self, project: &str, region: &str, platform: &str, preset: &str) -> u32 {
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

// Reuse the placement records from startup readiness tracking to preserve worker history.
const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS spot_readiness (
        worker TEXT PRIMARY KEY REFERENCES spot_workers(id) ON DELETE CASCADE,
        provider TEXT NOT NULL, project TEXT NOT NULL, region TEXT NOT NULL,
        platform TEXT NOT NULL, preset TEXT NOT NULL, started INTEGER NOT NULL,
        ready INTEGER, resolved_at INTEGER, penalty_at INTEGER
    );
";

pub(super) fn upgrade(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)?;
    for column in ["resolved_at", "penalty_at"] {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('spot_readiness') WHERE name=?1)",
            [column],
            |row| row.get(0),
        )?;
        if exists {
            continue;
        }
        db.execute(
            &format!("ALTER TABLE spot_readiness ADD COLUMN {column} INTEGER"),
            [],
        )?;
        if column == "penalty_at" {
            db.execute_batch(
                "UPDATE spot_readiness AS r SET penalty_at = (
                    SELECT coalesce(
                        (SELECT min(e.at) FROM spot_worker_entries e
                         WHERE e.worker_id=w.id AND e.level='shutdown'),
                        CASE WHEN r.ready=0 THEN r.resolved_at END,
                        CASE WHEN w.failed=1 AND w.outcome NOT LIKE 'Gateway restarted %'
                             THEN coalesce(
                                (SELECT min(e.at) FROM spot_worker_entries e
                                 WHERE e.worker_id=w.id AND e.level='error' AND e.message=w.outcome),
                                w.ended_at, r.started
                             )
                        END,
                        CASE WHEN r.ready=0 THEN coalesce(w.ended_at, r.started) END
                    ) FROM spot_workers w WHERE w.id=r.worker
                )",
            )?;
        }
    }
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS spot_penalty_window
         ON spot_readiness(provider, penalty_at) WHERE penalty_at IS NOT NULL;",
    )?;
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

pub(super) fn record(db: &Connection, worker: &str) -> Result<()> {
    db.execute(
        "UPDATE spot_readiness SET penalty_at=?1 WHERE worker=?2 AND penalty_at IS NULL",
        params![now() as i64, worker],
    )?;
    Ok(())
}

impl Store {
    pub(crate) fn spot_penalties(&self, provider: &str, settings: Settings) -> Result<Penalties> {
        self.spot_penalties_at(provider, settings, now() as i64)
    }

    fn spot_penalties_at(&self, provider: &str, settings: Settings, at: i64) -> Result<Penalties> {
        if settings.percent == 0 {
            return Ok(Penalties::default());
        }
        let after = at - i64::from(settings.hours) * 3600;
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(
            "SELECT project, region, platform, preset, count(*)
             FROM spot_readiness WHERE provider=?1 AND penalty_at>?2 AND penalty_at<=?3
             GROUP BY project, region, platform, preset",
        )?;
        let rows = query.query_map(params![provider, after, at], |row| {
            let count: i64 = row.get(4)?;
            let percent = count.saturating_mul(i64::from(settings.percent)).min(100) as u32;
            Ok((
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?),
                percent,
            ))
        })?;
        Ok(Penalties(rows.collect::<rusqlite::Result<_>>()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        gpu_scores::Scores,
        store::WorkerEnd,
        tests::{TestDir, app},
    };
    use inferic_provider::Placement;

    fn offer() -> Offer {
        Offer {
            project_id: "project".into(),
            region: "region".into(),
            platform: "gpu-h100-sxm".into(),
            preset: "preset".into(),
            gpu: "H100".into(),
            count: 1,
            vram_gb_per_gpu: 96,
            gpu_hour_microusd: 970_000,
        }
    }

    fn start_worker(store: &Store, offer: &Offer) -> Uuid {
        let id = Uuid::new_v4();
        store
            .start_spot_worker(id, &(), "Nebius", offer, None)
            .unwrap();
        id
    }

    #[test]
    fn failures_and_preemptions_stack_and_expire_independently() {
        let dir = TestDir::new();
        let app = app(&dir);
        let store = &app.store;
        let offer = offer();
        let failed = start_worker(store, &offer);
        store
            .worker_releasing(failed, "Allocation failed", WorkerEnd::Failed)
            .unwrap();
        let preempted = start_worker(store, &offer);
        store.worker_ready(preempted, 25).unwrap();
        store.worker_draining(preempted).unwrap();

        // Separate the timestamps so the test can check individual expiry without sleeping.
        let at = now() as i64;
        for (worker, timestamp) in [(failed, at - 60), (preempted, at)] {
            store
                .0
                .lock()
                .unwrap()
                .execute(
                    "UPDATE spot_readiness SET penalty_at=?1 WHERE worker=?2",
                    params![timestamp, worker.to_string()],
                )
                .unwrap();
        }
        store
            .worker_releasing(preempted, "Handoff failed", WorkerEnd::Failed)
            .unwrap();

        let failed_after_ready = start_worker(store, &offer);
        store.worker_ready(failed_after_ready, 25).unwrap();
        store
            .worker_releasing(
                failed_after_ready,
                "Engine recovery exhausted",
                WorkerEnd::Failed,
            )
            .unwrap();
        store
            .0
            .lock()
            .unwrap()
            .execute(
                "UPDATE spot_readiness SET penalty_at=?1 WHERE worker=?2",
                params![at + 1, failed_after_ready.to_string()],
            )
            .unwrap();

        let healthy = start_worker(store, &offer);
        store.worker_ready(healthy, 25).unwrap();
        store
            .worker_releasing(healthy, "Idle timeout", WorkerEnd::Released)
            .unwrap();
        let interrupted = start_worker(store, &offer);
        store
            .worker_releasing(interrupted, "Gateway restart", WorkerEnd::Interrupted)
            .unwrap();

        let settings = Settings::default();
        let expiry = i64::from(settings.hours) * 3600;
        let penalty = |at| {
            store
                .spot_penalties_at("Nebius", settings, at)
                .unwrap()
                .for_offer(&offer)
        };
        assert_eq!(penalty(at - 1), 5);
        assert_eq!(penalty(at), 10);
        assert_eq!(penalty(at + 1), 15);
        assert_eq!(penalty(at + expiry - 61), 15);
        assert_eq!(penalty(at + expiry - 60), 10);
        assert_eq!(penalty(at + expiry), 5);
        assert_eq!(penalty(at + expiry + 1), 0);

        let other_provider = store.spot_penalties_at("Other", settings, at).unwrap();
        assert_eq!(other_provider.for_offer(&offer), 0);
        let penalties = store.spot_penalties_at("Nebius", settings, at).unwrap();
        for other in [
            Offer {
                project_id: "other".into(),
                ..offer.clone()
            },
            Offer {
                region: "other".into(),
                ..offer.clone()
            },
            Offer {
                platform: "other".into(),
                ..offer.clone()
            },
            Offer {
                preset: "other".into(),
                ..offer.clone()
            },
        ] {
            assert_eq!(penalties.for_offer(&other), 0);
        }
        for (settings, at, expected) in [
            (
                Settings {
                    percent: 7,
                    hours: 2,
                },
                at + 1,
                21,
            ),
            (
                Settings {
                    percent: 7,
                    hours: 2,
                },
                at + 7201,
                0,
            ),
            (
                Settings {
                    percent: 60,
                    hours: 24,
                },
                at + 1,
                100,
            ),
            (
                Settings {
                    percent: 0,
                    hours: 24,
                },
                at + 1,
                0,
            ),
        ] {
            assert_eq!(
                store
                    .spot_penalties_at("Nebius", settings, at)
                    .unwrap()
                    .for_offer(&offer),
                expected
            );
        }

        let competing = Offer {
            project_id: "alternative".into(),
            gpu_hour_microusd: 1_000_000,
            ..offer.clone()
        };
        let mut placements = [offer.clone(), competing].map(|offer| Placement {
            offer,
            subnet_id: "subnet".into(),
        });
        let scores = Scores::default();
        scores.rank(&mut placements, &penalties);
        assert_eq!(placements[0].offer.project_id, "alternative");
        placements[1].offer.gpu_hour_microusd = 800_000;
        scores.rank(&mut placements, &penalties);
        assert_eq!(placements[0].offer.project_id, "project");
        placements[0].offer.gpu_hour_microusd = 970_000;
        let expired = store
            .spot_penalties_at("Nebius", settings, at + expiry + 1)
            .unwrap();
        scores.rank(&mut placements, &expired);
        assert_eq!(placements[0].offer.project_id, "project");
    }

    #[test]
    fn upgrades_legacy_failure_and_preemption_timestamps() {
        let dir = TestDir::new();
        let app = app(&dir);
        let store = &app.store;
        let offer = offer();
        let failed = start_worker(store, &offer);
        let preempted = start_worker(store, &offer);
        let idle = start_worker(store, &offer);
        let restarted = start_worker(store, &offer);
        let at = now() as i64;
        {
            let db = store.0.lock().unwrap();
            db.execute_batch(
                "DROP INDEX spot_penalty_window;
                              ALTER TABLE spot_readiness DROP COLUMN penalty_at;
                              ALTER TABLE spot_readiness DROP COLUMN resolved_at;",
            )
            .unwrap();
            for (id, legacy_ready) in [
                (failed, false),
                (preempted, true),
                (idle, true),
                (restarted, true),
            ] {
                db.execute(
                    "UPDATE spot_readiness SET ready=?1 WHERE worker=?2",
                    params![legacy_ready, id.to_string()],
                )
                .unwrap();
            }
            db.execute("UPDATE spot_workers SET failed=1, ended_at=?1, outcome='Startup failed' WHERE id=?2",
                params![at - 15, failed.to_string()]).unwrap();
            db.execute("UPDATE spot_workers SET failed=1, ended_at=?1, outcome='Gateway restarted while the worker was active' WHERE id=?2",
                params![at - 5, restarted.to_string()]).unwrap();
            db.execute("INSERT INTO spot_worker_entries(worker_id, at, level, message) VALUES (?1,?2,'shutdown','SIGTERM')",
                params![preempted.to_string(), at - 10]).unwrap();
            upgrade(&db).unwrap();
            upgrade(&db).unwrap();
        }

        let reopened = Store::open(&dir.0.join("fixture.sqlite")).unwrap();
        let penalties = |time| {
            reopened
                .spot_penalties_at("Nebius", Settings::default(), time)
                .unwrap()
                .for_offer(&offer)
        };
        assert_eq!(penalties(at - 16), 0);
        assert_eq!(penalties(at - 15), 5);
        assert_eq!(penalties(at - 10), 10);
        assert_eq!(penalties(at), 10);
    }
}
