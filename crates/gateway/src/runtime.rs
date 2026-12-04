pub(crate) mod migration;

use crate::store::{
    WorkerEnd, spot_penalties,
    workers::{CANDIDATE_SLOT, draining_key},
};
use crate::{
    app::{Shared, record_spot},
    worker::{self, Slot, SlotEvent, SlotRecord, SlotReports},
};
use anyhow::{Context, Result, anyhow, ensure};
use futures::{StreamExt, stream};
use inferic_artifacts as artifacts;
use inferic_installer as installer;
use inferic_protocol::{HandoffSettings, PhaseStatus, StageStep, WorkerMode, WorkerPhase};
use inferic_provider::{ComputeProject, InstanceRequest, Launch, Offer, Status};
use serde_json::json;
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep},
};
use uuid::Uuid;

const STARTUP_RECONNECT_GRACE: Duration = Duration::from_secs(60);
pub(crate) const ALLOCATION_TIMEOUT_SETTING: &str = "allocation_timeout_secs";
pub(crate) const HANDOFF_SETTING: &str = "worker_handoff";
pub(crate) const DEFAULT_ALLOCATION_TIMEOUT_SECS: u64 = 120;
// Cold Qwen4 startup includes VM boot, the Hugging Face transfer,
// and compilation after the last shard has been verified.
pub(crate) const WORKER_STARTUP_TIMEOUT_SECS: u64 = 18 * 60;

pub async fn install(app: Shared, input: installer::NebiusSetup) -> Result<()> {
    ensure!(
        app.demand.load(Ordering::Acquire) == 0,
        "wait for active requests before installing"
    );
    ensure!(
        app.slot.lock().unwrap().is_none()
            && app.candidate.lock().unwrap().is_none()
            && app.draining.lock().unwrap().is_empty()
            && app.store.worker_cleanup()?.is_empty(),
        "wait for the current worker to stop before installing"
    );
    if let Some(previous) = app
        .store
        .unseal::<installer::NebiusSetup>(&app.encryption_key, "provider")?
    {
        ensure!(
            previous.bucket_project == input.bucket_project,
            "this installation already owns a bucket in a different project"
        );
    }
    worker::require_worker_binary().await?;
    let cloud = Arc::new(installer::connect(app.owner, input.clone()).await?);
    let inventory = cloud.inventory().await?;
    let mut installed = app.installed.lock().await;
    app.store.seal(&app.encryption_key, "provider", &input)?;
    app.status
        .lock()
        .unwrap()
        .update_offers(cloud.provider.name(), &inventory);
    *installed = Some(cloud);
    app.checkpoints_ready.store(false, Ordering::Release);
    app.staging_requested.store(true, Ordering::Release);
    app.wake.notify_one();
    Ok(())
}

fn is_current(
    installed: &Option<Arc<installer::Installation>>,
    cloud: &Arc<installer::Installation>,
) -> bool {
    installed
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, cloud))
}

async fn publish_current_offers(
    app: &Shared,
    cloud: &Arc<installer::Installation>,
    inventory: &inferic_provider::Inventory,
) -> bool {
    let installed = app.installed.lock().await;
    if !is_current(&installed, cloud) {
        return false;
    }
    app.status
        .lock()
        .unwrap()
        .update_offers(cloud.provider.name(), inventory);
    true
}

pub async fn refresh_cloud_offers(app: &Shared, cloud: &Arc<installer::Installation>) {
    match cloud.inventory().await {
        Ok(inventory) => {
            publish_current_offers(app, cloud, &inventory).await;
        }
        Err(error) => tracing::debug!(%error, "could not refresh dashboard offers"),
    }
}

pub async fn refresh_offers(app: Shared) {
    let mut timer = tokio::time::interval(Duration::from_secs(60));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer.tick().await;
    loop {
        timer.tick().await;
        let Some(cloud) = app.installed.lock().await.clone() else {
            continue;
        };
        let sampled = Instant::now();
        match cloud.inventory().await {
            Ok(inventory) if publish_current_offers(&app, &cloud, &inventory).await => {
                app.migration
                    .lock()
                    .unwrap()
                    .observe(&cloud, sampled, &inventory);
            }
            Ok(_) => {}
            Err(error) => {
                app.migration.lock().unwrap().missed(&cloud);
                tracing::debug!(%error, "could not refresh dashboard offers");
            }
        }
    }
}

pub async fn supervise(app: Shared, initial: Option<installer::NebiusSetup>) {
    tokio::spawn(supervise_cleanup(app.clone()));
    tokio::spawn(migration::supervise(app.clone()));
    let mut pending_startup = initial;
    loop {
        if let Err(error) = tick(&app, &mut pending_startup).await {
            state(&app, "error", Some(format!("{error:#}")));
            sleep(Duration::from_secs(5)).await;
        }
        let next = app.status.lock().unwrap().retry_at_ms;
        let delay = next.map_or(Duration::from_secs(2), |when| {
            Duration::from_millis(
                when.saturating_sub(crate::store::benchmarks::utc_ms())
                    .max(0) as u64,
            )
        });
        tokio::select! {
            _ = app.wake.notified() => {}
            _ = sleep(delay) => {}
        }
    }
}

async fn tick(app: &Shared, pending_startup: &mut Option<installer::NebiusSetup>) -> Result<()> {
    if let Some(config) = pending_startup.as_ref() {
        let already_installed = app.installed.lock().await.is_some();
        if already_installed {
            *pending_startup = None;
        } else if app
            .installing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            state(app, "connecting", None);
            let cloud = match installer::connect(app.owner, config.clone()).await {
                Ok(cloud) => Arc::new(cloud),
                Err(error) => {
                    app.installing.store(false, Ordering::Release);
                    return Err(error);
                }
            };
            if let Ok(inventory) = cloud.inventory().await {
                app.status
                    .lock()
                    .unwrap()
                    .update_offers(cloud.provider.name(), &inventory);
            }
            *app.installed.lock().await = Some(cloud);
            *pending_startup = None;
            restore_artifact_staging(app)?;
        }
    }
    let Some(cloud) = app.installed.lock().await.clone() else {
        if app.status.lock().unwrap().state.is_empty() {
            state(app, "unconfigured", None);
        }
        return Ok(());
    };
    {
        let _admission = app.benchmark.lock().unwrap();
        let active = app.slot.lock().unwrap();
        let candidate = app.candidate.lock().unwrap();
        let draining = app.draining.lock().unwrap();
        for (key, orphan) in app.store.retiring_worker_leases()? {
            if !draining.contains_key(&orphan.id) {
                app.store.worker_releasing(
                    orphan.id,
                    "Gateway restarted during worker handoff",
                    WorkerEnd::Interrupted,
                )?;
                app.store.enqueue_worker_cleanup(&orphan, &key)?;
            }
        }
        if active.is_some() || candidate.is_some() {
            return Ok(());
        }
        if let Some(orphan) = app.store.get::<SlotRecord>(CANDIDATE_SLOT)? {
            app.store.worker_releasing(
                orphan.id,
                "Gateway restarted during replacement startup",
                WorkerEnd::Interrupted,
            )?;
            app.store.enqueue_worker_cleanup(&orphan, CANDIDATE_SLOT)?;
        }
    }
    if let Some(orphan) = app.store.get::<SlotRecord>("slot")? {
        if orphan.staging {
            let mut status = app.status.lock().unwrap();
            if status
                .staging
                .as_ref()
                .is_none_or(|staging| staging.failure.is_none())
            {
                status.staging_step(StageStep::ReleaseVm, None);
            }
        }
        if orphan.staging {
            cleanup(app, &cloud, &orphan).await?;
        } else {
            enqueue_cleanup(
                app,
                &orphan,
                "Gateway restarted while the worker was active",
                WorkerEnd::Interrupted,
            )?;
        }
    }
    if app.staging_requested.swap(false, Ordering::AcqRel) {
        let result = if app.manifest.lock().unwrap().is_none() {
            stage(app, &cloud).await
        } else {
            Ok(())
        };
        app.installing.store(false, Ordering::Release);
        if let Err(error) = result {
            let message = format!("{error:#}");
            let mut status = app.status.lock().unwrap();
            let phase_failed = status
                .staging
                .as_ref()
                .is_some_and(|run| run.failure.is_none());
            status.staging_failure(message.clone(), phase_failed);
            status.state = "install_failed".into();
            status.detail = Some(message);
            return Ok(());
        }
    }
    if app.manifest.lock().unwrap().is_none() {
        return Ok(());
    }
    if crate::budget::refresh(app)?.blocked {
        state(app, "spending_limit", None);
        return Ok(());
    }
    if !app.checkpoints_ready.load(Ordering::Acquire) {
        cloud.artifacts.ensure_checkpoint_expiry(app.owner).await.context(
            "configure checkpoint expiry in Object Storage; grant the storage key lifecycle read and write permissions"
        )?;
        app.checkpoints_ready.store(true, Ordering::Release);
    }
    if !app.needs_worker() {
        if app.paused.load(Ordering::Acquire) {
            if !app.draining.lock().unwrap().is_empty() || app.store.cleanup_blocks_launch()? {
                state(app, "cleaning_up", None);
            } else {
                state(app, "paused", None);
            }
        } else {
            state(app, "idle", None);
        }
        return Ok(());
    }
    if launch_blocked(app)? {
        state(
            app,
            "waiting_for_vm_stop",
            Some("Waiting for Nebius to confirm the previous VM has stopped".into()),
        );
        return Ok(());
    }
    worker::require_worker_binary().await?;
    state(app, "looking_for_spot", None);
    let mut inventory = cloud.inventory().await?;
    crate::gpu_scores::Scores::load(&app.store)?.rank(
        &mut inventory.placements,
        &app.store.spot_penalties(
            cloud.provider.name(),
            spot_penalties::Settings::load(&app.store)?,
        )?,
    );
    if !publish_current_offers(app, &cloud, &inventory).await {
        return Ok(());
    }
    if inventory.placements.is_empty() {
        capacity_wait(
            app,
            "No eligible spot offers match the worker settings",
            "no_eligible_offers",
            false,
            None,
        );
        return Ok(());
    }
    let mut launch_failed = false;
    let mut last_failed_worker = None;
    // Learn a fresh set on the next pass. One preset failure need not rule out its siblings.
    for candidate in inventory.placements {
        while launch_blocked(app)? {
            if !app.needs_worker() {
                return Ok(());
            }
            state(
                app,
                "waiting_for_vm_stop",
                Some("Waiting for Nebius to confirm the previous VM has stopped".into()),
            );
            tokio::select! {
                _ = app.wake.notified() => {}
                _ = sleep(Duration::from_secs(2)) => {}
            }
        }
        if !app.needs_worker() {
            break;
        }
        let offer = &candidate.offer;
        let project = cloud.provider.project(&offer.project_id)?;
        let placement = format!("{} · {}", offer.project_id, offer.gpu);
        let launch = match project.plan_worker(&candidate).await {
            Ok(Some(launch)) => launch,
            result => {
                launch_failed = true;
                record_attempt(
                    app,
                    &placement,
                    match result {
                        Err(ref error) => format!("{error:#}"),
                        _ => "no compatible CUDA image".into(),
                    },
                );
                continue;
            }
        };
        let (reports, mut events) = mpsc::unbounded_channel();
        let Some((record, request)) = open_slot(app, launch, offer, reports, &cloud).await? else {
            return Ok(());
        };
        let result = run_gpu(
            app,
            project.as_ref(),
            cloud.provider.name(),
            request,
            &mut events,
        )
        .await;
        finish_gpu(app, record.clone(), events, &result).await?;
        if matches!(&result, Ok("preempting" | "migrated")) {
            return Ok(());
        }
        if let Err(error) = result {
            launch_failed |= !app.store.worker_was_ready(record.id)?;
            last_failed_worker = Some(record.id);
            record_attempt(app, &placement, error.to_string());
        } else {
            return Ok(());
        }
    }
    if (launch_failed || last_failed_worker.is_some()) && app.needs_worker() {
        let (detail, reason) = if launch_failed {
            (
                "Eligible offers did not produce a ready worker",
                "offers_exhausted",
            )
        } else {
            ("The last ready worker was lost", "ready_worker_lost")
        };
        capacity_wait(app, detail, reason, launch_failed, last_failed_worker);
    }
    Ok(())
}

