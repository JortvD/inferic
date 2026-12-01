use crate::{ArtifactStore, Installation};
use anyhow::{Context, Result, anyhow};
use inferic_provider::{ComputeProject, InstanceRequest, Launch, Status};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::mpsc, time};
use uuid::Uuid;

pub enum StagingEvent {
    Connected,
    Published,
    Failed(String),
    Disconnected,
}

#[derive(Clone)]
pub struct StagingReporter {
    sender: mpsc::UnboundedSender<StagingEvent>,
    binary_requested: Arc<AtomicBool>,
}

impl StagingReporter {
    pub fn send(&self, event: StagingEvent) {
        let _ = self.sender.send(event);
    }

    pub fn binary_requested(&self) {
        self.binary_requested.store(true, Ordering::Release);
    }

    pub async fn closed(&self) {
        self.sender.closed().await;
    }
}

pub struct StagingConnection {
    receiver: mpsc::UnboundedReceiver<StagingEvent>,
    binary_requested: Arc<AtomicBool>,
}

pub fn staging_channel() -> (StagingReporter, StagingConnection) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let binary_requested = Arc::new(AtomicBool::new(false));
    (
        StagingReporter {
            sender,
            binary_requested: Arc::clone(&binary_requested),
        },
        StagingConnection {
            receiver,
            binary_requested,
        },
    )
}

/// Prepares artifacts using an installation-owned CPU worker.
/// The caller holds the durable worker lease and is responsible for releasing it.
pub struct Staging<'a> {
    project: Box<dyn ComputeProject>,
    artifacts: &'a ArtifactStore,
    project_id: &'a str,
    provider: &'static str,
}

impl Installation {
    pub fn staging(&self) -> Result<Staging<'_>> {
        Ok(Staging {
            project: self.provider.project(&self.bucket_project)?,
            artifacts: &self.artifacts,
            project_id: &self.bucket_project,
            provider: self.provider.name(),
        })
    }
}

