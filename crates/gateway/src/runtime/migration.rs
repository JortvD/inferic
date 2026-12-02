use super::{finish_gpu, is_current, open_worker_slot, run_worker};
use crate::{
    app::{App, Shared, record_spot},
    gpu_scores::Scores,
    store::{
        Store,
        spot_penalties::{self, Penalties},
    },
    worker::{SlotEvent, Worker},
};
use anyhow::Result;
use inferic_installer::Installation;
use inferic_protocol::Command;
use inferic_provider::{Inventory, MarketQuote, Offer, Placement};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};
use uuid::Uuid;

pub(crate) const SETTING: &str = "planned_migration";
const QUOTE_MAX_AGE: Duration = Duration::from_secs(120);
const RETRY_DELAY: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub(crate) enabled: bool,
    pub(crate) improvement_percent: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            improvement_percent: 20,
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) settings: Settings,
    latest: Option<Snapshot>,
    previous: Option<Snapshot>,
    retry_at: Option<Instant>,
    preparing_for: Option<Uuid>,
}

struct Snapshot {
    cloud: Arc<Installation>,
    sampled: Instant,
    quotes: Vec<MarketQuote>,
    placements: Vec<Placement>,
}

impl State {
    pub(crate) fn load(store: &Store) -> Result<Self> {
        Ok(Self {
            settings: store.get(SETTING)?.unwrap_or_default(),
            ..Self::default()
        })
    }

    pub(super) fn observe(
        &mut self,
        cloud: &Arc<Installation>,
        sampled: Instant,
        inventory: &Inventory,
    ) {
        self.previous = self.latest.replace(Snapshot {
            cloud: cloud.clone(),
            sampled,
            quotes: inventory.market_quotes.clone(),
            placements: inventory.placements.clone(),
        });
    }

    pub(super) fn missed(&mut self, cloud: &Arc<Installation>) {
        if self
            .latest
            .as_ref()
            .is_some_and(|snapshot| Arc::ptr_eq(&snapshot.cloud, cloud))
        {
            self.latest = None;
            self.previous = None;
        }
    }

    fn complete(&mut self, active: Uuid) {
        if self.preparing_for == Some(active) {
            self.preparing_for = None;
            self.retry_at = Some(Instant::now() + RETRY_DELAY);
        }
    }

    fn snapshot(&self, cloud: &Arc<Installation>, previous: bool) -> Option<&Snapshot> {
        let snapshot = if previous {
            &self.previous
        } else {
            &self.latest
        };
        snapshot.as_ref().filter(|snapshot| {
            Arc::ptr_eq(&snapshot.cloud, cloud) && snapshot.sampled.elapsed() <= QUOTE_MAX_AGE
        })
    }
}

fn same_placement(a: &Offer, b: &Offer) -> bool {
    a.project_id == b.project_id
        && a.region == b.region
        && a.platform == b.platform
        && a.preset == b.preset
}

struct Comparison {
    scores: Scores,
    penalties: Penalties,
}

impl Comparison {
    fn load(app: &App, cloud: &Installation) -> Result<Self> {
        Ok(Self {
            scores: Scores::load(&app.store)?,
            penalties: app.store.spot_penalties(
                cloud.provider.name(),
                spot_penalties::Settings::load(&app.store)?,
            )?,
        })
    }

    fn qualifies(
        &self,
        snapshot: &Snapshot,
        active: &Offer,
        offer: &Offer,
        improvement: u32,
    ) -> bool {
        !same_placement(active, offer)
            && snapshot
                .quotes
                .iter()
                .filter(|quote| quote.region == active.region && quote.platform == active.platform)
                .map(|quote| quote.gpu_hour_microusd)
                .max()
                .filter(|price| *price > 0)
                .is_some_and(|price| {
                    self.scores.clears_migration_threshold(
                        offer,
                        active,
                        price,
                        &self.penalties,
                        improvement,
                    )
                })
    }
}

