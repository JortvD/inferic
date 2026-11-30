use crate::{
    Error, Nebius, id_has_prefix,
    transport::channel,
    wire::{
        Empty, Id, ListPlatforms, Platform, Profile, Project, PublicImage, PublicImages,
        PublicImagesRequest, Resource,
    },
};

const VPC: &str = "https://vpc.api.nebius.cloud";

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
        const AMD64: i32 = 1;
        const READY: i32 = 2;
        const CUDA13: &str = "ubuntu24.04-cuda13.0";

        self.find_public_image(region, |images| {
            images.iter().find_map(|image| {
                let metadata = image.metadata.as_ref()?;
                let spec = image.spec.as_ref()?;
                (image.status.as_ref()?.state == READY
                    && spec.cpu_architecture == AMD64
                    && spec.image_family == CUDA13
                    && spec
                        .recommended_platforms
                        .iter()
                        .any(|item| item == platform)
                    && id_has_prefix(&metadata.id, "computeimage-"))
                .then(|| metadata.id.clone())
            })
        })
        .await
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
