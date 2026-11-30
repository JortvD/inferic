use crate::{
    app::{Shared, record_spot},
    worker::{self, Slot, SlotEvent, SlotRecord, SlotReports},
};
use anyhow::{Context, Result, anyhow, ensure};
use inferic_artifacts as artifacts;
use inferic_installer as installer;
use inferic_protocol::{StageStep, WorkerMode};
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

pub async fn install(app: Shared, input: installer::NebiusSetup) -> Result<()> {
    ensure!(
        app.demand.load(Ordering::Acquire) == 0,
        "wait for active requests before installing"
    );
    ensure!(
        app.slot.lock().unwrap().is_none(),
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
    let projects = cloud.inventory().await?.projects;
    app.store.seal(&app.encryption_key, "provider", &input)?;
    app.status.lock().unwrap().projects = projects;
    *app.installed.lock().await = Some(cloud);
    app.staging_requested.store(true, Ordering::Release);
    app.wake.notify_one();
    Ok(())
}

pub async fn supervise(app: Shared, initial: Option<installer::NebiusSetup>) {
    let mut pending_startup = initial;
    loop {
        if let Err(error) = tick(&app, &mut pending_startup).await {
            state(&app, "error", Some(error.to_string()));
            sleep(Duration::from_secs(5)).await;
        }
        tokio::select! {
            _ = app.wake.notified() => {}
            _ = sleep(Duration::from_secs(2)) => {}
        }
    }
}

async fn tick(app: &Shared, pending_startup: &mut Option<installer::NebiusSetup>) -> Result<()> {
    if let Some(config) = pending_startup.take() {
        state(app, "connecting", None);
        let cloud = Arc::new(installer::connect(app.owner, config).await?);
        if let Ok(inventory) = cloud.inventory().await {
            app.status.lock().unwrap().projects = inventory.projects;
        }
        *app.installed.lock().await = Some(cloud);
        if app.manifest.lock().unwrap().is_none() {
            app.installing.store(true, Ordering::Release);
            app.staging_requested.store(true, Ordering::Release);
        }
    }
    let Some(cloud) = app.installed.lock().await.clone() else {
        if app.status.lock().unwrap().state.is_empty() {
            state(app, "unconfigured", None);
        }
        return Ok(());
    };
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
        cleanup(app, &cloud, &orphan).await?;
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
            if let Some(staging) = &mut status.staging {
                staging.failure = Some(message.clone());
                staging.updated_at = crate::store::now();
            }
            status.state = "install_failed".into();
            status.detail = Some(message);
            return Ok(());
        }
    }
    if app.manifest.lock().unwrap().is_none() {
        return Ok(());
    }
    if app.paused.load(Ordering::Acquire) {
        state(app, "paused", None);
        return Ok(());
    }
    if app.demand.load(Ordering::Acquire) == 0 {
        state(app, "idle", None);
        return Ok(());
    }
    worker::require_worker_binary().await?;
    state(app, "looking_for_spot", None);
    let inventory = cloud.inventory().await?;
    app.status.lock().unwrap().projects = inventory.projects;
    if inventory.placements.is_empty() {
        state(
            app,
            "waiting_for_capacity",
            Some("No eligible spot GPU offer under the hourly cap".into()),
        );
    }
    // Learn a fresh set on the next pass. One preset failure need not rule out its siblings.
    for candidate in inventory.placements {
        if app.demand.load(Ordering::Acquire) == 0 || app.paused.load(Ordering::Acquire) {
            break;
        }
        let offer = &candidate.offer;
        let project = cloud.provider.project(&offer.project_id)?;
        let placement = format!("{} · {}", offer.project_id, offer.gpu);
        let launch = match project.plan_worker(&candidate).await {
            Ok(Some(launch)) => launch,
            result => {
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
        app.status.lock().unwrap().placement = Some(json!(offer));
        state(app, "allocating", None);
        let (reports, events) = mpsc::unbounded_channel();
        let (record, request) = open_slot(app, launch, Allocation::Inference { offer, reports })?;
        let result = run_gpu(
            app,
            project.as_ref(),
            cloud.provider.name(),
            request,
            events,
        )
        .await;
        let served = app.status.lock().unwrap().state == "ready";
        let outcome = match &result {
            Ok(reason) => (*reason).to_owned(),
            Err(error) => format!("{error:#}"),
        };
        record_spot(
            app.store
                .worker_releasing(record.id, &outcome, result.is_err()),
        );
        cleanup(app, &cloud, &record).await?;
        match result {
            Ok(_) => break,
            Err(error) => record_attempt(app, &placement, error.to_string()),
        }
        if served {
            break;
        }
    }
    Ok(())
}

enum Allocation<'a> {
    Staging(installer::StagingReporter),
    Inference {
        offer: &'a Offer,
        reports: mpsc::UnboundedSender<SlotEvent>,
    },
}