async fn open_slot(
    app: &Shared,
    launch: Launch,
    offer: &Offer,
    reports: mpsc::UnboundedSender<SlotEvent>,
    cloud: &Arc<installer::Installation>,
) -> Result<Option<(SlotRecord, InstanceRequest)>> {
    open_worker_slot(app, launch, offer, reports, cloud, None).await
}

async fn open_worker_slot(
    app: &Shared,
    launch: Launch,
    offer: &Offer,
    reports: mpsc::UnboundedSender<SlotEvent>,
    cloud: &Arc<installer::Installation>,
    replacement_for: Option<Uuid>,
) -> Result<Option<(SlotRecord, InstanceRequest)>> {
    let id = Uuid::new_v4();
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let record = SlotRecord {
        id,
        project: launch.project_id.clone(),
        staging: false,
    };
    let manifest = app.manifest.lock().unwrap().clone();
    let bootstrap = if let Some(manifest) = manifest {
        let path = worker::worker_binary_path();
        match tokio::time::timeout(
            Duration::from_secs(8),
            cloud
                .artifacts
                .prepare_bootstrap(app.owner, id, manifest, std::path::Path::new(&path)),
        )
        .await
        {
            Ok(Ok(bootstrap)) => Some(bootstrap),
            Ok(Err(error)) => {
                tracing::warn!(worker = %id, %error, "using gateway bootstrap after Object Storage publication failed");
                None
            }
            Err(_) => {
                tracing::warn!(worker = %id, "using gateway bootstrap after Object Storage publication timed out");
                None
            }
        }
    } else {
        None
    };
    // A settings save may finish during bootstrap preparation. Commit the launch
    // using the same installed-provider lock that the settings handler uses.
    let installed = app.installed.lock().await;
    let mut reservation = app.benchmark.lock().unwrap();
    if crate::budget::check(app)?.blocked() {
        return Ok(None);
    }
    let scheduled = app.scheduled_worker();
    if !is_current(&installed, cloud) || !app.needs_worker() {
        return Ok(None);
    }
    if let Some(active) = replacement_for {
        if reservation.current.is_some() || !migration::can_launch(app, cloud, active, offer)? {
            return Ok(None);
        }
    } else if app.slot.lock().unwrap().is_some()
        || app.candidate.lock().unwrap().is_some()
        || launch_blocked(app)?
    {
        return Ok(None);
    }
    let capacity = app.capacity.lock().unwrap().worker;
    let context = app
        .inference
        .lock()
        .unwrap()
        .limits(capacity)
        .context_window;
    let cloud_init = installer::bootstrap::user_data(
        &app.origin,
        id,
        &token,
        WorkerMode::Infer,
        capacity,
        context,
        *app.handoff.lock().unwrap(),
        bootstrap,
    )?;
    let trigger = if scheduled || app.startup_warm_active() {
        None
    } else {
        reservation.cold_start_request
    };
    let slot = Slot {
        record: record.clone(),
        token,
        reports: SlotReports(reports),
        connected: false,
        stop_requested: false,
        generation: 0,
        control: None,
    };
    if let Some(active) = replacement_for {
        app.store.start_worker_in_slot(
            CANDIDATE_SLOT,
            id,
            &record,
            cloud.provider.name(),
            offer,
            None,
        )?;
        *app.candidate.lock().unwrap() = Some(slot);
        record_spot(app.store.worker_log(
            id,
            "migration",
            &format!("Starting replacement for worker {active}"),
            None,
            None,
        ));
    } else {
        app.store
            .start_spot_worker(id, &record, cloud.provider.name(), offer, trigger)?;
        reservation.cold_start_request = None;
        *app.slot.lock().unwrap() = Some(slot);
        let mut status = app.status.lock().unwrap();
        status.placement = Some(json!(offer));
        status.state = "allocating".into();
        status.detail = None;
    }
    Ok(Some((
        record,
        InstanceRequest {
            id,
            launch,
            cloud_init,
            boot_disk_gib: installer::BOOT_DISK_GIB,
            minimum_vram_gb: installer::MINIMUM_VRAM_GB,
        },
    )))
}

fn launch_blocked(app: &Shared) -> Result<bool> {
    Ok(app.draining.lock().unwrap().len() >= 2 || app.store.cleanup_blocks_launch()?)
}

fn enqueue_cleanup(app: &Shared, record: &SlotRecord, reason: &str, end: WorkerEnd) -> Result<()> {
    let mut active = app.slot.lock().unwrap();
    let mut candidate = app.candidate.lock().unwrap();
    let (slot, key) = if candidate
        .as_ref()
        .is_some_and(|slot| slot.record.id == record.id)
    {
        (&mut *candidate, CANDIDATE_SLOT)
    } else {
        (&mut *active, "slot")
    };
    app.store.worker_releasing(record.id, reason, end)?;
    app.store.enqueue_worker_cleanup(record, key)?;
    app.ready.send_if_modified(|ready| {
        if ready.as_ref().is_some_and(|worker| worker.id == record.id) {
            ready.take();
            true
        } else {
            false
        }
    });
    if slot
        .as_ref()
        .is_some_and(|slot| slot.record.id == record.id)
        && let Some(control) = slot.take().and_then(|slot| slot.control)
    {
        control.disconnect();
    }
    Ok(())
}