fn needed(app: &App) -> bool {
    !app.paused.load(Ordering::Acquire)
        && !app.budget.borrow().blocked()
        && !app.installing.load(Ordering::Acquire)
        && (app.demand.load(Ordering::Acquire) > 0 || app.scheduled_worker())
}

fn eligible(
    app: &App,
    cloud: &Arc<Installation>,
    active: &Offer,
    offer: &Offer,
    require_previous: bool,
    migration: &State,
) -> Result<bool> {
    if !migration.settings.enabled {
        return Ok(false);
    }
    let comparison = Comparison::load(app, cloud)?;
    let qualifies = |previous| {
        migration.snapshot(cloud, previous).is_some_and(|snapshot| {
            snapshot.placements.iter().any(|entry| {
                same_placement(&entry.offer, offer)
                    && comparison.qualifies(
                        snapshot,
                        active,
                        &entry.offer,
                        migration.settings.improvement_percent,
                    )
            })
        })
    };
    Ok(qualifies(false) && (!require_previous || qualifies(true)))
}

fn select(app: &App, cloud: &Arc<Installation>, active: &Offer) -> Result<Option<Placement>> {
    let migration = app.migration.lock().unwrap();
    if !migration.settings.enabled
        || migration.preparing_for.is_some()
        || migration.retry_at.is_some_and(|at| Instant::now() < at)
    {
        return Ok(None);
    }
    let (Some(latest), Some(previous)) = (
        migration.snapshot(cloud, false),
        migration.snapshot(cloud, true),
    ) else {
        return Ok(None);
    };
    let comparison = Comparison::load(app, cloud)?;
    let improvement = migration.settings.improvement_percent;
    let mut offers: Vec<_> = latest
        .placements
        .iter()
        .filter(|entry| {
            comparison.qualifies(latest, active, &entry.offer, improvement)
                && previous.placements.iter().any(|prior| {
                    same_placement(&entry.offer, &prior.offer)
                        && comparison.qualifies(previous, active, &prior.offer, improvement)
                })
        })
        .cloned()
        .collect();
    comparison.scores.rank(&mut offers, &comparison.penalties);
    Ok(offers.into_iter().next())
}