fn open_slot(
    app: &Shared,
    launch: Launch,
    allocation: Allocation<'_>,
) -> Result<(SlotRecord, InstanceRequest)> {
    let staging = matches!(allocation, Allocation::Staging(_));
    let id = Uuid::new_v4();
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let record = SlotRecord {
        id,
        project: launch.project_id.clone(),
        staging,
    };
    let cloud_init = installer::bootstrap::user_data(
        &app.origin,
        id,
        &token,
        if staging {
            WorkerMode::Stage
        } else {
            WorkerMode::Infer
        },
    )?;
    let reports = match allocation {
        Allocation::Staging(reports) => {
            app.store.put("slot", &record)?;
            SlotReports::Staging(reports)
        }
        Allocation::Inference { offer, reports } => {
            app.store.start_spot_worker(id, &record, offer)?;
            SlotReports::Inference(reports)
        }
    };
    *app.slot.lock().unwrap() = Some(Slot {
        record: record.clone(),
        token,
        reports,
        connected: false,
    });
    app.status.lock().unwrap().phases.clear();
    Ok((
        record,
        InstanceRequest {
            id,
            launch,
            cloud_init,
            boot_disk_gib: installer::BOOT_DISK_GIB,
            minimum_vram_gb: installer::MINIMUM_VRAM_GB,
        },
    ))
}

