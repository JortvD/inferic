use crate::{Credentials, Error, Settings, auth::Auth, id_has_prefix, transport::channel};
use std::{sync::Arc, time::Duration};
use tonic::transport::Channel;
use uuid::Uuid;

const COMPUTE: &str = "https://compute.api.nebius.cloud";
const IAM: &str = "https://cpl.iam.api.nebius.cloud";
pub(crate) const PRICING: &str = "https://pricing-policies.billing-cpl.api.nebius.cloud";

pub fn storage_host(region: &str) -> String {
    format!("storage.{region}.nebius.cloud")
}

#[derive(Clone)]
pub struct Nebius {
    pub(crate) settings: Settings,
    pub(crate) owner: String,
    pub(crate) auth: Arc<Auth>,
    pub(crate) http: reqwest::Client,
    pub(crate) compute: Channel,
    pub(crate) iam: Channel,
    pub(crate) pricing: Channel,
}

impl Nebius {
    pub fn service_account_id(&self) -> &str {
        &self.auth.credentials.service_account_id
    }

    pub fn new(id: Uuid, settings: Settings, credentials: Credentials) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            settings,
            owner: id.to_string(),
            auth: Arc::new(Auth {
                credentials,
                token: Default::default(),
            }),
            http,
            compute: channel(COMPUTE)?,
            iam: channel(IAM)?,
            pricing: channel(PRICING)?,
        })
    }

    pub(crate) fn with_project(mut self, project: &str) -> Result<Self, Error> {
        if !id_has_prefix(project, "project-") {
            return Err(Error::Invalid);
        }
        self.settings.project_id = project.to_owned();
        Ok(self)
    }

    pub(crate) fn project_id(&self) -> &str {
        &self.settings.project_id
    }
}
