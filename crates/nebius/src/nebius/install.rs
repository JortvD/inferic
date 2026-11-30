use super::*;

impl Nebius {
    pub async fn ensure_bucket(&self, bucket: &str) -> Result<(), Error> {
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
                true,
                Some(creation_key(
                    "bucket",
                    &format!("{}/{bucket}", self.project_id()),
                )),
            )
            .await?;
        self.finish(&storage, diagnostics::CREATE_BUCKET, operation)
            .await?;
        Ok(())
    }

    pub async fn cpu_launch(&self, subnet: String) -> Result<Launch, Error> {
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
        let mut cursor = String::new();
        for _ in 0..10 {
            let page: PublicImages = self
                .rpc(
                    &self.compute,
                    "/nebius.compute.v1.ImageService/ListPublic",
                    PublicImagesRequest {
                        region: region.clone(),
                        page_size: 100,
                        page_token: cursor,
                    },
                    true,
                    None,
                )
                .await?;
            for (.., platform, preset) in &choices {
                for image in &page.items {
                    let (Some(metadata), Some(spec), Some(status)) =
                        (&image.metadata, &image.spec, &image.status)
                    else {
                        continue;
                    };
                    if staging_image(spec, status, platform)
                        && id_has_prefix(&metadata.id, "computeimage-")
                    {
                        return Ok(Launch {
                            project_id: Some(self.project_id().into()),
                            platform: platform.clone(),
                            preset: preset.clone(),
                            subnet_id: subnet,
                            image_id: metadata.id.clone(),
                        });
                    }
                }
            }
            cursor = page.next_page_token;
            if cursor.is_empty() {
                break;
            }
        }
        Err(unavailable(
            "Nebius returned no ready AMD64 Ubuntu 24.04 driverless image for the available CPU platforms.",
        ))
    }

    pub async fn create_cpu(&self, request: &InstanceRequest) -> Result<(), Error> {
        let id = request.id;
        if self.owned_vm(id).await?.is_some() {
            return Ok(());
        }
        let metadata = self.metadata(id);
        let operation: Operation = self
            .rpc(
                &self.compute,
                "/nebius.compute.v1.InstanceService/Create",
                Resource {
                    metadata: Some(metadata.clone()),
                    spec: Some(VmSpec {
                        resources: Some(Resources {
                            platform: request.launch.platform.clone(),
                            preset: request.launch.preset.clone(),
                        }),
                        network_interfaces: vec![NetworkInterface {
                            subnet_id: request.launch.subnet_id.clone(),
                            name: "eth0".into(),
                            ip_address: Some(Empty {}),
                        }],
                        boot_disk: Some(AttachedDisk {
                            attach_mode: 2,
                            managed_disk: Some(ManagedDisk {
                                name: format!("{}-boot", metadata.name),
                                labels: metadata.labels,
                                spec: Some(DiskSpec {
                                    size_gibibytes: request.boot_disk_gib,
                                    disk_type: 1,
                                    source_image_id: request.launch.image_id.clone(),
                                }),
                            }),
                        }),
                        cloud_init_user_data: request.cloud_init.clone(),
                        recovery_policy: 1,
                        ..Default::default()
                    }),
                },
                true,
                Some(creation_key("staging-vm", &id.to_string())),
            )
            .await?;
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
