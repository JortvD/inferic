use crate::{
    Error, Nebius, id_has_prefix,
    transport::channel,
    wire::{
        Empty, Id, ListPlatforms, Platform, Profile, Project, PublicImage, PublicImages,
        PublicImagesRequest, Resource,
    },
};

use std::collections::{HashMap, HashSet};

const VPC: &str = "https://vpc.api.nebius.cloud";

fn match_runtime_images(
    images: &[PublicImage],
    platforms: &HashSet<String>,
    matched: &mut HashMap<String, String>,
) {
    const AMD64: i32 = 1;
    const READY: i32 = 2;
    const CUDA13: &str = "ubuntu24.04-cuda13.0";
    for image in images {
        let (Some(metadata), Some(spec), Some(status)) =
            (&image.metadata, &image.spec, &image.status)
        else {
            continue;
        };
        if status.state != READY
            || spec.cpu_architecture != AMD64
            || spec.image_family != CUDA13
            || !id_has_prefix(&metadata.id, "computeimage-")
        {
            continue;
        }
        for platform in &spec.recommended_platforms {
            if platforms.contains(platform) {
                matched
                    .entry(platform.clone())
                    .or_insert_with(|| metadata.id.clone());
            }
        }
    }
}

#[derive(Debug, serde::Serialize)]
pub struct NebiusProject {
    pub id: String,
    pub name: String,
    pub region: String,
    pub enabled: bool,
}

#[derive(Debug, serde::Serialize)]
pub(crate) struct NebiusSubnet {
    pub id: String,
    pub name: String,
}

impl Nebius {
    pub(crate) async fn subnets(&self) -> Result<Vec<NebiusSubnet>, Error> {
        let entries: Vec<Resource<Empty>> = self
            .list(
                &channel(VPC)?,
                "/nebius.vpc.v1.SubnetService/List",
                self.project_id(),
            )
            .await?;
        let mut subnets: Vec<_> = entries
            .into_iter()
            .filter_map(|entry| entry.metadata)
            .filter(|entry| {
                entry.parent_id == self.project_id() && id_has_prefix(&entry.id, "vpcsubnet-")
            })
            .map(|entry| NebiusSubnet {
                id: entry.id,
                name: entry.name,
            })
            .collect();
        subnets.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        Ok(subnets)
    }

    async fn project(&self) -> Result<Project, Error> {
        self.rpc(
            &self.iam,
            "/nebius.iam.v2.ProjectService/Get",
            Id {
                id: self.settings.project_id.clone(),
            },
            None,
        )
        .await
    }

    pub(crate) async fn check_project(&self) -> Result<String, Error> {
        Ok(self.project().await?.spec.ok_or(Error::Unavailable)?.region)
    }

    pub(crate) async fn runtime_image(
        &self,
        region: &str,
        platform: &str,
    ) -> Result<Option<String>, Error> {
        let platforms = HashSet::from([platform.to_owned()]);
        Ok(self
            .runtime_images(region, &platforms)
            .await?
            .remove(platform))
    }

    pub(crate) async fn runtime_images(
        &self,
        region: &str,
        platforms: &HashSet<String>,
    ) -> Result<HashMap<String, String>, Error> {
        let mut matched = HashMap::new();
        self.find_public_image(region, |images| {
            match_runtime_images(images, platforms, &mut matched);
            (matched.len() == platforms.len()).then_some(())
        })
        .await?;
        Ok(matched)
    }

    pub(crate) async fn find_public_image<T>(
        &self,
        region: &str,
        mut select: impl FnMut(&[PublicImage]) -> Option<T>,
    ) -> Result<Option<T>, Error> {
        let mut page_token = String::new();
        for _ in 0..10 {
            let page: PublicImages = self
                .rpc(
                    &self.compute,
                    "/nebius.compute.v1.ImageService/ListPublic",
                    PublicImagesRequest {
                        region: region.into(),
                        page_size: 100,
                        page_token,
                    },
                    None,
                )
                .await?;
            if let Some(choice) = select(&page.items) {
                return Ok(Some(choice));
            }
            page_token = page.next_page_token;
            if page_token.is_empty() {
                return Ok(None);
            }
        }
        Err(Error::Unavailable)
    }