pub(super) async fn finish_gpu(
    app: &Shared,
    record: SlotRecord,
    events: mpsc::UnboundedReceiver<SlotEvent>,
    result: &Result<&'static str>,
) -> Result<()> {
    let outcome = match result {
        Ok(reason) => (*reason).to_owned(),
        Err(error) => format!("{error:#}"),
    };
    crate::benchmarks::worker_lost(app, record.id, &outcome);
    loop {
        let finish = {
            let _admission = app.benchmark.lock().unwrap();
            finish_worker_role(app, &record, result, &outcome)
        };
        match finish {
            Ok(true) => {
                await_handoff(app, record, events, result);
                break;
            }
            Ok(false) => break,
            Err(error) => {
                tracing::warn!(worker = %record.id, %error, "worker lease cleanup will retry");
                sleep(Duration::from_secs(5)).await;
            }
        }
    }
    app.wake.notify_one();
    Ok(())
}

fn finish_worker_role(
    app: &Shared,
    record: &SlotRecord,
    result: &Result<&'static str>,
    outcome: &str,
) -> Result<bool> {
    if app.draining.lock().unwrap().contains_key(&record.id) {
        return Ok(true);
    }
    if matches!(result, Ok("Worker reached the idle timeout")) {
        let mut active = app.slot.lock().unwrap();
        let retiring = app
            .ready
            .borrow()
            .clone()
            .filter(|worker| worker.id == record.id);
        if let (Some(worker), Some(slot)) = (
            retiring,
            active
                .as_ref()
                .filter(|slot| slot.record.id == record.id && slot.connected),
        ) && slot.control.is_some()
        {
            app.store.transition_workers(Some(record.id), None)?;
            worker.stop_accepting();
            app.ready.send_replace(None);
            app.draining
                .lock()
                .unwrap()
                .insert(record.id, active.take().unwrap());
            let _ = worker.send.send(inferic_protocol::Command::IdleDrain);
            return Ok(true);
        }
    }
    if matches!(result, Ok("preempting")) {
        let mut active = app.slot.lock().unwrap();
        if active
            .as_ref()
            .is_some_and(|slot| slot.record.id == record.id)
        {
            app.store.transition_workers(Some(record.id), None)?;
            // No other worker is serving at this point. A viable candidate can take over.
            app.ready.send_replace(None);
            app.draining
                .lock()
                .unwrap()
                .insert(record.id, active.take().unwrap());
            return Ok(true);
        }
        drop(active);
        app.store.worker_shutdown_notice(record.id)?;
    }
    let end = if result.is_err() {
        WorkerEnd::Failed
    } else {
        WorkerEnd::Released
    };
    enqueue_cleanup(app, record, outcome, end)?;
    Ok(false)
}

async fn supervise_cleanup(app: Shared) {
    loop {
        let cloud = app.installed.lock().await.clone();
        if let Some(cloud) = cloud
            && let Err(error) = cleanup_pass(&app, &cloud).await
        {
            tracing::warn!(%error, "background worker cleanup will retry");
        }
        sleep(Duration::from_secs(3)).await;
    }
}

async fn cleanup_pass(app: &Shared, cloud: &installer::Installation) -> Result<()> {
    let mut pending = stream::iter(app.store.worker_cleanup()?)
        .map(|(record, vm_gone, provider_id, queued_at)| async move {
            let result = async {
                let project = cloud.provider.project(&record.project)?;
                cleanup_worker(app, project.as_ref(), record.id, vm_gone, provider_id.as_deref(), queued_at).await
            }.await;
            if let Err(error) = result {
                tracing::warn!(worker = %record.id, %error, "worker resources are still pending cleanup");
            }
            // Cleanup retries indefinitely, since giving up could leave a billable VM.
            // Alert after two minutes if the cleanup record is still pending.
            record_spot(app.store.notify_overdue_cleanup(record.id));

        }).buffer_unordered(4);
    while pending.next().await.is_some() {}
    Ok(())
}

async fn cleanup_worker(
    app: &Shared,
    project: &dyn ComputeProject,
    id: Uuid,
    vm_gone: bool,
    provider_id: Option<&str>,
    queued_at: u64,
) -> Result<()> {
    if !vm_gone && let Some(provider_id) = provider_id {
        match project.vm_inactive(id, provider_id).await {
            Ok(true) => {
                app.store.cleanup_vm_gone(id)?;
                app.wake.notify_one();
            }
            Ok(false) => {}
            Err(error) => tracing::debug!(worker = %id, %error, "could not confirm VM shutdown"),
        }
    }
    if let Some(provider_id) = provider_id
        && let Some(notice_at) = app.store.worker_unattributed_shutdown(id)?
        && !attribute_shutdown(app, project, id, provider_id, notice_at, queued_at).await?
    {
        return Ok(());
    }
    if project.terminate_instance(id, provider_id).await?
        && (vm_gone || provider_id.is_some() || crate::store::now().saturating_sub(queued_at) >= 60)
    {
        app.store.finish_spot_worker(id)?;
        app.wake.notify_one();
    }
    Ok(())
}

async fn attribute_shutdown(
    app: &Shared,
    project: &dyn ComputeProject,
    id: Uuid,
    provider_id: &str,
    notice_at: i64,
    queued_at: u64,
) -> Result<bool> {
    let evidence = tokio::time::timeout(
        Duration::from_secs(3),
        project.shutdown_evidence(provider_id, notice_at),
    )
    .await;
    let (level, diagnostic) = match evidence {
        Ok(Ok(Some(evidence))) => (
            if evidence.preempted {
                "preemption"
            } else {
                "provider_shutdown"
            },
            evidence.diagnostic,
        ),
        // A provider operation may only appear as the VM finishes stopping.
        // Revisit it on the next cleanup pass before deleting the instance.
        _ if crate::store::now().saturating_sub(queued_at) < 9 => return Ok(false),
        Ok(Ok(None)) => (
            "provider_shutdown",
            "Spot preemption remains unconfirmed. Nebius has no matching shutdown operation."
                .into(),
        ),
        _ => (
            "provider_shutdown",
            "Spot preemption remains unconfirmed. Nebius operation history was unavailable.".into(),
        ),
    };
    app.store.worker_log(id, level, &diagnostic, None, None)?;
    Ok(true)
}

async fn cleanup(app: &Shared, cloud: &installer::Installation, record: &SlotRecord) -> Result<()> {
    app.ready.send_replace(None);
    app.slot.lock().unwrap().take();
    state(app, "cleaning_up", None);
    release_resources(app, cloud, record).await
}

fn await_handoff(
    app: &Shared,
    record: SlotRecord,
    mut events: mpsc::UnboundedReceiver<SlotEvent>,
    result: &Result<&'static str>,
) {
    let timeout = HandoffSettings::GATEWAY_TIMEOUT_SECONDS;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let control = app
        .draining
        .lock()
        .unwrap()
        .get(&record.id)
        .and_then(|slot| slot.control.clone());
    if let Some(control) = &control {
        *control.handoff_deadline.lock().unwrap() = Some(deadline);
    }
    let planned = !matches!(result, Ok("preempting"));
    let app = app.clone();
    tokio::spawn(async move {
        let handoff = tokio::time::timeout_at(deadline, async {
            loop {
                match events.recv().await {
                    Some(SlotEvent::Handoff(outcome)) => {
                        break Ok(match outcome {
                            crate::worker::HandoffOutcome::Published => "GPU checkpoint published",
                            crate::worker::HandoffOutcome::NoActiveRequests => {
                                "Handoff completed with no active requests to recover"
                            }
                            crate::worker::HandoffOutcome::NoUsableCheckpoint => {
                                "Handoff completed without a GPU checkpoint"
                            }
                        });
                    }
                    Some(SlotEvent::Preempting) => {
                        record_spot(app.store.worker_shutdown_notice(record.id));
                    }
                    Some(SlotEvent::Failed(reason)) => break Err(reason),
                    // The authenticated HTTP handoff can still arrive after the socket closes.
                    Some(SlotEvent::Disconnected(_)) => {}
                    None => break Err("Worker connection ended during handoff".into()),
                    _ => {}
                }
            }
        })
        .await;
        if let Some(control) = control {
            *control.handoff_deadline.lock().unwrap() = None;
        }
        drop(events);
        let failed = if planned {
            WorkerEnd::Interrupted
        } else {
            WorkerEnd::Failed
        };
        let (outcome, end) = match handoff {
            Ok(Ok(outcome)) => (outcome.to_owned(), WorkerEnd::Released),
            Ok(Err(reason)) => (format!("Shutdown handoff interrupted · {reason}"), failed),
            Err(_) => (
                format!("Shutdown handoff timed out after {timeout} seconds"),
                failed,
            ),
        };
        let key = draining_key(record.id);
        loop {
            let release = (|| {
                app.store.worker_releasing(record.id, &outcome, end)?;
                app.store.enqueue_worker_cleanup(&record, &key)
            })();
            match release {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(worker = %record.id, %error, "draining worker cleanup will retry");
                    sleep(Duration::from_secs(5)).await;
                }
            }
        }
        app.draining.lock().unwrap().remove(&record.id);
        crate::worker::release_handoff_checkpoint(&app, record.id);
        app.wake.notify_one();
    });
}

