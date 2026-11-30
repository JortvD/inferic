use crate::{Shared, Slot, SlotEvent, SlotRecord, artifacts, cloud, protocol::StageStep};
use anyhow::{Context, Result, anyhow, ensure};
use inferic_nebius::provider::{InstanceRequest, Launch, Offer, Provider, Status};
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep},
};
use uuid::Uuid;

pub async fn install(app: Shared, input: cloud::Install) -> Result<()> {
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
        .unseal::<cloud::Install>(&app.encryption_key, "provider")?
    {
        ensure!(
            previous.bucket_project == input.bucket_project,
            "this installation already owns a bucket in a different project"
        );
    }
    crate::require_worker_binary().await?;
    let cloud = Arc::new(cloud::Cloud::connect(app.owner, input.clone()).await?);
    let (_, projects) = cloud.offers().await?;
    app.store.seal(&app.encryption_key, "provider", &input)?;
    app.status.lock().unwrap().projects = projects;
    *app.installed.lock().await = Some(cloud);
    app.staging_requested.store(true, Ordering::Release);
    app.wake.notify_one();
    Ok(())
}

pub async fn supervise(app: Shared, initial: Option<cloud::Install>) {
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

async fn tick(app: &Shared, pending_startup: &mut Option<cloud::Install>) -> Result<()> {
    if let Some(config) = pending_startup.take() {
        state(app, "connecting", None);
        let cloud = Arc::new(cloud::Cloud::connect(app.owner, config).await?);
        if let Ok((_, projects)) = cloud.offers().await {
            app.status.lock().unwrap().projects = projects;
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
    crate::require_worker_binary().await?;
    state(app, "looking_for_spot", None);
    let (offers, statuses) = cloud.offers().await?;
    app.status.lock().unwrap().projects = statuses;
    if offers.is_empty() {
        state(
            app,
            "waiting_for_capacity",
            Some("No eligible spot GPU offer under the hourly cap".into()),
        );
    }
    // Learn a fresh set on the next pass. One preset failure need not rule out its siblings.
    for (offer, subnet_id) in offers {
        if app.demand.load(Ordering::Acquire) == 0 || app.paused.load(Ordering::Acquire) {
            break;
        }
        let provider = cloud.provider.clone().with_project(&offer.project_id)?;
        let placement = format!("{} · {}", offer.project_id, offer.gpu);
        let image_id = match provider.runtime_image(&offer.region, &offer.platform).await {
            Ok(Some(image)) => image,
            result => {
                record_attempt(
                    app,
                    &placement,
                    match result {
                        Err(ref error) => error.to_string(),
                        _ => "no compatible CUDA image".into(),
                    },
                );
                continue;
            }
        };
        let launch = Launch {
            project_id: Some(offer.project_id.clone()),
            platform: offer.platform.clone(),
            preset: offer.preset.clone(),
            subnet_id,
            image_id,
        };
        app.status.lock().unwrap().placement = Some(json!(offer));
        state(app, "allocating", None);
        let (record, request, events) = open_slot(app, &offer.project_id, Some(&offer), launch)?;
        let result = run_gpu(app, &provider, request, events).await;
        let served = app.status.lock().unwrap().state == "ready";
        let outcome = match &result {
            Ok(reason) => (*reason).to_owned(),
            Err(error) => format!("{error:#}"),
        };
        crate::record_spot(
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

fn open_slot(
    app: &Shared,
    project: &str,
    offer: Option<&Offer>,
    launch: Launch,
) -> Result<(
    SlotRecord,
    InstanceRequest,
    mpsc::UnboundedReceiver<SlotEvent>,
)> {
    let staging = offer.is_none();
    let id = Uuid::new_v4();
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let record = SlotRecord {
        id,
        project: project.into(),
        staging,
    };
    if let Some(offer) = offer {
        app.store.start_spot_worker(id, &record, offer)?;
    } else {
        app.store.put("slot", &record)?;
    }
    let (reports, events) = mpsc::unbounded_channel();
    let cloud_init = cloud::user_data(
        &app.origin,
        id,
        &token,
        if staging { "stage" } else { "infer" },
    );
    *app.slot.lock().unwrap() = Some(Slot {
        record: record.clone(),
        token,
        reports,
        connected: false,
        binary_requested: false,
    });
    app.status.lock().unwrap().phases.clear();
    Ok((
        record,
        InstanceRequest {
            id,
            launch,
            cloud_init,
            boot_disk_gib: cloud::BOOT_DISK_GIB,
            minimum_vram_gb: cloud::MINIMUM_VRAM_GB,
        },
        events,
    ))
}

async fn cleanup(app: &Shared, cloud: &cloud::Cloud, record: &SlotRecord) -> Result<()> {
    app.ready.send_replace(None);
    app.slot.lock().unwrap().take();
    if !record.staging {
        crate::record_spot(app.store.worker_releasing(
            record.id,
            "Gateway restarted while the worker was active",
            false,
        ));
    }
    state(app, "cleaning_up", None);
    let provider = cloud.provider.clone().with_project(&record.project)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match provider.terminate_instance(record.id).await {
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
                tracing::warn!(project = record.project, %error, "Nebius cleanup will retry");
            }
            Err(error) => {
                if !record.staging {
                    crate::record_spot(app.store.worker_log(
                        record.id,
                        "warning",
                        &error.to_string(),
                        None,
                        None,
                    ));
                }
                return Err(error.into());
            }
        }
        if Instant::now() >= deadline {
            if !record.staging {
                crate::record_spot(app.store.worker_log(
                    record.id,
                    "warning",
                    "Nebius cleanup is still pending",
                    None,
                    None,
                ));
            }
            return Err(anyhow!("Nebius cleanup is still pending"));
        }
        sleep(Duration::from_secs(3)).await;
    }
}

async fn stage(app: &Shared, cloud: &cloud::Cloud) -> Result<()> {
    {
        let mut status = app.status.lock().unwrap();
        status.staging = None;
        status.staging_step(StageStep::PrepareBucket, None);
    }
    state(app, "staging", None);
    crate::require_worker_binary().await?;
    let provider = cloud.provider.clone().with_project(&cloud.bucket_project)?;
    provider
        .ensure_bucket(&cloud.bucket.name)
        .await
        .with_context(|| {
            format!(
                "prepare Object Storage bucket {} in project {} ({})",
                cloud.bucket.name, cloud.bucket_project, cloud.bucket.region
            )
        })?;
    if let Some(manifest) = remote_manifest(cloud)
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
    let subnet = provider
        .subnets()
        .await?
        .into_iter()
        .next()
        .context("bucket project has no subnet for the staging VM")?;
    let launch = provider
        .cpu_launch(subnet.id)
        .await
        .context("find a CPU preset for staging")?;
    let (record, request, mut events) = open_slot(app, &cloud.bucket_project, None, launch)?;
    let result = async {
        provider
            .create_cpu(&request)
            .await
            .context("start the staging VM")?;
        wait_for_staging_worker(app, &provider, record.id, &mut events).await?;
        let deadline = Instant::now() + Duration::from_secs(3600);
        loop {
            match tokio::time::timeout_at(deadline, events.recv())
                .await
                .context("artifact staging timed out")?
            {
                Some(SlotEvent::Staged) => {
                    app.status
                        .lock()
                        .unwrap()
                        .staging_step(StageStep::VerifyRelease, None);
                    let manifest = remote_manifest(cloud)
                        .await?
                        .context("staging worker did not publish a verified manifest")?;
                    serde_json::from_value::<artifacts::Manifest>(manifest.clone())?.validate()?;
                    return Ok(manifest);
                }
                Some(SlotEvent::Failed(message)) => return Err(anyhow!(message)),
                Some(SlotEvent::Connected(_) | SlotEvent::StagingWorkerConnected) => {}
                Some(SlotEvent::Disconnected) | None => {
                    return Err(anyhow!("artifact staging worker disconnected"));
                }
            }
        }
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

async fn wait_for_staging_worker(
    app: &Shared,
    provider: &crate::nebius::Nebius,
    id: Uuid,
    events: &mut mpsc::UnboundedReceiver<SlotEvent>,
) -> Result<()> {
    let mut poll = tokio::time::interval(Duration::from_secs(5));
    let wait = async {
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(SlotEvent::StagingWorkerConnected) => return Ok(()),
                    Some(SlotEvent::Failed(error)) => return Err(anyhow!(error)),
                    _ => return Err(anyhow!("staging worker connection closed before bootstrap finished")),
                },
                _ = poll.tick() => {
                    if let Ok(Some(instance)) = provider.get_instance(id).await
                        && matches!(instance.status, Status::ProvisioningFailed | Status::RuntimeError | Status::Stopped)
                    {
                        return Err(anyhow!(
                            "Nebius staging VM {} stopped during provisioning. {}",
                            instance.id,
                            instance.diagnostic.as_deref().unwrap_or("Check the instance in Nebius Compute for its final status.")
                        ));
                    }
                }
            }
        }
    };
    match tokio::time::timeout(Duration::from_secs(240), wait).await {
        Ok(result) => result,
        Err(_) => {
            let instance = provider.get_instance(id).await.ok().flatten();
            let label = instance
                .as_ref()
                .map_or("".into(), |vm| format!(" {}", vm.id));
            let binary_requested = app
                .slot
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|slot| slot.record.id == id && slot.binary_requested);
            let detail = if binary_requested {
                "The VM requested the worker binary. Check the VM serial log for executable errors and verify the tunnel allows WebSocket upgrades."
            } else {
                "The gateway received no authorized worker download. Check the VM serial log for cloud-init errors and verify the subnet has outbound HTTPS."
            };
            Err(anyhow!(
                "Nebius staging VM{label} did not connect to {} within 4 minutes. {detail}",
                app.origin
            ))
        }
    }
}

async fn remote_manifest(cloud: &cloud::Cloud) -> Result<Option<Value>> {
    let url = cloud::signing::sign(
        &cloud.bucket,
        &cloud.s3_access_key,
        &cloud.s3_secret_key,
        &cloud::signing::SignRequest {
            method: "GET".into(),
            key: format!("{}/manifest.json", artifacts::RELEASE),
            query: Default::default(),
        },
        false,
    )?;
    use reqwest::{StatusCode, redirect::Policy};
    let response = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?
        .get(url)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    if !response.status().is_success() {
        let error = artifacts::StorageError::from_response(response).await;
        if error.status == StatusCode::NOT_FOUND && error.code == Some("NoSuchKey") {
            return Ok(None);
        }
        return Err(error.into());
    }
    let manifest: Value = response.json().await.map_err(reqwest::Error::without_url)?;
    Ok(Some(manifest))
}

fn save_manifest(app: &Shared, manifest: Value) -> Result<()> {
    let checked: artifacts::Manifest = serde_json::from_value(manifest.clone())?;
    checked.validate()?;
    app.store.put("manifest", &manifest)?;
    *app.manifest.lock().unwrap() = Some(manifest);
    Ok(())
}

async fn run_gpu(
    app: &Shared,
    provider: &crate::nebius::Nebius,
    request: InstanceRequest,
    mut events: mpsc::UnboundedReceiver<SlotEvent>,
) -> Result<&'static str> {
    let began = Instant::now();
    let allocation_deadline = began + Duration::from_secs(60);
    let boot_deadline = began + Duration::from_secs(540);
    let instance = tokio::time::timeout_at(allocation_deadline, provider.create_instance(&request))
        .await
        .context("Nebius did not allocate within 60 seconds")??;
    crate::record_spot(app.store.worker_allocated_id(request.id, &instance.id));
    ensure!(
        !matches!(instance.status, Status::ProvisioningFailed),
        "{}",
        instance
            .diagnostic
            .unwrap_or_else(|| "Nebius rejected the launch".into())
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
                    crate::record_spot(app.store.worker_ready(request.id, began.elapsed().as_millis() as u64));
                    state(app, "ready", None);
                }
                Some(SlotEvent::Failed(error)) => return Err(anyhow!(error)),
                Some(SlotEvent::Disconnected) | None => return Err(anyhow!("worker connection lost")),
                Some(SlotEvent::Staged | SlotEvent::StagingWorkerConnected) => return Err(anyhow!("unexpected artifact staging report")),
            },
            _ = poll.tick() => {
                if let Ok(Some(instance)) = provider.get_instance(request.id).await {
                    match instance.status {
                        Status::Ready if !allocated => {
                            allocated = true;
                            let elapsed_ms = began.elapsed().as_millis() as u64;
                            app.status.lock().unwrap().phases.push(json!({"phase":"allocated","elapsed_ms":elapsed_ms}));
                            crate::record_spot(app.store.worker_booting(request.id, elapsed_ms));
                            state(app, "booting", None);
                        }
                        Status::Stopped | Status::RuntimeError | Status::ProvisioningFailed => {
                            return Err(anyhow!(instance.diagnostic.unwrap_or_else(|| "Nebius worker stopped".into())));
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
            "Nebius did not allocate within 60 seconds"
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
