use crate::{Error, Nebius};
use inferic_provider::{
    ComputeProject, Instance, InstanceRequest, Inventory, Launch, Placement, Provider, Request,
    ShutdownEvidence,
};
use uuid::Uuid;

impl Provider for Nebius {
    fn name(&self) -> &'static str {
        "Nebius"
    }

    fn inventory(&self, minimum_vram_gb: u32) -> Request<'_, Inventory> {
        Box::pin(self.scan_inventory(minimum_vram_gb))
    }

    fn project(&self, id: &str) -> anyhow::Result<Box<dyn ComputeProject>> {
        Ok(Box::new(self.clone().with_project(id)?))
    }
}

impl ComputeProject for Nebius {
    fn plan_worker<'a>(&'a self, placement: &'a Placement) -> Request<'a, Option<Launch>> {
        Box::pin(async move {
            let offer = &placement.offer;
            anyhow::ensure!(offer.project_id == self.project_id(), Error::Invalid);
            let image = self.runtime_image(&offer.region, &offer.platform).await?;
            Ok(image.map(|image_id| Launch {
                project_id: offer.project_id.clone(),
                platform: offer.platform.clone(),
                preset: offer.preset.clone(),
                subnet_id: placement.subnet_id.clone(),
                image_id,
            }))
        })
    }

    fn plan_staging(&self) -> Request<'_, Launch> {
        Box::pin(async {
            use anyhow::Context;
            let subnet = self
                .subnets()
                .await?
                .into_iter()
                .next()
                .context("bucket project has no subnet for the staging VM")?;
            Ok(self.cpu_launch(subnet.id).await?)
        })
    }

    fn prepare_artifact_bucket<'a>(&'a self, name: &'a str) -> Request<'a, ()> {
        Box::pin(async move { Ok(self.ensure_bucket(name).await?) })
    }

    fn start_staging<'a>(&'a self, request: &'a InstanceRequest) -> Request<'a, ()> {
        Box::pin(async move {
            anyhow::ensure!(
                request.launch.project_id == self.project_id(),
                Error::Invalid
            );
            Ok(self.create_cpu(request).await?)
        })
    }

    fn start_worker<'a>(&'a self, request: &'a InstanceRequest) -> Request<'a, Instance> {
        Box::pin(async move { Ok(self.create(request).await?) })
    }

    fn get_instance<'a>(
        &'a self,
        id: Uuid,
        provider_id: Option<&'a str>,
    ) -> Request<'a, Option<Instance>> {
        Box::pin(async move { Ok(self.vm(id, provider_id).await?) })
    }

    fn vm_inactive<'a>(&'a self, id: Uuid, provider_id: &'a str) -> Request<'a, bool> {
        Box::pin(async move { Ok(self.confirm_vm_inactive(id, provider_id).await?) })
    }

    fn shutdown_evidence<'a>(
        &'a self,
        provider_id: &'a str,
        notice_at: i64,
    ) -> Request<'a, Option<ShutdownEvidence>> {
        Box::pin(async move {
            let operations = self.resource_operations(provider_id).await?;
            Ok(crate::lifecycle::lifecycle_evidence(
                &operations,
                Some(notice_at),
            ))
        })
    }
    fn terminate_instance<'a>(
        &'a self,
        id: Uuid,
        provider_id: Option<&'a str>,
    ) -> Request<'a, bool> {
        Box::pin(async move { Ok(self.terminate(id, provider_id).await?) })
    }
}