async fn cleanup(app: &Shared, cloud: &installer::Installation, record: &SlotRecord) -> Result<()> {
    app.ready.send_replace(None);
    app.slot.lock().unwrap().take();
    if !record.staging {
        record_spot(app.store.worker_releasing(
            record.id,
            "Gateway restarted while the worker was active",
            false,
        ));
    }
    state(app, "cleaning_up", None);
    let project = cloud.provider.project(&record.project)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match project.terminate_instance(record.id).await {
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
    let staging = cloud.staging()?;
    staging.prepare_bucket().await?;
    if let Some(manifest) = cloud
        .artifacts
        .read_manifest()
        .await
        .context("read the Object Storage release manifest")?
    {
        save_manifest(app, manifest)?;
        app.status
            .lock()
            .unwrap()
            .staging_step(StageStep::Ready, None);
        return Ok(());
    }
    app.status
        .lock()
        .unwrap()
        .staging_step(StageStep::StartVm, None);
    let launch = staging.plan_worker().await?;
    let (reports, events) = installer::staging_channel();
    let (record, request) = open_slot(app, launch, Allocation::Staging(reports))?;
    let result = async {
        staging.run_worker(&app.origin, &request, events).await?;
        app.status
            .lock()
            .unwrap()
            .staging_step(StageStep::VerifyRelease, None);
        cloud
            .artifacts
            .read_manifest()
            .await?
            .context("staging worker did not publish a verified manifest")
    }
    .await;
    {
        let mut status = app.status.lock().unwrap();
        if let Err(error) = &result
            && let Some(staging) = &mut status.staging
        {
            staging.failure = Some(format!("{error:#}"));
        }
        if result.is_ok() {
            status.staging_step(StageStep::ReleaseVm, None);
        }
    }
    let release = cleanup(app, cloud, &record)
        .await
        .context("release the staging VM and boot disk");
    let manifest = match (result, release) {
        (Ok(manifest), Ok(())) => manifest,
        (Err(staging), Err(cleanup)) => {
            return Err(anyhow!("{staging:#}\nCleanup also failed. {cleanup:#}"));
        }
        (Err(error), Ok(())) | (Ok(_), Err(error)) => return Err(error),
    };
    save_manifest(app, manifest)?;
    app.status
        .lock()
        .unwrap()
        .staging_step(StageStep::Ready, None);
    Ok(())
}

fn save_manifest(app: &Shared, manifest: artifacts::Manifest) -> Result<()> {
    app.store.put("manifest", &manifest)?;
    *app.manifest.lock().unwrap() = Some(serde_json::to_value(manifest)?);
    Ok(())
}

async fn run_gpu(
    app: &Shared,
    project: &dyn ComputeProject,
    provider_name: &str,
    request: InstanceRequest,
    mut events: mpsc::UnboundedReceiver<SlotEvent>,
) -> Result<&'static str> {
    let began = Instant::now();
    let allocation_deadline = began + Duration::from_secs(60);
    let boot_deadline = began + Duration::from_secs(540);
    let instance = tokio::time::timeout_at(allocation_deadline, project.start_worker(&request))
        .await
        .context("{provider_name} did not allocate within 60 seconds")??;
    record_spot(app.store.worker_allocated_id(request.id, &instance.id));
    ensure!(
        !matches!(instance.status, Status::ProvisioningFailed),
        "{}",
        instance
            .diagnostic
            .unwrap_or_else(|| format!("{provider_name} rejected the launch"))
    );
    let mut allocated = false;
    let mut ready = false;
    let mut idle_since = Instant::now();
    let mut poll = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(SlotEvent::Connected(worker)) => {
                    allocated = true;
                    ready = true;
                    idle_since = Instant::now();
                    app.ready.send_replace(Some(worker));
                    record_spot(app.store.worker_ready(request.id, began.elapsed().as_millis() as u64));
                    state(app, "ready", None);
                }
                Some(SlotEvent::Failed(error)) => return Err(anyhow!(error)),
                Some(SlotEvent::Disconnected) | None => return Err(anyhow!("worker connection lost")),
            },
            _ = poll.tick() => {
                if let Ok(Some(instance)) = project.get_instance(request.id).await {
                    match instance.status {
                        Status::Ready if !allocated => {
                            allocated = true;
                            let elapsed_ms = began.elapsed().as_millis() as u64;
                            app.status.lock().unwrap().phases.push(json!({"phase":"allocated","elapsed_ms":elapsed_ms}));
                            record_spot(app.store.worker_booting(request.id, elapsed_ms));
                            state(app, "booting", None);
                        }
                        Status::Stopped | Status::RuntimeError | Status::ProvisioningFailed => {
                            return Err(anyhow!(instance.diagnostic.unwrap_or_else(|| format!("{provider_name} worker stopped"))));
                        }
                        _ => {}
                    }
                }
            }
            _ = sleep(Duration::from_secs(1)) => {}
            _ = app.wake.notified() => {}
        }
        ensure!(
            allocated || Instant::now() < allocation_deadline,
            "{provider_name} did not allocate within 60 seconds"
        );
        ensure!(
            ready || Instant::now() < boot_deadline,
            "worker did not become ready"
        );
        let demand = app.demand.load(Ordering::Acquire);
        if demand > 0 {
            idle_since = Instant::now();
        } else if app.paused.load(Ordering::Acquire) {
            return Ok("Worker stopped by the operator");
        } else if !ready {
            return Ok("Requests ended before the worker was ready");
        } else if idle_since.elapsed() >= Duration::from_secs(*app.idle_secs.lock().unwrap()) {
            return Ok("Worker reached the idle timeout");
        }
    }
}

fn state(app: &Shared, name: &str, detail: Option<String>) {
    let mut status = app.status.lock().unwrap();
    status.state = name.into();
    status.detail = detail;
}

fn record_attempt(app: &Shared, project: &str, reason: String) {
    let mut status = app.status.lock().unwrap();
    if status.attempts.len() == 24 {
        status.attempts.remove(0);
    }
    status.attempts.push(format!("{project}: {reason}"));
}