impl Staging<'_> {
    pub async fn prepare_bucket(&self) -> Result<()> {
        self.project
            .prepare_artifact_bucket(self.artifacts.bucket())
            .await
            .with_context(|| {
                format!(
                    "prepare Object Storage bucket {} in project {} ({})",
                    self.artifacts.bucket(),
                    self.project_id,
                    self.artifacts.region(),
                )
            })
    }

    pub async fn plan_worker(&self) -> Result<Launch> {
        self.project
            .plan_staging()
            .await
            .context("find a CPU preset for staging")
    }

    pub async fn run_worker(
        &self,
        origin: &str,
        request: &InstanceRequest,
        mut connection: StagingConnection,
        submitted: impl FnOnce(),
    ) -> Result<()> {
        self.project
            .start_staging(request)
            .await
            .context("start the staging VM")?;
        submitted();
        self.wait_for_worker(origin, request.id, &mut connection)
            .await?;

        let published = async {
            loop {
                match connection.receiver.recv().await {
                    Some(StagingEvent::Published) => return Ok(()),
                    Some(StagingEvent::Failed(message)) => return Err(anyhow!(message)),
                    Some(StagingEvent::Connected) => {}
                    Some(StagingEvent::Disconnected) | None => {
                        return Err(anyhow!("artifact staging worker disconnected"));
                    }
                }
            }
        };
        time::timeout(Duration::from_secs(3600), published)
            .await
            .context("artifact staging timed out")?
    }

    async fn wait_for_worker(
        &self,
        origin: &str,
        id: Uuid,
        connection: &mut StagingConnection,
    ) -> Result<()> {
        let mut poll = time::interval(Duration::from_secs(5));
        let wait = async {
            loop {
                tokio::select! {
                    event = connection.receiver.recv() => match event {
                        Some(StagingEvent::Connected) => return Ok(()),
                        Some(StagingEvent::Failed(error)) => return Err(anyhow!(error)),
                        _ => return Err(anyhow!("staging worker connection closed before bootstrap finished")),
                    },
                    _ = poll.tick() => {
                        if let Ok(Some(instance)) = self.project.get_instance(id, None).await
                            && matches!(instance.status, Status::ProvisioningFailed | Status::RuntimeError | Status::Stopped)
                        {
                            return Err(anyhow!(
                                "{} staging VM {} stopped during provisioning. {}",
                                self.provider,
                                instance.id,
                                instance.diagnostic.as_deref().unwrap_or("Check the instance in the provider console for its final status.")
                            ));
                        }
                    }
                }
            }
        };
        match time::timeout(Duration::from_secs(240), wait).await {
            Ok(result) => result,
            Err(_) => {
                let instance = self.project.get_instance(id, None).await.ok().flatten();
                let label = instance
                    .as_ref()
                    .map_or("".into(), |vm| format!(" {}", vm.id));
                let detail = if connection.binary_requested.load(Ordering::Acquire) {
                    "The VM requested the worker binary. Check the VM serial log for executable errors and verify the tunnel allows WebSocket upgrades."
                } else {
                    "The gateway received no authorized worker download. Check the VM serial log for cloud-init errors and verify the subnet has outbound HTTPS."
                };
                Err(anyhow!(
                    "{} staging VM{label} did not connect to {origin} within 4 minutes. {detail}",
                    self.provider
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inferic_provider::{Instance, Placement, Request};

    struct FixtureProject {
        started: Arc<AtomicBool>,
    }

    impl ComputeProject for FixtureProject {
        fn plan_worker<'a>(&'a self, _: &'a Placement) -> Request<'a, Option<Launch>> {
            Box::pin(async { Ok(None) })
        }

        fn plan_staging(&self) -> Request<'_, Launch> {
            Box::pin(async { Ok(launch()) })
        }

        fn prepare_artifact_bucket<'a>(&'a self, _: &'a str) -> Request<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn start_staging<'a>(&'a self, _: &'a InstanceRequest) -> Request<'a, ()> {
            Box::pin(async {
                self.started.store(true, Ordering::Release);
                Ok(())
            })
        }

        fn start_worker<'a>(&'a self, _: &'a InstanceRequest) -> Request<'a, Instance> {
            Box::pin(async { anyhow::bail!("the installer must use a CPU VM") })
        }

        fn get_instance<'a>(
            &'a self,
            _: Uuid,
            _: Option<&'a str>,
        ) -> Request<'a, Option<Instance>> {
            Box::pin(async {
                Ok(Some(Instance {
                    id: "fixture-vm".into(),
                    status: Status::Ready,
                    diagnostic: None,
                }))
            })
        }

        fn vm_inactive<'a>(&'a self, _: Uuid, _: &'a str) -> Request<'a, bool> {
            unreachable!()
        }

        fn terminate_instance<'a>(&'a self, _: Uuid, _: Option<&'a str>) -> Request<'a, bool> {
            Box::pin(async { anyhow::bail!("cleanup belongs to the lease owner") })
        }
    }

    fn launch() -> Launch {
        Launch {
            project_id: "test".into(),
            platform: "cpu".into(),
            preset: "small".into(),
            subnet_id: "default".into(),
            image_id: "ubuntu".into(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn waits_for_publish_and_reports_guest_boot_diagnostics_via_provider_contract() {
        let started = Arc::new(AtomicBool::new(false));
        let artifacts = ArtifactStore::new(
            "fixture".into(),
            "test".into(),
            "storage.example.test".into(),
            "access".into(),
            "secret".into(),
        )
        .unwrap();
        let staging = Staging {
            project: Box::new(FixtureProject {
                started: started.clone(),
            }),
            artifacts: &artifacts,
            project_id: "test",
            provider: "Fixture",
        };
        let request = InstanceRequest {
            id: Uuid::nil(),
            launch: staging.plan_worker().await.unwrap(),
            cloud_init: String::new(),
            boot_disk_gib: 256,
            minimum_vram_gb: 80,
        };
        let (reports, connection) = staging_channel();
        reports.send(StagingEvent::Connected);
        reports.send(StagingEvent::Published);
        staging
            .run_worker("https://example.test", &request, connection, || {})
            .await
            .unwrap();
        assert!(started.load(Ordering::Acquire));

        let (reports, connection) = staging_channel();
        reports.binary_requested();
        let error = staging
            .run_worker("https://example.test", &request, connection, || {})
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Fixture staging VM fixture-vm"));
        assert!(error.to_string().contains("requested the worker binary"));
    }
}