async fn release_resources(
    app: &Shared,
    cloud: &installer::Installation,
    record: &SlotRecord,
) -> Result<()> {
    let project = cloud.provider.project(&record.project)?;
    let provider_id = app.store.worker_provider_id(record.id)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match project
            .terminate_instance(record.id, provider_id.as_deref())
            .await
        {
            Ok(true) => {
                if record.staging {
                    app.store.clear("slot")?;
                } else {
                    app.store.finish_spot_worker(record.id)?;
                }
                return Ok(());
            }
            Ok(false) => {}
            Err(error) if Instant::now() < deadline => {
                tracing::warn!(project = record.project, %error, "provider cleanup will retry");
            }
            Err(error) => {
                if !record.staging {
                    record_spot(app.store.worker_log(
                        record.id,
                        "warning",
                        &error.to_string(),
                        None,
                        None,
                    ));
                }
                return Err(error);
            }
        }
        if Instant::now() >= deadline {
            if !record.staging {
                record_spot(app.store.worker_log(
                    record.id,
                    "warning",
                    "provider cleanup is still pending",
                    None,
                    None,
                ));
            }
            return Err(anyhow!("provider cleanup is still pending"));
        }
        sleep(Duration::from_secs(3)).await;
    }
}

async fn stage(app: &Shared, cloud: &installer::Installation) -> Result<()> {
    {
        let mut status = app.status.lock().unwrap();
        status.staging = None;
        status.staging_step(StageStep::PrepareBucket, None);
    }
    state(app, "staging", None);
    worker::require_worker_binary().await?;
    cloud.staging()?.prepare_bucket().await?;
    cloud.artifacts.ensure_checkpoint_expiry(app.owner).await?;
    save_manifest(app, artifacts::Manifest::hugging_face()?)?;
    app.checkpoints_ready.store(true, Ordering::Release);
    finish_staging(app);
    Ok(())
}

fn finish_staging(app: &Shared) {
    let history = {
        let mut status = app.status.lock().unwrap();
        status.staging_step(StageStep::Ready, None);
        status.staging.clone()
    };
    if let Err(error) = app.store.put("staging_history", &history) {
        tracing::warn!(%error, "could not save artifact staging history");
    }
}

fn restore_artifact_staging(app: &Shared) -> Result<()> {
    let artifacts_missing = app.manifest.lock().unwrap().is_none();
    if artifacts_missing
        && !app
            .store
            .get::<bool>("object_storage_setup_required")?
            .unwrap_or(false)
    {
        app.staging_requested.store(true, Ordering::Release);
    } else {
        app.installing.store(false, Ordering::Release);
        if artifacts_missing {
            state(app, "object_storage_setup_required", None);
        }
    }
    Ok(())
}

fn save_manifest(app: &Shared, manifest: artifacts::Manifest) -> Result<()> {
    app.store.put("manifest", &manifest)?;
    app.store.clear("object_storage_setup_required")?;
    *app.manifest.lock().unwrap() = Some(manifest);
    Ok(())
}

async fn run_gpu(
    app: &Shared,
    project: &dyn ComputeProject,
    provider_name: &str,
    request: InstanceRequest,
    events: &mut mpsc::UnboundedReceiver<SlotEvent>,
) -> Result<&'static str> {
    run_worker(app, project, provider_name, request, events, None).await
}

async fn run_worker(
    app: &Shared,
    project: &dyn ComputeProject,
    provider_name: &str,
    request: InstanceRequest,
    events: &mut mpsc::UnboundedReceiver<SlotEvent>,
    mut replacement: Option<migration::Candidate<'_>>,
) -> Result<&'static str> {
    let began = Instant::now();
    let allocation_timeout_secs = *app.allocation_timeout_secs.lock().unwrap();
    let allocation_deadline = began + Duration::from_secs(allocation_timeout_secs);
    let boot_deadline = began + Duration::from_secs(WORKER_STARTUP_TIMEOUT_SECS);
    if app.budget.borrow().blocked() {
        return Ok("Worker released after spending limit");
    }
    // Let an in-flight create return its instance ID so cleanup can track it,
    // even if the budget changes while Nebius is creating resources.
    let instance =
        match tokio::time::timeout_at(allocation_deadline, project.start_worker(&request)).await {
            Ok(result) => result?,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "{provider_name} did not allocate within {allocation_timeout_secs} seconds"
                    )
                });
            }
        };
    record_spot(app.store.worker_allocated_id(request.id, &instance.id));
    let mut allocated = instance.status == Status::Ready;
    if allocated {
        record_spot(
            app.store
                .worker_booting(request.id, began.elapsed().as_millis() as u64),
        );
        if replacement.is_none() {
            serving_state(app, request.id, "booting", None);
        }
    }
    if app.budget.borrow().blocked() {
        return Ok("Worker released after spending limit");
    }
    ensure!(
        !matches!(instance.status, Status::ProvisioningFailed),
        "{}",
        instance
            .diagnostic
            .unwrap_or_else(|| format!("{provider_name} rejected the launch"))
    );
    let mut reconnect_deadline = None;
    let mut reconnect_attempt = 0;
    let mut boot_completed = false;
    let mut idle_since = None;
    let mut replacement_ready = None;
    let mut poll = tokio::time::interval(Duration::from_secs(5));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let id = request.id;
    let provider_id = instance.id.as_str();
    // Keep an in-flight provider poll across select iterations.
    let provider_status = stream::unfold(poll, |mut poll| async move {
        poll.tick().await;
        Some((project.get_instance(id, Some(provider_id)).await, poll))
    });
    tokio::pin!(provider_status);
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(SlotEvent::Connected(worker)) => {
                    if !boot_completed && app.budget.borrow().blocked() {
                        return Ok("Worker released after spending limit");
                    }
                    if !boot_completed && Instant::now() >= boot_deadline {
                        return Err(anyhow!("worker did not become ready"));
                    }
                    let _admission = app.benchmark.lock().unwrap();
                    if app.draining.lock().unwrap().contains_key(&id) {
                        return Ok("migrated");
                    }
                    if app.paused.load(Ordering::Acquire) && app.demand.load(Ordering::Acquire) == 0 {
                        return Ok("Worker released after gateway pause");
                    }
                    allocated = true;
                    boot_completed = true;
                    reconnect_deadline = None;
                    if replacement.is_some() {
                        replacement_ready = Some(worker);
                    } else {
                        if !publish_ready(app, worker, began) {
                            return Ok("Startup warm request expired before the worker became ready");
                        }
                        idle_since = Some(Instant::now());
                    }
                }
                Some(SlotEvent::Migrated) => return Ok("migrated"),
                Some(SlotEvent::Preempting) => {
                    return Ok("preempting");
                }
                Some(SlotEvent::StopRequested) => {
                    if let Some(worker) = app.ready.borrow().as_ref().filter(|worker| worker.id == id) {
                        worker.stop_accepting();
                    }
                    return Ok("Worker stopped by an administrator");
                }
                Some(SlotEvent::Failed(error)) => return Err(anyhow!(error)),
                Some(SlotEvent::EngineRecovering) => {
                    idle_since = None;
                    replacement_ready = None;
                    reconnect_deadline = None;
                    if replacement.is_none() {
                        serving_state(app, id, "engine_recovering", Some("Restarting the inference engine on the current VM".into()));
                    }
                }
                Some(SlotEvent::ControlDetached(reason)) => {
                    app.ready.send_if_modified(|ready| {
                        if ready.as_ref().is_some_and(|worker| worker.id == id) {
                            ready.take();
                            true
                        } else { false }
                    });
                    idle_since = None;
                    replacement_ready = None;
                    reconnect_deadline = Some(Instant::now() + Duration::from_secs(inferic_protocol::control::ACTIVE_GRACE_SECS));
                    if replacement.is_none() {
                        serving_state(app, id, "reconnecting", Some(reason));
                    }
                }
                Some(SlotEvent::StartupDetached(reason)) => {
                    idle_since = None;
                    replacement_ready = None;
                    reconnect_deadline = Some(Instant::now() + STARTUP_RECONNECT_GRACE);
                    reconnect_attempt += 1;
                    record_spot(app.store.worker_phase(request.id, WorkerPhase {
                        key: format!("startup_reconnect_{reconnect_attempt}"),
                        title: "Reconnect worker control".into(),
                        status: PhaseStatus::Running,
                        elapsed_ms: 0,
                        measured_start_ms: None,
                        detail: Some(reason.clone()),
                        transfer: None,
                    }));
                    if replacement.is_none() {
                        serving_state(app, id, "reconnecting", Some(reason));
                    }
                }
                Some(SlotEvent::StartupAttached) => {
                    if let Some(deadline) = reconnect_deadline.take() {
                        record_spot(app.store.worker_phase(request.id, WorkerPhase {
                            key: format!("startup_reconnect_{reconnect_attempt}"),
                            title: "Reconnect worker control".into(),
                            status: PhaseStatus::Done,
                            elapsed_ms: (deadline - STARTUP_RECONNECT_GRACE).elapsed().as_millis() as u64,
                            measured_start_ms: None,
                            detail: Some("Resumed startup on the same VM.".into()),
                            transfer: None,
                        }));
                    }
                    if replacement.is_none() {
                        serving_state(app, id, "booting", Some("Worker control connection restored".into()));
                    }
                }
                Some(SlotEvent::Disconnected(reason)) => {
                    let diagnostic = observe_disconnected_vm(app, project, provider_name, request.id, provider_id).await;
                    return Err(anyhow!(diagnostic.unwrap_or(reason)));
                }
                Some(SlotEvent::Handoff(_)) => return Err(anyhow!("Worker reported a handoff without a shutdown notice")),
                None => return Err(anyhow!("Worker connection ended without a disconnect report")),
            },
            observed = provider_status.next() => {
                if let Some(Ok(Some(instance))) = observed {
                    match instance.status {
                        Status::Ready if !allocated => {
                            allocated = true;
                            let elapsed_ms = began.elapsed().as_millis() as u64;
                            record_spot(app.store.worker_booting(request.id, elapsed_ms));
                            if reconnect_deadline.is_none() && replacement.is_none() {
                                serving_state(app, id, "booting", None);
                            }
                        }
                        Status::Stopped | Status::RuntimeError | Status::ProvisioningFailed => {
                            let reason = instance.diagnostic.unwrap_or_else(|| format!("{provider_name} reported VM status {:?}", instance.status));
                            record_spot(app.store.worker_log(request.id, "provider", &reason, None, None));
                            return Err(anyhow!(reason));
                        }
                        _ => {}
                    }
                }
            }
            _ = sleep(Duration::from_secs(1)) => {}
            _ = app.wake.notified() => {}
        }
        let budget_blocked = app.budget.borrow().blocked();
        if budget_blocked && !boot_completed {
            return Ok("Worker released after spending limit");
        }
        ensure!(
            allocated || Instant::now() < allocation_deadline,
            "{provider_name} did not allocate within {allocation_timeout_secs} seconds"
        );
        ensure!(
            boot_completed || Instant::now() < boot_deadline,
            "worker did not become ready"
        );
        if reconnect_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            let diagnostic =
                observe_disconnected_vm(app, project, provider_name, request.id, provider_id).await;
            return Err(anyhow!(diagnostic.unwrap_or_else(|| {
                "Worker control reconnect window expired".into()
            })));
        }
        if let Some(candidate) = replacement {
            ensure!(
                Instant::now() < boot_deadline,
                "replacement worker startup or cutover timed out"
            );
            match candidate
                .advance(app, id, replacement_ready.as_ref(), began)
                .await?
            {
                migration::Progress::Waiting => continue,
                migration::Progress::Cancelled => {
                    return Ok("Planned migration cancelled before cutover");
                }
                migration::Progress::Promoted(since) => {
                    replacement = None;
                    replacement_ready = None;
                    idle_since = Some(since);
                }
            }
        }
        let reservation = app.benchmark.lock().unwrap();
        if app.draining.lock().unwrap().contains_key(&id) {
            return Ok("migrated");
        }
        let demand = app.demand.load(Ordering::Acquire);
        let mut idle_deadline = None;
        let reason = if budget_blocked {
            // A benchmark does not keep a worker alive past the spending limit.
            if demand == 0 {
                Some("Worker released after spending limit")
            } else {
                state(app, "spending_limit_draining", None);
                None
            }
        } else if demand == 0 && app.paused.load(Ordering::Acquire) {
            Some("Worker released after gateway pause")
        } else if let Some(since) = &mut idle_since {
            if demand > 0 || reservation.current.is_some() || app.scheduled_worker() {
                *since = Instant::now();
                None
            } else if let Some(deadline) = app.startup_warm_deadline() {
                idle_deadline = Some(deadline);
                (Instant::now() >= deadline).then_some("Worker reached the startup warm timeout")
            } else {
                let last_active = reservation
                    .idle_since
                    .map_or(*since, |released| (*since).max(released));
                let limit = Duration::from_secs(*app.idle_secs.lock().unwrap());
                idle_deadline = Some(last_active + limit);
                (last_active.elapsed() >= limit).then_some("Worker reached the idle timeout")
            }
        } else if demand == 0
            && !app.scheduled_worker()
            && app
                .startup_warm_deadline()
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            Some("Startup warm request expired before the worker became ready")
        } else {
            None
        };
        app.metrics
            .idle_deadline(id, idle_deadline.filter(|_| reason.is_none()));
        if let Some(reason) = reason {
            if let Some(worker) = app.ready.borrow().as_ref() {
                worker.stop_accepting();
            }
            return Ok(reason);
        }
    }
}