    pub async fn discover_anchor(&mut self) -> Result<String, Error> {
        if self.settings.project_id.is_empty() {
            let profile: Profile = self
                .rpc(
                    &self.iam,
                    "/nebius.iam.v1.ProfileService/Get",
                    Empty {},
                    None,
                )
                .await?;
            self.settings.project_id = profile
                .service_account
                .and_then(|profile| profile.info)
                .and_then(|info| info.metadata)
                .map(|metadata| metadata.parent_id)
                .filter(|id| id_has_prefix(id, "project-"))
                .ok_or(Error::CredentialsRejected)?;
        }
        self.check_project().await?;
        Ok(self.settings.project_id.clone())
    }

    pub async fn projects(&self) -> Result<Vec<NebiusProject>, Error> {
        let anchor = self.project().await?;
        let tenant = anchor
            .metadata
            .as_ref()
            .map(|metadata| metadata.parent_id.as_str())
            .filter(|parent| !parent.is_empty());
        let mut projects = match tenant {
            Some(tenant) => match self
                .list(&self.iam, "/nebius.iam.v2.ProjectService/List", tenant)
                .await
            {
                Ok(projects) => projects,
                Err(error) => return Err(error),
            },
            None => Vec::new(),
        };
        projects.push(anchor);
        let mut projects: Vec<_> = projects
            .into_iter()
            .filter_map(|project: Project| {
                let metadata = project.metadata?;
                let region = project.spec?.region;
                if metadata.id.is_empty() {
                    return None;
                }
                Some(NebiusProject {
                    enabled: self.settings.allows_region(&region)
                        && !self.settings.excluded_projects.contains(&metadata.id),
                    id: metadata.id,
                    name: metadata.name,
                    region,
                })
            })
            .collect();
        projects.sort_by(|a, b| a.id.cmp(&b.id));
        projects.dedup_by(|a, b| a.id == b.id);
        Ok(projects)
    }

    pub(crate) async fn platforms(&self, project: &str) -> Result<Vec<Platform>, Error> {
        self.list_pages(
            &self.compute,
            "/nebius.compute.v1.PlatformService/List",
            |page_token| ListPlatforms {
                parent_id: project.to_owned(),
                page_size: 100,
                page_token,
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{Metadata, PublicImageSpec, PublicImageStatus};

    #[test]
    fn b200_catalog_matches_exact_platform_and_cuda_architecture() {
        let platforms = HashSet::from(["gpu-b200-sxm".to_owned(), "gpu-b200-sxm-a".to_owned()]);
        let image = |id: &str, platform: &str, arch, state, family: &str| PublicImage {
            metadata: Some(Metadata {
                id: format!("computeimage-{id}"),
                ..Default::default()
            }),
            spec: Some(PublicImageSpec {
                image_family: family.into(),
                cpu_architecture: arch,
                recommended_platforms: vec![platform.into()],
            }),
            status: Some(PublicImageStatus { state }),
        };
        let mut matched = HashMap::new();
        match_runtime_images(
            &[
                image("arm", "gpu-b200-sxm-a", 2, 2, "ubuntu24.04-cuda13.0"),
                image("notready", "gpu-b200-sxm-a", 1, 1, "ubuntu24.04-cuda13.0"),
                image("oldcuda", "gpu-b200-sxm-a", 1, 2, "ubuntu24.04-cuda12.8"),
                image("us", "gpu-b200-sxm", 1, 2, "ubuntu24.04-cuda13.0"),
            ],
            &platforms,
            &mut matched,
        );
        assert!(matched.contains_key("gpu-b200-sxm"));
        assert!(!matched.contains_key("gpu-b200-sxm-a"));
        match_runtime_images(
            &[image("me", "gpu-b200-sxm-a", 1, 2, "ubuntu24.04-cuda13.0")],
            &platforms,
            &mut matched,
        );
        assert_eq!(matched["gpu-b200-sxm-a"], "computeimage-me");
    }
}
