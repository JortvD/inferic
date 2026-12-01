use crate::{
    Error, Nebius,
    diagnostics::{CREATE_BUCKET, CREATE_VM, Diagnostic},
    id_has_prefix,
    instances::PROVIDER_TAG,
    transport::{channel, creation_key},
    wire::*,
};
use inferic_provider::{InstanceRequest, Launch};
use std::collections::HashMap;

impl Nebius {
    pub(crate) async fn ensure_bucket(&self, bucket: &str) -> Result<(), Error> {
        const ENHANCED_THROUGHPUT: i32 = 2;
        let storage = channel("https://cpl.storage.api.nebius.cloud")?;
        let path = "/nebius.storage.v1.BucketService/GetByName";
        if let Some(existing) = self
            .by_name::<Resource<BucketSpec>>(&storage, path, bucket.into())
            .await?
        {
            let metadata = existing.metadata.ok_or(Error::Unavailable)?;
            if metadata.parent_id != self.project_id()
                || metadata.labels.get(PROVIDER_TAG) != Some(&self.owner)
            {
                return Err(Error::BucketOwnership {
                    bucket: bucket.into(),
                    project: self.project_id().into(),
                });
            }
            let class = existing.spec.map(|spec| spec.default_storage_class);
            if class != Some(ENHANCED_THROUGHPUT) {
                return Err(Error::BucketStorageClass {
                    bucket: bucket.into(),
                    project: self.project_id().into(),
                    actual: match class {
                        Some(1) => "Standard",
                        Some(3) => "Intelligent",
                        Some(4) => "Filesystem",
                        _ => "an unspecified storage class",
                    },
                });
            }
            return Ok(());
        }
        let operation: Operation = self
            .rpc(
                &storage,
                "/nebius.storage.v1.BucketService/Create",
                Resource {
                    metadata: Some(Metadata {
                        name: bucket.into(),
                        parent_id: self.project_id().into(),
                        labels: HashMap::from([(PROVIDER_TAG.into(), self.owner.clone())]),
                        ..Default::default()
                    }),
                    spec: Some(BucketSpec {
                        default_storage_class: ENHANCED_THROUGHPUT,
                    }),
                },
                Some(creation_key(
                    "bucket",
                    &format!("{}/{bucket}", self.project_id()),
                )),
            )
            .await?;
        self.finish(&storage, CREATE_BUCKET, operation).await?;
        Ok(())
    }

    pub(crate) async fn cpu_launch(&self, subnet: String) -> Result<Launch, Error> {
        let region = self.check_project().await?;
        let platforms = self.platforms(self.project_id()).await?;
        let mut choices = Vec::new();
        for platform in platforms {
            let (Some(metadata), Some(spec)) = (platform.metadata, platform.spec) else {
                continue;
            };
            if !metadata.name.starts_with("cpu-") {
                continue;
            }
            for preset in spec.presets {
                let Some((cpus, _)) = preset.name.split_once("vcpu-") else {
                    continue;
                };
                let Ok(cpus) = cpus.parse::<u32>() else {
                    continue;
                };
                if (4..=8).contains(&cpus) {
                    choices.push((cpus, metadata.name.clone(), preset.name));
                }
            }
        }
        choices.sort();
        let unavailable = |reason| Error::StagingVmUnavailable {
            project: self.project_id().into(),
            region: region.clone(),
            reason,
        };
        if choices.is_empty() {
            return Err(unavailable(
                "Nebius returned no CPU preset with 4 to 8 vCPUs.",
            ));
        }
        self.find_public_image(&region, |images| {
            for (.., platform, preset) in &choices {
                for image in images {
                    let (Some(metadata), Some(spec), Some(status)) = (&image.metadata, &image.spec, &image.status)
                    else {
                        continue;
                    };
                    if staging_image(spec, status, platform)
                        && id_has_prefix(&metadata.id, "computeimage-")
                    {
                        return Some((platform.clone(), preset.clone(), metadata.id.clone()));
                    }
                }
            }
            None
        })
        .await?
        .map(|(platform, preset, image_id)| Launch {
            project_id: self.project_id().into(),
            platform,
            preset,
            subnet_id: subnet,
            image_id,
        })
        .ok_or_else(|| unavailable(
            "Nebius returned no ready AMD64 Ubuntu 24.04 driverless image for the available CPU platforms.",
        ))
    }

    pub(crate) async fn create_cpu(&self, request: &InstanceRequest) -> Result<(), Error> {
        let id = request.id;
        if self.owned_vm(id, None).await?.is_some() {
            return Ok(());
        }
        let operation = self.submit_vm(request, None).await?;
        if let Some(error) = Diagnostic::operation(CREATE_VM, &operation) {
            return Err(error.into());
        }
        if operation.resource_id.is_empty() {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
}

fn staging_image(spec: &PublicImageSpec, status: &PublicImageStatus, platform: &str) -> bool {
    status.state == 2
        && spec.cpu_architecture == 1
        && matches!(
            spec.image_family.as_str(),
            "ubuntu24.04-driverless" | "ubuntu24.04"
        )
        && (spec.recommended_platforms.is_empty()
            || spec
                .recommended_platforms
                .iter()
                .any(|item| item == platform))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_ubuntu_driverless_amd64_image_for_staging() {
        let mut spec = PublicImageSpec {
            image_family: "ubuntu24.04-driverless".into(),
            cpu_architecture: 1,
            recommended_platforms: vec!["cpu-d3".into()],
        };
        let ready = PublicImageStatus { state: 2 };
        assert!(staging_image(&spec, &ready, "cpu-d3"));
        assert!(!staging_image(&spec, &ready, "cpu-x1"));
        assert!(!staging_image(
            &spec,
            &PublicImageStatus { state: 1 },
            "cpu-d3"
        ));
        spec.cpu_architecture = 2;
        assert!(!staging_image(&spec, &ready, "cpu-d3"));
        spec.cpu_architecture = 1;
        spec.image_family = "ubuntu24.04-cuda13.0".into();
        assert!(!staging_image(&spec, &ready, "cpu-d3"));
    }
}