// The caller holds the admission lock so accepted requests and a ready publication
// observe the same warm lease state.
fn publish_ready(app: &Shared, worker: Arc<worker::Worker>, began: Instant) -> bool {
    let now = Instant::now();
    {
        let mut warm = app.startup_warm.lock().unwrap();
        if let Some(lease) = *warm {
            let seconds = *app.startup_warm_secs.lock().unwrap();
            if lease.deadline(seconds) <= now {
                if !app.scheduled_worker() {
                    return false;
                }
                *warm = None;
            } else if matches!(lease, crate::startup_warm::Warm::Starting(_)) {
                *warm = Some(crate::startup_warm::Warm::Ready(now));
            }
        }
    }
    record_spot(
        app.store
            .worker_ready(worker.id, (now - began).as_millis() as u64),
    );
    app.ready.send_replace(Some(worker));
    state(app, "ready", None);
    true
}

async fn observe_disconnected_vm(
    app: &Shared,
    project: &dyn ComputeProject,
    provider: &str,
    id: Uuid,
    provider_id: &str,
) -> Option<String> {
    // Give the guest exit report and provider state transition time to arrive before deletion.
    let observation = tokio::time::timeout(Duration::from_secs(5), async {
        sleep(Duration::from_secs(2)).await;
        project.get_instance(id, Some(provider_id)).await
    })
    .await;
    let (evidence, terminal) = match observation {
        Ok(Ok(Some(instance))) => (
            instance
                .diagnostic
                .unwrap_or_else(|| match instance.status {
                    Status::Ready => format!(
                        "{provider} still reported the VM running after the connection dropped"
                    ),
                    status => format!("{provider} reported VM status {status:?}"),
                }),
            matches!(
                instance.status,
                Status::Stopped | Status::RuntimeError | Status::ProvisioningFailed
            ),
        ),
        Ok(Ok(None)) => (
            format!("{provider} could no longer find the VM before cleanup"),
            false,
        ),
        Ok(Err(error)) => (
            format!("{provider} VM status check failed · {error}"),
            false,
        ),
        Err(_) => (
            format!("{provider} VM status check timed out before cleanup"),
            false,
        ),
    };
    record_spot(app.store.worker_log(id, "provider", &evidence, None, None));
    terminal.then_some(evidence)
}

fn capacity_wait(
    app: &Shared,
    detail: &str,
    reason: &str,
    provisioning: bool,
    worker: Option<Uuid>,
) {
    let _admission = app.benchmark.lock().unwrap();
    if app.budget.borrow().blocked() {
        return;
    }
    if app.needs_worker() && app.ready.borrow().is_none() {
        record_spot(app.store.capacity_unavailable(reason, provisioning, worker));
    }
    let mut status = app.status.lock().unwrap();
    status.state = "waiting_for_capacity".into();
    status.detail = Some(detail.into());
    status.retry_at_ms = Some(crate::store::benchmarks::utc_ms() + 5_000);
}

fn serving_state(app: &Shared, id: Uuid, name: &str, detail: Option<String>) {
    let _admission = app.benchmark.lock().unwrap();
    if !app.draining.lock().unwrap().contains_key(&id) {
        state(app, name, detail);
    }
}

fn state(app: &Shared, name: &str, detail: Option<String>) {
    let mut status = app.status.lock().unwrap();
    status.state = name.into();
    status.detail = detail;
    status.retry_at_ms = None;
}