pub(super) async fn supervise(app: Shared) {
    loop {
        if let Err(error) = attempt(&app).await {
            tracing::warn!(%error, "planned worker migration failed");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn attempt(app: &Shared) -> Result<()> {
    if !needed(app) {
        return Ok(());
    }
    let Some(cloud) = app.installed.lock().await.clone() else {
        return Ok(());
    };
    let ready = app.ready.borrow().clone();
    let Some(active) =
        ready.filter(|worker| worker.planned_drain.load(Ordering::Acquire) && worker.can_accept())
    else {
        return Ok(());
    };
    if app.benchmark.lock().unwrap().current.is_some()
        || app.candidate.lock().unwrap().is_some()
        || !app.draining.lock().unwrap().is_empty()
        || app.store.cleanup_blocks_launch()?
    {
        return Ok(());
    }
    let Some(active_offer) = app
        .store
        .worker_summary(active.id)?
        .map(|record| record.offer)
    else {
        return Ok(());
    };
    let Some(placement) = select(app, &cloud, &active_offer)? else {
        return Ok(());
    };

    app.migration.lock().unwrap().preparing_for = Some(active.id);
    let app = app.clone();
    tokio::spawn(async move {
        let result = launch(&app, &cloud, &placement, active.id).await;
        app.migration.lock().unwrap().complete(active.id);
        if let Err(error) = result {
            record_spot(app.store.worker_log(
                active.id,
                "migration",
                &format!("Replacement launch failed: {error:#}"),
                None,
                None,
            ));
        }
    });
    Ok(())
}

async fn launch(
    app: &Shared,
    cloud: &Arc<Installation>,
    placement: &Placement,
    active: Uuid,
) -> Result<()> {
    let project = cloud.provider.project(&placement.offer.project_id)?;
    let launch =
        tokio::time::timeout(Duration::from_secs(30), project.plan_worker(placement)).await??;
    let Some(launch) = launch else {
        return Err(anyhow::anyhow!(
            "no compatible CUDA image for the replacement"
        ));
    };
    let (reports, mut events) = mpsc::unbounded_channel();
    let Some((record, request)) =
        open_worker_slot(app, launch, &placement.offer, reports, cloud, Some(active)).await?
    else {
        return Ok(());
    };
    let context = Candidate::new(cloud, &placement.offer, active);
    let result = run_worker(
        app,
        project.as_ref(),
        cloud.provider.name(),
        request,
        &mut events,
        Some(context),
    )
    .await;
    finish_gpu(app, record, events, &result).await
}

pub(super) fn can_launch(
    app: &App,
    cloud: &Arc<Installation>,
    active_id: Uuid,
    offer: &Offer,
) -> Result<bool> {
    let ready = app.ready.borrow().clone();
    let active = app.slot.lock().unwrap();
    if !needed(app)
        || active.as_ref().is_none_or(|slot| {
            slot.record.id != active_id || slot.stop_requested || !slot.connected
        })
        || ready.as_ref().is_none_or(|worker| {
            worker.id != active_id
                || !worker.planned_drain.load(Ordering::Acquire)
                || !worker.can_accept()
        })
        || app.candidate.lock().unwrap().is_some()
        || !app.draining.lock().unwrap().is_empty()
        || app.store.cleanup_blocks_launch()?
    {
        return Ok(false);
    }
    let Some(active_offer) = app
        .store
        .worker_summary(active_id)?
        .map(|record| record.offer)
    else {
        return Ok(false);
    };
    eligible(
        app,
        cloud,
        &active_offer,
        offer,
        true,
        &app.migration.lock().unwrap(),
    )
}

#[derive(Clone, Copy)]
pub(super) struct Candidate<'a> {
    cloud: &'a Arc<Installation>,
    offer: &'a Offer,
    replacing: Uuid,
}

pub(super) enum Progress {
    Waiting,
    Cancelled,
    Promoted(Instant),
}

impl<'a> Candidate<'a> {
    pub(super) fn new(cloud: &'a Arc<Installation>, offer: &'a Offer, replacing: Uuid) -> Self {
        Self {
            cloud,
            offer,
            replacing,
        }
    }

    pub(super) async fn advance(
        self,
        app: &Shared,
        id: Uuid,
        ready: Option<&Arc<Worker>>,
        began: Instant,
    ) -> Result<Progress> {
        let installed = app.installed.lock().await;
        let admission = app.benchmark.lock().unwrap();
        let mut active = app.slot.lock().unwrap();
        let mut candidate = app.candidate.lock().unwrap();
        let keep_online = needed(app);
        let idle_since = admission.idle_since.filter(|since| {
            active.is_some()
                && since.elapsed() < Duration::from_secs(*app.idle_secs.lock().unwrap())
        });
        if !is_current(&installed, self.cloud)
            || app.budget.borrow().blocked()
            || app.paused.load(Ordering::Acquire)
            || (!keep_online && idle_since.is_none())
            || admission.current.is_some()
            || candidate
                .as_ref()
                .is_none_or(|slot| slot.record.id != id || slot.stop_requested)
            || active.as_ref().is_some_and(|slot| slot.stop_requested)
        {
            return Ok(Progress::Cancelled);
        }

        let mut migration = app.migration.lock().unwrap();
        if let Some(slot) = &*active {
            let Some(active_offer) = app
                .store
                .worker_summary(slot.record.id)?
                .map(|record| record.offer)
            else {
                return Ok(Progress::Cancelled);
            };
            if !eligible(
                app,
                self.cloud,
                &active_offer,
                self.offer,
                false,
                &migration,
            )? {
                return Ok(Progress::Cancelled);
            }
        }
        let Some(ready) = ready.filter(|worker| {
            candidate.as_ref().is_some_and(|slot| slot.connected) && worker.can_accept()
        }) else {
            return Ok(Progress::Waiting);
        };

        // Dispatch and settings changes take the admission lock. Once the old worker
        // stops accepting, every command already assigned to it precedes PlannedDrain.
        let old_worker = active.as_ref().and_then(|slot| {
            app.ready
                .borrow()
                .as_ref()
                .filter(|worker| {
                    worker.id == slot.record.id
                        && slot.connected
                        && worker.planned_drain.load(Ordering::Acquire)
                        && worker.can_accept()
                })
                .cloned()
        });
        if active.is_some() && old_worker.is_none() {
            return Ok(Progress::Waiting);
        }
        if crate::budget::check(app)?.blocked() {
            return Ok(Progress::Cancelled);
        }
        let elapsed_ms = began.elapsed().as_millis() as u64;
        let mut old_slot = None;
        let Some(published) = ready.while_accepting(|| -> Result<()> {
            app.store.transition_workers(
                old_worker.as_ref().map(|worker| worker.id),
                Some((id, elapsed_ms)),
            )?;
            old_slot = active.take();
            if let Some(worker) = &old_worker {
                worker.stop_accepting();
                crate::worker::prepare_handoff(app, worker.id);
            }
            *active = candidate.take();
            app.ready.send_replace(Some(ready.clone()));
            Ok(())
        }) else {
            return Ok(Progress::Waiting);
        };
        published?;
        {
            let mut status = app.status.lock().unwrap();
            status.placement = Some(serde_json::json!(self.offer));
            status.state = "ready".into();
            status.detail = None;
            status.retry_at_ms = None;
        }
        if let (Some(old_slot), Some(worker)) = (old_slot, old_worker) {
            let _ = old_slot.reports.0.send(SlotEvent::Migrated);
            app.draining.lock().unwrap().insert(worker.id, old_slot);
            let _ = worker.send.send(Command::PlannedDrain);
        }
        migration.complete(self.replacing);
        Ok(Progress::Promoted(if keep_online {
            Instant::now()
        } else {
            idle_since.unwrap_or_else(Instant::now)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        runtime::{finish_worker_role, launch_blocked, tests::loopback_installation},
        store::workers::CANDIDATE_SLOT,
        tests::{TOKEN, TestDir, app},
        worker::{Slot, SlotRecord, SlotReports},
    };
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::json;
    use tower::ServiceExt;

    fn offers() -> (Offer, Offer) {
        let active = Offer {
            project_id: "fixture".into(),
            region: "loopback".into(),
            platform: "gpu-h100-sxm".into(),
            preset: "single".into(),
            gpu: "H100".into(),
            count: 1,
            vram_gb_per_gpu: 96,
            gpu_hour_microusd: 600_000,
        };
        let replacement = Offer {
            platform: "gpu-h200-sxm".into(),
            gpu: "H200".into(),
            gpu_hour_microusd: 1_000_000,
            ..active.clone()
        };
        (active, replacement)
    }

    fn observe(
        app: &App,
        cloud: &Arc<Installation>,
        offers: &(Offer, Offer),
        current_price: Option<u64>,
    ) {
        app.migration.lock().unwrap().observe(
            cloud,
            Instant::now(),
            &Inventory {
                market_quotes: current_price
                    .into_iter()
                    .map(|price| MarketQuote {
                        region: offers.0.region.clone(),
                        platform: offers.0.platform.clone(),
                        gpu_hour_microusd: price,
                    })
                    .collect(),
                placements: vec![Placement {
                    offer: offers.1.clone(),
                    subnet_id: "fixture".into(),
                }],
                ..Inventory::default()
            },
        );
    }

    #[tokio::test(start_paused = true)]
    async fn uses_two_fresh_market_quotes_and_accepts_exactly_twenty_percent() {
        let dir = TestDir::new();
        let app = app(&dir);
        let offers = offers();
        let cloud = loopback_installation(&offers.0);
        Scores::from_values(
            [
                (offers.0.platform.clone(), 1.0),
                (offers.1.platform.clone(), 1.0),
            ]
            .into(),
        )
        .unwrap()
        .save(&app.store)
        .unwrap();
        observe(&app, &cloud, &offers, Some(1_199_999));
        observe(&app, &cloud, &offers, Some(1_200_000));
        assert!(select(&app, &cloud, &offers.0).unwrap().is_none());
        observe(&app, &cloud, &offers, Some(1_200_000));
        let chosen = select(&app, &cloud, &offers.0).unwrap().unwrap();
        assert_eq!(chosen.offer.platform, offers.1.platform);

        observe(&app, &cloud, &offers, None);
        assert!(select(&app, &cloud, &offers.0).unwrap().is_none());
        observe(&app, &cloud, &offers, Some(1_200_000));
        observe(&app, &cloud, &offers, Some(1_200_000));
        tokio::time::advance(QUOTE_MAX_AGE + Duration::from_secs(1)).await;
        assert!(select(&app, &cloud, &offers.0).unwrap().is_none());
    }

    fn register(
        app: &App,
        offer: &Offer,
        candidate: bool,
    ) -> (
        SlotRecord,
        Arc<Worker>,
        mpsc::UnboundedReceiver<SlotEvent>,
        mpsc::UnboundedReceiver<Command>,
    ) {
        let record = SlotRecord {
            id: Uuid::new_v4(),
            project: offer.project_id.clone(),
            staging: false,
        };
        let (reports, events) = mpsc::unbounded_channel();
        let (commands, output) = mpsc::unbounded_channel();
        let slot = Slot {
            record: record.clone(),
            token: TOKEN.into(),
            reports: SlotReports(reports),
            connected: true,
            stop_requested: false,
            generation: 1,
            control: None,
        };
        let worker = Arc::new(Worker::new(record.id, commands));
        worker.planned_drain.store(true, Ordering::Release);
        if candidate {
            app.store
                .start_worker_in_slot(CANDIDATE_SLOT, record.id, &record, "fixture", offer, None)
                .unwrap();
            *app.candidate.lock().unwrap() = Some(slot);
        } else {
            app.store
                .start_spot_worker(record.id, &record, "fixture", offer, None)
                .unwrap();
            app.store.worker_ready(record.id, 100).unwrap();
            *app.slot.lock().unwrap() = Some(slot);
            app.ready.send_replace(Some(worker.clone()));
        }
        (record, worker, events, output)
    }

    #[tokio::test]
    async fn dispatches_on_the_old_worker_until_cutover_and_accounts_for_two_drains() {
        let dir = TestDir::new();
        let app = app(&dir);
        let offers = offers();
        let cloud = loopback_installation(&offers.0);
        *app.installed.lock().await = Some(cloud.clone());
        observe(&app, &cloud, &offers, Some(1_200_000));
        let (old_record, old, mut old_events, mut old_commands) = register(&app, &offers.0, false);
        let (new_record, new, _, mut new_commands) = register(&app, &offers.1, true);
        let replacement = Candidate {
            cloud: &cloud,
            offer: &offers.1,
            replacing: old_record.id,
        };
        let began = Instant::now();
        let mut published = app.ready.subscribe();
        let router = crate::http::public_router(app.clone());
        let prompt = || {
            Request::post("/v1/responses")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(Body::from(
                    json!({"model":"inferic","input":"fixture","stream":true}).to_string(),
                ))
                .unwrap()
        };

        let first = router.clone().oneshot(prompt()).await.unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), old_commands.recv())
                .await
                .unwrap(),
            Some(Command::Infer { .. })
        ));
        assert!(matches!(
            replacement
                .advance(&app, new_record.id, None, began)
                .await
                .unwrap(),
            Progress::Waiting
        ));
        new.online(false);
        assert!(matches!(
            replacement
                .advance(&app, new_record.id, Some(&new), began)
                .await
                .unwrap(),
            Progress::Waiting
        ));
        assert!(!published.has_changed().unwrap());
        new.online(true);

        assert!(matches!(
            replacement
                .advance(&app, new_record.id, Some(&new), began)
                .await
                .unwrap(),
            Progress::Promoted(_)
        ));
        published.changed().await.unwrap();
        assert_eq!(
            published.borrow_and_update().as_ref().unwrap().id,
            new_record.id
        );
        assert!(!old.can_accept());
        assert!(matches!(
            old_commands.recv().await,
            Some(Command::PlannedDrain)
        ));
        assert!(matches!(old_events.recv().await, Some(SlotEvent::Migrated)));
        assert_eq!(
            app.store.get::<SlotRecord>("slot").unwrap().unwrap().id,
            new_record.id
        );
        assert!(
            app.store
                .get::<SlotRecord>(CANDIDATE_SLOT)
                .unwrap()
                .is_none()
        );
        assert!(
            app.store
                .worker_unattributed_shutdown(old_record.id)
                .unwrap()
                .is_none()
        );

        let second = router.oneshot(prompt()).await.unwrap();
        assert_eq!(second.status(), StatusCode::OK);
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), new_commands.recv())
                .await
                .unwrap(),
            Some(Command::Infer { .. })
        ));
        assert!(finish_worker_role(&app, &new_record, &Ok("preempting"), "preempting").unwrap());
        assert!(launch_blocked(&app).unwrap());
        assert_eq!(app.store.retiring_worker_leases().unwrap().len(), 2);
        drop((first, second));
    }

    #[tokio::test]
    async fn failed_replacement_preserves_the_active_worker_and_queues_cleanup() {
        let dir = TestDir::new();
        let app = app(&dir);
        let offers = offers();
        let cloud = loopback_installation(&offers.0);
        *app.installed.lock().await = Some(cloud.clone());
        observe(&app, &cloud, &offers, Some(1_200_000));
        let (old_record, old, _, mut old_commands) = register(&app, &offers.0, false);
        let (new_record, _, events, _commands) = register(&app, &offers.1, true);
        finish_gpu(
            &app,
            new_record.clone(),
            events,
            &Err(anyhow::anyhow!("no capacity")),
        )
        .await
        .unwrap();
        assert_eq!(app.ready.borrow().as_ref().unwrap().id, old_record.id);
        assert!(old.can_accept());
        assert!(old_commands.try_recv().is_err());
        assert!(app.candidate.lock().unwrap().is_none());
        assert!(
            app.store
                .get::<SlotRecord>(CANDIDATE_SLOT)
                .unwrap()
                .is_none()
        );
        assert_eq!(app.store.worker_cleanup().unwrap()[0].0.id, new_record.id);
        assert!(launch_blocked(&app).unwrap());
    }
    #[tokio::test]
    async fn uses_the_candidate_after_preemption_and_reconciles_both_leases_on_restart() {
        let dir = TestDir::new();
        let app = app(&dir);
        let offers = offers();
        let cloud = loopback_installation(&offers.0);
        *app.installed.lock().await = Some(cloud.clone());
        let (old, _, _events, _commands) = register(&app, &offers.0, false);
        let (ready_record, ready, _events, _commands) = register(&app, &offers.1, true);
        app.demand.store(1, Ordering::Release);
        assert!(finish_worker_role(&app, &old, &Ok("preempting"), "preempting").unwrap());
        assert!(app.ready.borrow().is_none());
        let candidate = Candidate::new(&cloud, &offers.1, old.id);
        let promoted = candidate
            .advance(&app, ready_record.id, Some(&ready), Instant::now())
            .await
            .unwrap();
        assert!(matches!(promoted, Progress::Promoted(_)));
        assert_eq!(app.ready.borrow().as_ref().unwrap().id, ready_record.id);

        app.ready.send_replace(None);
        app.slot.lock().unwrap().take();
        app.draining.lock().unwrap().clear();
        app.demand.store(0, Ordering::Release);
        crate::runtime::tick(&app, &mut None).await.unwrap();
        let ids: std::collections::HashSet<_> = app
            .store
            .worker_cleanup()
            .unwrap()
            .into_iter()
            .map(|(record, _, _, _)| record.id)
            .collect();
        assert_eq!(ids, [old.id, ready_record.id].into_iter().collect());
        assert!(app.store.retiring_worker_leases().unwrap().is_empty());
        assert!(app.store.get::<SlotRecord>("slot").unwrap().is_none());
        assert!(launch_blocked(&app).unwrap());
    }
}