fn record_attempt(app: &Shared, project: &str, reason: String) {
    let mut status = app.status.lock().unwrap();
    if status.attempts.len() == 24 {
        status.attempts.remove(0);
    }
    status.attempts.push(format!("{project}: {reason}"));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tests::{TestDir, app};

    #[test]
    fn resetting_artifact_setup_waits_for_operator_without_restaging() {
        let dir = TestDir::new();
        let app = app(&dir);
        *app.manifest.lock().unwrap() = None;
        app.store
            .put("object_storage_setup_required", &true)
            .unwrap();
        app.installing.store(true, Ordering::Release);
        restore_artifact_staging(&app).unwrap();
        assert!(!app.staging_requested.load(Ordering::Acquire));
        assert!(!app.installing.load(Ordering::Acquire));
        assert_eq!(
            app.status.lock().unwrap().state,
            "object_storage_setup_required"
        );

        app.store.clear("object_storage_setup_required").unwrap();
        restore_artifact_staging(&app).unwrap();
        assert!(app.staging_requested.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn failed_startup_keeps_the_saved_provider_setup_for_retry() {
        let dir = TestDir::new();
        let app = app(&dir);
        let mut config = Some(installer::NebiusSetup {
            credentials: String::new(),
            anchor_project: String::new(),
            bucket_project: String::new(),
            s3_access_key: String::new(),
            s3_secret_key: String::new(),
            max_gpu_hour_cents: 0,
            allowed_regions: Vec::new(),
        });
        for _ in 0..2 {
            assert!(tick(&app, &mut config).await.is_err());
            assert!(config.is_some());
            assert!(!app.installing.load(Ordering::Acquire));
        }
    }

    struct OfferScan {
        placement: inferic_provider::Placement,
        started: tokio::sync::Notify,
        ready: tokio::sync::Notify,
    }

    impl inferic_provider::Provider for OfferScan {
        fn name(&self) -> &'static str {
            "fixture"
        }

        fn inventory(&self, _: u32) -> inferic_provider::Request<'_, inferic_provider::Inventory> {
            Box::pin(async {
                self.started.notify_one();
                self.ready.notified().await;
                Ok(inferic_provider::Inventory {
                    placements: vec![self.placement.clone()],
                    ..Default::default()
                })
            })
        }

        fn project(&self, _: &str) -> Result<Box<dyn ComputeProject>> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn stale_placement_policy_cannot_publish_offers_or_commit_a_launch() {
        let dir = TestDir::new();
        let app = app(&dir);
        *app.manifest.lock().unwrap() = None;
        app.demand.store(1, Ordering::Release);
        let artifacts = Arc::new(
            installer::ArtifactStore::new(
                "fixture".into(),
                "eu-north1".into(),
                "storage.example.test".into(),
                "fixture".into(),
                "fixture".into(),
            )
            .unwrap(),
        );
        let provider = |region: &str, price| {
            Arc::new(OfferScan {
                placement: inferic_provider::Placement {
                    offer: Offer {
                        project_id: "project-fixture".into(),
                        region: region.into(),
                        platform: "gpu-h200-sxm".into(),
                        preset: "fixture".into(),
                        gpu: "H200".into(),
                        count: 1,
                        vram_gb_per_gpu: 141,
                        gpu_hour_microusd: price,
                    },
                    subnet_id: "subnet-fixture".into(),
                },
                started: Default::default(),
                ready: Default::default(),
            })
        };
        let old_policy = provider("eu-north1", 1_000_000);
        let new_policy = provider("eu-north2", 500_000);
        let installation = |provider: Arc<OfferScan>| {
            Arc::new(installer::Installation {
                provider,
                artifacts: artifacts.clone(),
                bucket_project: "project-fixture".into(),
            })
        };
        let old = installation(old_policy.clone());
        let new = installation(new_policy.clone());
        *app.installed.lock().await = Some(old.clone());

        let stale_scan = tokio::spawn({
            let app = app.clone();
            let old = old.clone();
            async move { refresh_cloud_offers(&app, &old).await }
        });
        old_policy.started.notified().await;
        *app.installed.lock().await = Some(new.clone());
        new_policy.ready.notify_one();
        refresh_cloud_offers(&app, &new).await;
        old_policy.ready.notify_one();
        stale_scan.await.unwrap();

        let offers = serde_json::to_value(&app.status.lock().unwrap().offers).unwrap();
        assert_eq!(offers.as_array().unwrap().len(), 1);
        assert_eq!(offers[0]["region"], "eu-north2");
        assert_eq!(offers[0]["gpu_hour_microusd"], 500_000);

        let (reports, _) = mpsc::unbounded_channel();
        let stale = open_slot(
            &app,
            instance_request().launch,
            &old_policy.placement.offer,
            reports,
            &old,
        )
        .await
        .unwrap();
        assert!(stale.is_none());
        assert!(app.slot.lock().unwrap().is_none());
    }

    #[derive(Default)]
    struct SlowProvider(tokio::sync::Notify, bool);

    impl ComputeProject for SlowProvider {
        fn plan_worker<'a>(
            &'a self,
            _: &'a inferic_provider::Placement,
        ) -> inferic_provider::Request<'a, Option<Launch>> {
            unreachable!()
        }

        fn plan_staging(&self) -> inferic_provider::Request<'_, Launch> {
            unreachable!()
        }

        fn prepare_artifact_bucket<'a>(&'a self, _: &'a str) -> inferic_provider::Request<'a, ()> {
            unreachable!()
        }

        fn start_staging<'a>(
            &'a self,
            _: &'a InstanceRequest,
        ) -> inferic_provider::Request<'a, ()> {
            unreachable!()
        }

        fn start_worker<'a>(
            &'a self,
            _: &'a InstanceRequest,
        ) -> inferic_provider::Request<'a, inferic_provider::Instance> {
            Box::pin(async {
                Ok(inferic_provider::Instance {
                    id: "fixture".into(),
                    status: Status::Booting,
                    diagnostic: None,
                })
            })
        }

        fn get_instance<'a>(
            &'a self,
            _: Uuid,
            provider_id: Option<&'a str>,
        ) -> inferic_provider::Request<'a, Option<inferic_provider::Instance>> {
            Box::pin(async move {
                assert_eq!(provider_id, Some("fixture"));
                self.0.notify_one();
                std::future::pending().await
            })
        }

        fn vm_inactive<'a>(
            &'a self,
            _: Uuid,
            provider_id: &'a str,
        ) -> inferic_provider::Request<'a, bool> {
            Box::pin(async move {
                assert_eq!(provider_id, "fixture");
                Ok(true)
            })
        }

        fn shutdown_evidence<'a>(
            &'a self,
            provider_id: &'a str,
            _: i64,
        ) -> inferic_provider::Request<'a, Option<inferic_provider::ShutdownEvidence>> {
            Box::pin(async move {
                assert_eq!(provider_id, "fixture");
                Ok(self.1.then(|| inferic_provider::ShutdownEvidence {
                    preempted: true,
                    diagnostic: "Nebius recorded spot preemption · operation fixture".into(),
                }))
            })
        }

        fn terminate_instance<'a>(
            &'a self,
            _: Uuid,
            provider_id: Option<&'a str>,
        ) -> inferic_provider::Request<'a, bool> {
            Box::pin(async move {
                assert_eq!(provider_id, Some("fixture"));
                anyhow::bail!("disk cleanup timed out")
            })
        }
    }

    #[tokio::test]
    async fn confirmed_inactive_vm_allows_launch_while_disk_cleanup_retries() {
        let dir = TestDir::new();
        let app = app(&dir);
        let project = SlowProvider::default();
        let record = SlotRecord {
            id: Uuid::new_v4(),
            project: "fixture".into(),
            staging: false,
        };
        app.store.enqueue_worker_cleanup(&record, "slot").unwrap();
        assert!(app.store.cleanup_blocks_launch().unwrap());
        let error = cleanup_worker(
            &app,
            &project,
            record.id,
            false,
            Some("fixture"),
            crate::store::now(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "disk cleanup timed out");
        assert!(!app.store.cleanup_blocks_launch().unwrap());
        assert_eq!(app.store.worker_cleanup().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn cleanup_checks_shutdown_evidence_before_deleting_the_vm() {
        let dir = TestDir::new();
        let app = app(&dir);
        let offer = Offer {
            project_id: "fixture".into(),
            region: "fixture".into(),
            platform: "fixture".into(),
            preset: "fixture".into(),
            gpu: "fixture".into(),
            count: 1,
            vram_gb_per_gpu: 80,
            gpu_hour_microusd: 1,
        };
        let now = crate::store::now();
        for confirmed in [false, true] {
            let record = SlotRecord {
                id: Uuid::new_v4(),
                project: "fixture".into(),
                staging: false,
            };
            app.store
                .start_spot_worker(record.id, &record, "Nebius", &offer, None)
                .unwrap();
            app.store.worker_allocated_id(record.id, "fixture").unwrap();
            app.store.worker_draining(record.id).unwrap();
            app.store
                .worker_releasing(record.id, "Handoff complete", WorkerEnd::Released)
                .unwrap();
            app.store.enqueue_worker_cleanup(&record, "slot").unwrap();

            let project = SlowProvider(Default::default(), confirmed);
            if !confirmed {
                // No provider evidence yet. A retry should run before deletion.
                cleanup_worker(&app, &project, record.id, false, Some("fixture"), now)
                    .await
                    .unwrap();
                assert!(
                    app.store
                        .worker_unattributed_shutdown(record.id)
                        .unwrap()
                        .is_some()
                );
            }
            let error = cleanup_worker(&app, &project, record.id, false, Some("fixture"), now - 10)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "disk cleanup timed out");
            assert!(
                app.store
                    .worker_unattributed_shutdown(record.id)
                    .unwrap()
                    .is_none()
            );
            let detail =
                serde_json::to_value(app.store.worker(record.id).unwrap().unwrap()).unwrap();
            assert_eq!(detail["worker"]["spot_preempted"], confirmed);
            assert_eq!(detail["worker"]["outcome"], "Handoff complete");
            let entries = detail["entries"].as_array().unwrap();
            let level = if confirmed {
                "preemption"
            } else {
                "provider_shutdown"
            };
            assert!(entries.iter().any(|entry| entry["level"] == level));
        }
    }

    fn instance_request() -> InstanceRequest {
        InstanceRequest {
            id: Uuid::new_v4(),
            launch: Launch {
                project_id: "fixture".into(),
                platform: "fixture".into(),
                preset: "fixture".into(),
                subnet_id: "fixture".into(),
                image_id: "fixture".into(),
            },
            cloud_init: String::new(),
            boot_disk_gib: 1,
            minimum_vram_gb: 1,
        }
    }

    pub(super) fn loopback_installation(offer: &Offer) -> Arc<installer::Installation> {
        let provider = Arc::new(OfferScan {
            placement: inferic_provider::Placement {
                offer: offer.clone(),
                subnet_id: "fixture".into(),
            },
            started: Default::default(),
            ready: Default::default(),
        });
        let artifacts = Arc::new(
            installer::ArtifactStore::new(
                "fixture".into(),
                "eu-north1".into(),
                "storage.example.test".into(),
                "fixture".into(),
                "fixture".into(),
            )
            .unwrap(),
        );
        Arc::new(installer::Installation {
            provider,
            artifacts,
            bucket_project: "fixture".into(),
        })
    }

    pub(crate) async fn open_loopback_launch(
        app: &Shared,
        offer: &Offer,
        reports: mpsc::UnboundedSender<SlotEvent>,
    ) -> SlotRecord {
        let cloud = loopback_installation(offer);
        *app.installed.lock().await = Some(cloud.clone());
        // The socket fixture exercises launch bookkeeping without uploading bootstrap artifacts.
        let manifest = app.manifest.lock().unwrap().take();
        let launch = open_slot(app, instance_request().launch, offer, reports, &cloud).await;
        *app.manifest.lock().unwrap() = manifest;
        *app.installed.lock().await = None;
        launch.unwrap().unwrap().0
    }

    pub(crate) async fn serve_loopback_worker(
        app: Shared,
        id: Uuid,
        mut events: mpsc::UnboundedReceiver<SlotEvent>,
    ) -> Result<&'static str> {
        let mut request = instance_request();
        request.id = id;
        let project = SlowProvider::default();
        let result = run_gpu(&app, &project, "loopback", request, &mut events).await;
        if matches!(
            result,
            Ok("migrated" | "preempting" | "Worker reached the idle timeout")
        ) {
            let record = app
                .with_connectable_slot(id, |slot| slot.map(|slot| slot.record.clone()))
                .or_else(|| {
                    app.draining
                        .lock()
                        .unwrap()
                        .get(&id)
                        .map(|slot| slot.record.clone())
                })
                .context("loopback worker lease is missing")?;
            finish_gpu(&app, record, events, &result).await?;
        }
        result
    }

    pub(crate) async fn start_loopback_replacement(
        app: &Shared,
        active: Uuid,
    ) -> (Uuid, tokio::task::JoinHandle<Result<&'static str>>) {
        use inferic_provider::{Inventory, MarketQuote, Placement};

        let mut offer = app.store.worker_summary(active).unwrap().unwrap().offer;
        let quote = MarketQuote {
            region: offer.region.clone(),
            platform: offer.platform.clone(),
            gpu_hour_microusd: offer.gpu_hour_microusd,
        };
        offer.platform = "gpu-h200-sxm".into();
        offer.gpu_hour_microusd /= 2;
        let cloud = loopback_installation(&offer);
        *app.installed.lock().await = Some(cloud.clone());
        let inventory = Inventory {
            market_quotes: vec![quote],
            placements: vec![Placement {
                offer: offer.clone(),
                subnet_id: "fixture".into(),
            }],
            ..Inventory::default()
        };
        for _ in 0..2 {
            app.migration
                .lock()
                .unwrap()
                .observe(&cloud, Instant::now(), &inventory);
        }
        let manifest = app.manifest.lock().unwrap().take();
        let launch = Launch {
            project_id: offer.project_id.clone(),
            platform: offer.platform.clone(),
            ..instance_request().launch
        };
        let (reports, mut events) = mpsc::unbounded_channel();
        let opened = open_worker_slot(app, launch, &offer, reports, &cloud, Some(active)).await;
        *app.manifest.lock().unwrap() = manifest;
        let (record, request) = opened.unwrap().unwrap();
        app.candidate.lock().unwrap().as_mut().unwrap().token = crate::tests::TOKEN.into();
        let id = record.id;
        let app = app.clone();
        let task = tokio::spawn(async move {
            let candidate = migration::Candidate::new(&cloud, &offer, active);
            let result = run_worker(
                &app,
                &SlowProvider::default(),
                "fixture",
                request,
                &mut events,
                Some(candidate),
            )
            .await;
            finish_gpu(&app, record, events, &result).await?;
            result
        });
        (id, task)
    }

    #[tokio::test(start_paused = true)]
    async fn disconnected_handoff_releases_the_lease_and_objects_at_the_deadline() {
        let dir = TestDir::new();
        let app = app(&dir);
        let offer = Offer {
            project_id: instance_request().launch.project_id,
            region: "loopback".into(),
            platform: "fixture".into(),
            preset: "fixture".into(),
            gpu: "fixture".into(),
            count: 1,
            vram_gb_per_gpu: 141,
            gpu_hour_microusd: 3_600_000,
        };
        let (reports, events) = mpsc::unbounded_channel();
        let id = Uuid::new_v4();
        let record = SlotRecord {
            id,
            project: offer.project_id.clone(),
            staging: false,
        };
        app.store
            .start_spot_worker(id, &record, "fixture", &offer, None)
            .unwrap();
        *app.slot.lock().unwrap() = Some(Slot {
            record: record.clone(),
            token: "fixture".into(),
            reports: SlotReports(reports.clone()),
            connected: false,
            stop_requested: false,
            generation: 0,
            control: None,
        });
        worker::prepare_handoff(&app, id);
        let result = Ok("preempting");
        assert!(finish_worker_role(&app, &record, &result, "preempting").unwrap());
        await_handoff(&app, record, events, &result);
        reports
            .send(SlotEvent::Disconnected("fixture socket closed".into()))
            .unwrap();
        tokio::time::advance(Duration::from_secs(
            HandoffSettings::GATEWAY_TIMEOUT_SECONDS - 1,
        ))
        .await;
        assert!(app.draining.lock().unwrap().contains_key(&id));
        assert!(app.checkpoint_keys.lock().unwrap().contains_key(&id));
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert!(!app.draining.lock().unwrap().contains_key(&id));
        assert!(!app.checkpoint_keys.lock().unwrap().contains_key(&id));
        assert_eq!(app.store.worker_cleanup().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn worker_allocation_uses_the_timeout_at_launch() {
        let dir = TestDir::new();
        let app = app(&dir);
        app.demand.store(1, Ordering::Release);
        let project = SlowProvider::default();
        let (_send, mut events) = mpsc::unbounded_channel();
        let run = run_gpu(&app, &project, "fixture", instance_request(), &mut events);
        tokio::pin!(run);

        assert!(
            tokio::time::timeout(Duration::from_secs(119), &mut run)
                .await
                .is_err()
        );
        *app.allocation_timeout_secs.lock().unwrap() = 3;
        let error = tokio::time::timeout(Duration::from_secs(2), &mut run)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "fixture did not allocate within 120 seconds"
        );

        let (_send, mut events) = mpsc::unbounded_channel();
        let error = tokio::time::timeout(
            Duration::from_secs(4),
            run_gpu(&app, &project, "fixture", instance_request(), &mut events),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "fixture did not allocate within 3 seconds"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn slow_provider_poll_does_not_block_worker_shutdown_notice() {
        let dir = TestDir::new();
        let app = app(&dir);
        let project = SlowProvider::default();
        let (send, mut events) = mpsc::unbounded_channel();
        let report = async {
            project.0.notified().await;
            send.send(SlotEvent::Preempting).unwrap();
        };
        let run = run_gpu(&app, &project, "fixture", instance_request(), &mut events);
        let result = tokio::time::timeout(Duration::from_secs(1), async {
            let (result, ()) = tokio::join!(run, report);
            result
        })
        .await;
        assert_eq!(result.unwrap().unwrap(), "preempting");
    }

    #[tokio::test(start_paused = true)]
    async fn pause_releases_the_worker_only_after_admitted_requests_drain() {
        let dir = TestDir::new();
        let app = app(&dir);
        let project = SlowProvider::default();
        let request = instance_request();
        let (send, mut events) = mpsc::unbounded_channel();
        let (commands, _receiver) = mpsc::unbounded_channel();
        let worker = Arc::new(worker::Worker::new(request.id, commands));
        app.demand.store(2, Ordering::Release);
        send.send(SlotEvent::Connected(worker.clone())).unwrap();
        let run = run_gpu(&app, &project, "fixture", request, &mut events);
        tokio::pin!(run);

        assert!(
            tokio::time::timeout(Duration::from_secs(2), &mut run)
                .await
                .is_err()
        );
        app.paused.store(true, Ordering::Release);
        app.wake.notify_one();
        assert!(
            tokio::time::timeout(Duration::from_secs(2), &mut run)
                .await
                .is_err()
        );
        let (frames, _receiver) = mpsc::unbounded_channel();
        let id = Uuid::new_v4();
        assert!(worker.register(id, frames));
        worker.unregister(id);
        app.demand.store(0, Ordering::Release);
        app.wake.notify_one();
        assert_eq!(run.await.unwrap(), "Worker released after gateway pause");
        let (frames, _receiver) = mpsc::unbounded_channel();
        assert!(!worker.register(Uuid::new_v4(), frames));
    }

    #[tokio::test(start_paused = true)]
    async fn spending_limit_releases_ready_worker_after_active_demand_drains() {
        let dir = TestDir::new();
        let app = app(&dir);
        let project = SlowProvider::default();
        let request = instance_request();
        let (send, mut events) = mpsc::unbounded_channel();
        let (commands, _receiver) = mpsc::unbounded_channel();
        let worker = Arc::new(worker::Worker::new(request.id, commands));
        app.demand.store(1, Ordering::Release);
        send.send(SlotEvent::Connected(worker.clone())).unwrap();
        let run = run_gpu(&app, &project, "fixture", request, &mut events);
        tokio::pin!(run);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), &mut run)
                .await
                .is_err()
        );
        app.budget.send_replace(crate::store::budget::Gate {
            draining: true,
            ..Default::default()
        });
        app.wake.notify_one();
        assert!(
            tokio::time::timeout(Duration::from_secs(2), &mut run)
                .await
                .is_err()
        );
        assert_eq!(app.status.lock().unwrap().state, "spending_limit_draining");
        app.demand.store(0, Ordering::Release);
        app.wake.notify_one();
        assert_eq!(run.await.unwrap(), "Worker released after spending limit");
        let (frames, _receiver) = mpsc::unbounded_channel();
        assert!(!worker.register(Uuid::new_v4(), frames));
    }

    #[tokio::test(start_paused = true)]
    async fn stop_targets_the_current_worker_without_pausing_inference() {
        use axum::{
            body::Body,
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;

        let dir = TestDir::new();
        let app = app(&dir);
        let project = SlowProvider::default();
        let request = instance_request();
        let id = request.id;
        let (reports, mut events) = mpsc::unbounded_channel();
        let (commands, _receiver) = mpsc::unbounded_channel();
        let worker = Arc::new(worker::Worker::new(id, commands));
        app.demand.store(1, Ordering::Release);
        reports.send(SlotEvent::Connected(worker.clone())).unwrap();
        *app.slot.lock().unwrap() = Some(Slot {
            record: SlotRecord {
                id,
                project: "fixture".into(),
                staging: false,
            },
            token: "fixture".into(),
            reports: SlotReports(reports),
            connected: true,
            stop_requested: false,
            generation: 0,
            control: None,
        });

        let router = crate::admin::admin_router(app.clone());
        let stop = |id| {
            Request::post(format!("/api/workers/{id}/stop"))
                .header("host", "localhost")
                .header("origin", "http://localhost")
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(
            router
                .clone()
                .oneshot(stop(Uuid::new_v4()))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        let run = run_gpu(&app, &project, "fixture", request, &mut events);
        let stop_current = async {
            project.0.notified().await;
            assert_eq!(
                router.oneshot(stop(id)).await.unwrap().status(),
                StatusCode::ACCEPTED
            );
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(run, stop_current)
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap(), "Worker stopped by an administrator");
        assert!(!app.paused.load(Ordering::Acquire));
        let (frames, _receiver) = mpsc::unbounded_channel();
        assert!(!worker.register(Uuid::new_v4(), frames));
    }

    #[tokio::test(start_paused = true)]
    async fn authenticated_startup_warm_coalesces_and_expires_after_readiness() {
        use axum::{
            body::Body,
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;

        let dir = TestDir::new();
        let app = app(&dir);
        let mut request = instance_request();
        let offer = Offer {
            project_id: request.launch.project_id.clone(),
            region: "loopback".into(),
            platform: "fixture".into(),
            preset: "fixture".into(),
            gpu: "fixture".into(),
            count: 1,
            vram_gb_per_gpu: 141,
            gpu_hour_microusd: 3_600_000,
        };
        let router = crate::http::public_router(app.clone());
        let unauthenticated = Request::post("/v1/warm").body(Body::empty()).unwrap();
        assert_eq!(
            router
                .clone()
                .oneshot(unauthenticated)
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );

        let warm = || {
            Request::post("/v1/warm")
                .header("authorization", format!("Bearer {}", crate::tests::TOKEN))
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(
            router.clone().oneshot(warm()).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        *app.installed.lock().await = Some(loopback_installation(&offer));
        assert_eq!(
            router.clone().oneshot(warm()).await.unwrap().status(),
            StatusCode::ACCEPTED
        );
        assert!(app.needs_worker());
        let first = app.startup_warm_deadline().unwrap();
        tokio::time::advance(Duration::from_secs(30)).await;
        assert_eq!(
            router.oneshot(warm()).await.unwrap().status(),
            StatusCode::ACCEPTED
        );
        assert_eq!(app.startup_warm_deadline(), Some(first));

        *app.startup_warm_secs.lock().unwrap() = 35;
        request.id = Uuid::new_v4();
        let project = SlowProvider::default();
        let (reports, mut events) = mpsc::unbounded_channel();
        let (commands, _receiver) = mpsc::unbounded_channel();
        let worker = Arc::new(worker::Worker::new(request.id, commands));
        let run = run_gpu(&app, &project, "fixture", request, &mut events);
        tokio::pin!(run);
        assert!(
            tokio::time::timeout(Duration::from_secs(90), &mut run)
                .await
                .is_err()
        );
        reports.send(SlotEvent::Connected(worker)).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(34), &mut run)
                .await
                .is_err()
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), &mut run)
                .await
                .unwrap()
                .unwrap(),
            "Worker reached the startup warm timeout"
        );
        assert!(!app.needs_worker());
    }

    #[tokio::test(start_paused = true)]
    async fn an_admitted_prompt_replaces_the_startup_warm_timer() {
        use axum::{
            body::Body,
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;

        let dir = TestDir::new();
        let app = app(&dir);
        *app.startup_warm_secs.lock().unwrap() = 5;
        *app.idle_secs.lock().unwrap() = 40;
        *app.startup_warm.lock().unwrap() =
            Some(crate::startup_warm::Warm::Starting(Instant::now()));
        let request = instance_request();
        let project = SlowProvider::default();
        let (reports, mut events) = mpsc::unbounded_channel();
        let (commands, mut queue) = mpsc::unbounded_channel();
        let worker = Arc::new(worker::Worker::new(request.id, commands));
        let run = run_gpu(&app, &project, "fixture", request, &mut events);
        tokio::pin!(run);
        reports.send(SlotEvent::Connected(worker)).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), &mut run)
                .await
                .is_err()
        );
        let prompt = Request::post("/v1/responses")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", crate::tests::TOKEN))
            .body(Body::from(
                json!({"model":"inferic","input":"fixture","stream":true}).to_string(),
            ))
            .unwrap();
        let response = crate::http::public_router(app.clone())
            .oneshot(prompt)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(app.startup_warm_deadline().is_none());
        assert!(matches!(
            queue.recv().await,
            Some(inferic_protocol::Command::Infer { .. })
        ));
        drop(response);
        assert!(
            tokio::time::timeout(Duration::from_secs(39), &mut run)
                .await
                .is_err()
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), &mut run)
                .await
                .unwrap()
                .unwrap(),
            "Worker reached the idle timeout"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn worker_idle_timeout_starts_when_the_worker_is_ready() {
        let dir = TestDir::new();
        let app = app(&dir);
        *app.idle_secs.lock().unwrap() = 35;
        app.demand.store(1, Ordering::Release);
        let request = instance_request();
        let project = SlowProvider::default();
        let (reports, mut events) = mpsc::unbounded_channel();
        let (commands, _receiver) = mpsc::unbounded_channel();
        let worker = Arc::new(worker::Worker::new(request.id, commands));
        let run = run_gpu(&app, &project, "fixture", request, &mut events);
        tokio::pin!(run);

        assert!(
            tokio::time::timeout(Duration::from_secs(1), &mut run)
                .await
                .is_err()
        );
        app.demand.store(0, Ordering::Release);
        app.wake.notify_one();
        assert!(
            tokio::time::timeout(Duration::from_secs(90), &mut run)
                .await
                .is_err()
        );

        reports.send(SlotEvent::Connected(worker)).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(34), &mut run)
                .await
                .is_err()
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), &mut run)
                .await
                .unwrap()
                .unwrap(),
            "Worker reached the idle timeout"
        );
    }
}
