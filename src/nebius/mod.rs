mod auth;
mod diagnostics;
mod install;
pub mod market;
mod wire;
pub use diagnostics::Diagnostic;
use diagnostics::{CREATE_POLICY, CREATE_VM, safe_reference};

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use prost::Message;
use tonic::codegen::http::uri::PathAndQuery;
use tonic::{
    Code, Request as GrpcRequest,
    client::Grpc,
    codec::CompressionEncoding,
    transport::{Channel, ClientTlsConfig, Endpoint},
};
use tonic_prost::ProstCodec;
use uuid::Uuid;

use crate::provider::{
    Error, Instance, InstanceRequest, Launch, Offer, Provider, Request, Settings, Status,
};
pub use auth::{Credentials, generate_key_pair, id_has_prefix};
use wire::*;

const COMPUTE: &str = "https://compute.api.nebius.cloud";
const VPC: &str = "https://vpc.api.nebius.cloud";
const IAM: &str = "https://cpl.iam.api.nebius.cloud";
const PRICING: &str = "https://pricing-policies.billing-cpl.api.nebius.cloud";
const TAG: &str = "inferic-instance-id";
const PROVIDER_TAG: &str = "inferic-provider-id";
const LIST_OPERATIONS: &str = "/nebius.common.v1.OperationService/List";
const CREATE_POLICY_REQUEST: &str =
    "type.googleapis.com/nebius.billing.v1.CreatePricingPolicyRequest";

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct NebiusProject {
    pub id: String,
    pub name: String,
    pub region: String,
    pub enabled: bool,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct NebiusSubnet {
    pub id: String,
    pub name: String,
}

#[derive(Clone)]
pub struct Nebius {
    settings: Settings,
    owner: String,
    auth: Arc<auth::Auth>,
    http: reqwest::Client,
    compute: Channel,
    iam: Channel,
    pricing: Channel,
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
            auth: Arc::new(auth::Auth {
                credentials,
                token: Default::default(),
            }),
            http,
            compute: channel(COMPUTE)?,
            iam: channel(IAM)?,
            pricing: channel(PRICING)?,
        })
    }

    pub fn with_project(mut self, project: &str) -> Result<Self, Error> {
        if !id_has_prefix(project, "project-") {
            return Err(Error::Invalid);
        }
        self.settings.project_id = project.to_owned();
        Ok(self)
    }

    pub fn project_id(&self) -> &str {
        &self.settings.project_id
    }

    pub fn preferred_gpu(&self) -> Option<crate::provider::GpuPreference> {
        self.settings.preferred_gpu
    }

    pub fn max_gpu_hour_cents(&self) -> u32 {
        self.settings.max_gpu_hour_cents
    }

    pub async fn subnet_in_project(&self, subnet_id: &str) -> Result<bool, Error> {
        let subnet: Resource<Empty> = self
            .rpc(
                &channel(VPC)?,
                "/nebius.vpc.v1.SubnetService/Get",
                Id {
                    id: subnet_id.to_owned(),
                },
                true,
                None,
            )
            .await?;
        Ok(subnet
            .metadata
            .is_some_and(|metadata| metadata.parent_id == self.settings.project_id))
    }

    pub async fn subnets(&self) -> Result<Vec<NebiusSubnet>, Error> {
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

    async fn rpc<I, O>(
        &self,
        channel: &Channel,
        path: &'static str,
        input: I,
        authenticated: bool,
        key: Option<Uuid>,
    ) -> Result<O, Error>
    where
        I: Message + Send + Sync + 'static,
        O: Message + Default + Send + Sync + 'static,
    {
        let mut request = GrpcRequest::new(input);
        request.set_timeout(Duration::from_secs(12));
        if authenticated {
            let bearer = self.auth.bearer(&self.http).await?;
            let mut value = format!("Bearer {}", bearer.as_str())
                .parse::<tonic::metadata::MetadataValue<_>>()
                .map_err(|_| Error::Access)?;
            value.set_sensitive(true);
            request.metadata_mut().insert("authorization", value);
        }
        if let Some(key) = key {
            request.metadata_mut().insert(
                "x-idempotency-key",
                key.to_string().parse().map_err(|_| Error::Invalid)?,
            );
        }
        let mut client = Grpc::new(channel.clone()).accept_compressed(CompressionEncoding::Gzip);
        let stage = match path {
            "/nebius.compute.v1.InstanceService/Create" => CREATE_VM,
            "/nebius.billing.v1.PricingPolicyService/Create" => CREATE_POLICY,
            "/nebius.storage.v1.BucketService/Create" => diagnostics::CREATE_BUCKET,
            "/nebius.storage.v1.BucketService/GetByName" => "Object Storage bucket lookup",
            "/nebius.common.v1.OperationService/Get" => "operation lookup",
            "/nebius.compute.v1.InstanceService/Delete" => "VM deletion",
            "/nebius.compute.v1.DiskService/Delete" => "boot disk deletion",
            "/nebius.billing.v1.PricingPolicyService/Delete" => "spot pricing policy deletion",
            "/nebius.iam.v2.ProjectService/Get" => "project lookup",
            "/nebius.iam.v2.ProjectService/List" => "project discovery",
            "/nebius.vpc.v1.SubnetService/List" => "subnet discovery",
            "/nebius.compute.v1.PlatformService/List" => "platform discovery",
            "/nebius.compute.v1.ImageService/ListPublic" => "public image lookup",
            _ => path,
        };
        client.ready().await.map_err(|_| {
            Error::from(Diagnostic::rpc(
                stage,
                tonic::Status::unavailable("transport unavailable"),
            ))
        })?;
        client
            .unary(
                request,
                PathAndQuery::from_static(path),
                ProstCodec::default(),
            )
            .await
            .map(tonic::Response::into_inner)
            .map_err(|status| {
                if status.code() == Code::NotFound
                    && (path.ends_with("/GetByName") || path.ends_with("/Delete"))
                {
                    return Error::Missing;
                }
                Diagnostic::rpc(stage, status).into()
            })
    }

    async fn list<T>(
        &self,
        channel: &Channel,
        path: &'static str,
        parent_id: &str,
    ) -> Result<Vec<T>, Error>
    where
        T: Message + Default + std::fmt::Debug + Send + Sync + 'static,
    {
        let mut page_token = String::new();
        let mut results = Vec::new();
        for _ in 0..100 {
            let page: Page<T> = self
                .rpc(
                    channel,
                    path,
                    List {
                        parent_id: parent_id.to_owned(),
                        page_size: 100,
                        page_token,
                    },
                    true,
                    None,
                )
                .await?;
            results.extend(page.items);
            page_token = page.next_page_token;
            if page_token.is_empty() {
                return Ok(results);
            }
        }
        Err(Error::Unavailable)
    }

    async fn project(&self) -> Result<Project, Error> {
        self.rpc(
            &self.iam,
            "/nebius.iam.v2.ProjectService/Get",
            Id {
                id: self.settings.project_id.clone(),
            },
            true,
            None,
        )
        .await
    }

    pub async fn check_project(&self) -> Result<String, Error> {
        Ok(self.project().await?.spec.ok_or(Error::Unavailable)?.region)
    }

    pub async fn runtime_image(
        &self,
        region: &str,
        platform: &str,
    ) -> Result<Option<String>, Error> {
        const AMD64: i32 = 1;
        const READY: i32 = 2;
        const CUDA13: &str = "ubuntu24.04-cuda13.0";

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
                    true,
                    None,
                )
                .await?;
            if let Some(id) = page.items.into_iter().find_map(|image| {
                let metadata = image.metadata?;
                let spec = image.spec?;
                (image.status?.state == READY
                    && spec.cpu_architecture == AMD64
                    && spec.image_family == CUDA13
                    && spec
                        .recommended_platforms
                        .iter()
                        .any(|item| item == platform)
                    && id_has_prefix(&metadata.id, "computeimage-"))
                .then_some(metadata.id)
            }) {
                return Ok(Some(id));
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
                    true,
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

    pub async fn connection(&self) -> Result<(Vec<NebiusProject>, Vec<Offer>), Error> {
        let projects = self.projects().await?;
        let prices = market::current().await?;
        let mut offers = Vec::new();
        for project in projects.iter().filter(|project| project.enabled) {
            match self
                .project_offers(&project.id, &project.region, &prices)
                .await
            {
                Ok(items) => offers.extend(items),
                Err(error)
                    if project.id != self.settings.project_id
                        && matches!(error, Error::Access | Error::Missing) => {}
                Err(Error::Nebius(error))
                    if project.id != self.settings.project_id
                        && matches!(error.code(), Code::PermissionDenied | Code::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        offers.sort_by_key(|offer| {
            offer
                .gpu_hour_microusd
                .saturating_mul(u64::from(offer.count))
        });
        Ok((projects, offers))
    }

    /// Check the exact project, GPU and preset used by the launch.
    pub async fn validate_launch_offer(
        &self,
        launch: &Launch,
        minimum_vram_gb: u32,
    ) -> Result<Offer, Error> {
        if launch
            .project_id
            .as_deref()
            .is_some_and(|project| project != self.project_id())
        {
            return Err(Error::Invalid);
        }
        if self
            .settings
            .excluded_projects
            .contains(&self.settings.project_id)
            || (!self.settings.allowed_platforms.is_empty()
                && !self.settings.allowed_platforms.contains(&launch.platform))
        {
            return Err(Error::OfferUnavailable);
        }
        let (region, prices) = tokio::try_join!(self.check_project(), market::current())?;
        if !self.settings.allows_region(&region) {
            return Err(Error::OfferUnavailable);
        }
        let hourly_microusd = prices
            .iter()
            .filter(|quote| quote.region == region && quote.platform == launch.platform)
            .map(|quote| quote.microusd)
            .max()
            .ok_or(Error::OfferUnavailable)?;
        let cap_cents = self.settings.max_gpu_hour_cents;
        if hourly_microusd > u64::from(cap_cents) * 10_000 {
            return Err(Error::Price {
                hourly_microusd,
                cap_cents,
            });
        }
        self.project_offers(self.project_id(), &region, &prices)
            .await?
            .into_iter()
            .find(|offer| {
                offer.platform == launch.platform
                    && offer.preset == launch.preset
                    && offer.count == 1
                    && offer.vram_gb_per_gpu >= minimum_vram_gb
            })
            .ok_or(Error::OfferUnavailable)
    }

    pub async fn project_offers(
        &self,
        project: &str,
        region: &str,
        market: &[market::Price],
    ) -> Result<Vec<Offer>, Error> {
        let mut prices = HashMap::<&str, u64>::new();
        for quote in market.iter().filter(|quote| quote.region == region) {
            let price = prices.entry(&quote.platform).or_default();
            *price = (*price).max(quote.microusd);
        }
        let mut page_token = String::new();
        let mut results = Vec::new();
        for _ in 0..100 {
            let page: Page<Platform> = self
                .rpc(
                    &self.compute,
                    "/nebius.compute.v1.PlatformService/List",
                    ListPlatforms {
                        parent_id: project.to_owned(),
                        page_size: 100,
                        page_token,
                    },
                    true,
                    None,
                )
                .await?;
            for entry in page.items {
                let (Some(metadata), Some(spec), Some(status)) =
                    (entry.metadata, entry.spec, entry.status)
                else {
                    continue;
                };
                let Some(price) = prices.get(metadata.name.as_str()) else {
                    continue;
                };
                if !status.allowed_for_preemptibles || spec.gpu_memory_gigabytes <= 0 {
                    continue;
                }
                for preset in spec.presets {
                    let Some(resources) = preset.resources.filter(|item| item.gpu_count > 0) else {
                        continue;
                    };
                    let offer = Offer {
                        project_id: project.to_owned(),
                        region: region.to_owned(),
                        platform: metadata.name.clone(),
                        preset: preset.name,
                        gpu: spec.human_readable_name.clone(),
                        count: resources.gpu_count as u32,
                        vram_gb_per_gpu: spec.gpu_memory_gigabytes as u32,
                        gpu_hour_microusd: *price,
                    };
                    if offer.allowed_by(&self.settings) {
                        results.push(offer);
                    }
                }
            }
            page_token = page.next_page_token;
            if page_token.is_empty() {
                results.sort_by_key(|offer| {
                    offer
                        .gpu_hour_microusd
                        .saturating_mul(u64::from(offer.count))
                });
                return Ok(results);
            }
        }
        Err(Error::Unavailable)
    }

    fn metadata(&self, id: Uuid) -> Metadata {
        Metadata {
            name: name(id),
            parent_id: self.settings.project_id.clone(),
            labels: HashMap::from([
                (TAG.into(), id.to_string()),
                (PROVIDER_TAG.into(), self.owner.clone()),
            ]),
            ..Default::default()
        }
    }

    fn own_id(&self, metadata: &Metadata) -> Option<Uuid> {
        if metadata.labels.get(PROVIDER_TAG)? != &self.owner
            || metadata.parent_id != self.settings.project_id
        {
            return None;
        }
        Uuid::parse_str(metadata.labels.get(TAG)?).ok()
    }

    async fn by_name<T>(
        &self,
        channel: &Channel,
        path: &'static str,
        resource: String,
    ) -> Result<Option<T>, Error>
    where
        T: Message + Default + std::fmt::Debug + Send + Sync + 'static,
    {
        match self
            .rpc(
                channel,
                path,
                Name {
                    parent_id: self.settings.project_id.clone(),
                    name: resource,
                },
                true,
                None,
            )
            .await
        {
            Ok(value) => Ok(Some(value)),
            Err(Error::Missing) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn finish(
        &self,
        channel: &Channel,
        stage: &'static str,
        mut operation: Operation,
    ) -> Result<String, Error> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if operation.finished_at.is_some() || operation.status.is_some() {
                if let Some(diagnostic) = Diagnostic::operation(stage, &operation) {
                    return Err(diagnostic.into());
                }
                return Ok(operation.resource_id);
            }
            if operation.id.is_empty() {
                return Err(
                    Diagnostic::rpc(stage, tonic::Status::internal("operation has no ID")).into(),
                );
            }
            let id = operation.id;
            let next = tokio::time::timeout_at(deadline, async {
                tokio::time::sleep(Duration::from_millis(750)).await;
                self.rpc(
                    channel,
                    "/nebius.common.v1.OperationService/Get",
                    Id { id: id.clone() },
                    true,
                    None,
                )
                .await
            })
            .await;
            operation = next.map_err(|_| Error::OperationPending {
                stage,
                id: safe_reference(&id).unwrap_or_else(|| "unavailable".into()),
            })??;
        }
    }

    async fn owned_vm(&self, id: Uuid) -> Result<Option<Vm>, Error> {
        let Some(vm) = self
            .by_name::<Vm>(
                &self.compute,
                "/nebius.compute.v1.InstanceService/GetByName",
                name(id),
            )
            .await?
        else {
            return Ok(None);
        };
        let metadata = vm.metadata.as_ref().ok_or(Error::Unavailable)?;
        if self.own_id(metadata) != Some(id) {
            return Err(Error::Rejected);
        }
        Ok(Some(vm))
    }

    async fn vm(&self, id: Uuid) -> Result<Option<Instance>, Error> {
        let Some(vm) = self.owned_vm(id).await? else {
            return Ok(None);
        };
        let metadata = vm.metadata.ok_or(Error::Unavailable)?;
        let mut status = observed_vm_status(vm.status.as_ref(), None);
        let mut diagnostic = match vm.status.as_ref().map(VmStatus::state) {
            Some(VmState::Stopping) => {
                Some("Nebius reports VM state STOPPING. The stop cause is still unknown.".into())
            }
            Some(VmState::Deleting) => Some("Nebius reports VM state DELETING.".into()),
            _ => None,
        };
        if let Some(vm_status) = vm
            .status
            .as_ref()
            .filter(|status| needs_create_outcome(status))
        {
            let policy = vm.spec.and_then(|spec| spec.spot_pricing_policy);
            let (operations, policy, maintenance) = tokio::join!(
                tokio::time::timeout(
                    Duration::from_secs(3),
                    self.resource_operations(&metadata.id)
                ),
                self.pricing_context(policy.as_ref().map(|policy| policy.id.as_str())),
                self.maintenance_reason(&metadata.id, &vm_status.maintenance_event_id),
            );
            let operations = operations.ok().and_then(Result::ok);
            let operations_observed = operations.is_some();
            let operations = operations.unwrap_or_default();
            let create = operations
                .iter()
                .find(|operation| is_operation(operation, "Create", "Create Instance"));
            let outcome = create.and_then(completed_operation_code);
            status = observed_vm_status(Some(vm_status), outcome);
            diagnostic = match status {
                Status::ProvisioningFailed => create
                    .and_then(|operation| Diagnostic::operation(CREATE_VM, operation))
                    .map(|error| error.with_policy(policy).to_string()),
                _ => {
                    let mut line =
                        stop_diagnostic(vm_status, &operations, operations_observed, policy);
                    if let Some(reason) = maintenance {
                        line.push_str(&format!(" · maintenance reason {reason}"));
                    }
                    Some(line)
                }
            };
        }
        Ok(Some(Instance {
            id: metadata.id,
            status,
            diagnostic,
        }))
    }

    async fn resource_operations(&self, id: &str) -> Result<Vec<Operation>, Error> {
        let page: Page<Operation> = self
            .rpc(
                &self.compute,
                LIST_OPERATIONS,
                ResourceOperations {
                    resource_id: id.to_owned(),
                    page_size: 50,
                },
                true,
                None,
            )
            .await?;
        Ok(page
            .items
            .into_iter()
            .filter(|operation| operation.resource_id == id)
            .collect())
    }

    pub async fn historical_stop(
        &self,
        id: &str,
        since: i64,
    ) -> Result<Option<(i64, String)>, Error> {
        if !id_has_prefix(id, "computeinstance-") {
            return Err(Error::Invalid);
        }
        let operations = self.resource_operations(id).await?;
        Ok(lifecycle_evidence(&operations).filter(|(at, _)| *at >= since))
    }

    async fn maintenance_reason(&self, instance_id: &str, event_id: &str) -> Option<&'static str> {
        if !id_has_prefix(event_id, "computemaintenance-") {
            return None;
        }
        let event: MaintenanceEvent = tokio::time::timeout(
            Duration::from_secs(3),
            self.rpc(
                &self.compute,
                "/nebius.compute.v1.MaintenanceService/GetByInstance",
                Id {
                    id: instance_id.to_owned(),
                },
                true,
                None,
            ),
        )
        .await
        .ok()?
        .ok()?;
        if event.id != event_id {
            return None;
        }
        known_maintenance_reason(&event.status?.maintenance_reason)
    }

    async fn pricing_context(&self, id: Option<&str>) -> Option<&'static str> {
        let id = id.filter(|id| id_has_prefix(id, "pricingpolicy-"))?;
        let policy: PricingPolicy = tokio::time::timeout(
            Duration::from_secs(3),
            self.rpc(
                &self.pricing,
                "/nebius.billing.v1.PricingPolicyService/Get",
                Id { id: id.to_owned() },
                true,
                None,
            ),
        )
        .await
        .ok()?
        .ok()?;
        pricing_context(policy.status?)
    }

    async fn policy(&self, id: Uuid) -> Result<Option<String>, Error> {
        let entry = self
            .by_name::<Resource<PricingSpec>>(
                &self.pricing,
                "/nebius.billing.v1.PricingPolicyService/GetByName",
                name(id),
            )
            .await?;
        let Some(entry) = entry else {
            return Ok(None);
        };
        let metadata = entry.metadata.ok_or(Error::Unavailable)?;
        if self.own_id(&metadata) == Some(id) {
            return Ok(Some(metadata.id));
        }
        if metadata.parent_id != self.settings.project_id
            || metadata.name != name(id)
            || !id_has_prefix(&metadata.id, "pricingpolicy-")
            || metadata.labels.contains_key(TAG)
            || metadata.labels.contains_key(PROVIDER_TAG)
        {
            return Err(Error::Rejected);
        }
        let operations: Vec<Operation> = self
            .list(&self.pricing, LIST_OPERATIONS, &metadata.id)
            .await?;
        if !operations.iter().any(|operation| {
            policy_created_for(
                operation,
                &metadata,
                &self.metadata(id),
                &self.auth.credentials.service_account_id,
            )
        }) {
            return Err(Error::Rejected);
        }
        Ok(Some(metadata.id))
    }

    async fn create(&self, request: &InstanceRequest) -> Result<Instance, Error> {
        if request
            .launch
            .project_id
            .as_deref()
            .is_some_and(|project| project != self.project_id())
        {
            return Err(Error::Invalid);
        }
        let id = request.id;
        if let Some(instance) = self.vm(id).await? {
            return Ok(instance);
        }
        let offer = self
            .validate_launch_offer(&request.launch, request.minimum_vram_gb)
            .await?;
        let policy = match self.policy(id).await? {
            Some(policy) => policy,
            None => {
                let cents = self.settings.max_gpu_hour_cents;
                let operation = self
                    .rpc(
                        &self.pricing,
                        "/nebius.billing.v1.PricingPolicyService/Create",
                        Resource {
                            metadata: Some(self.metadata(id)),
                            spec: Some(PricingSpec {
                                compute_instance_spec: Some(ComputeSpec {
                                    v1: Some(SpotCompute {
                                        platform: offer.platform.clone(),
                                    }),
                                }),
                                pricing: Some(Pricing {
                                    max_price_v1: Some(MaxPrice {
                                        max_price: format!("{}.{:02}0", cents / 100, cents % 100),
                                    }),
                                }),
                            }),
                        },
                        true,
                        Some(creation_key("spot-policy", &id.to_string())),
                    )
                    .await?;
                self.finish(&self.pricing, CREATE_POLICY, operation).await?
            }
        };
        if policy.is_empty() {
            return Err(Error::Unavailable);
        }
        let metadata = self.metadata(id);
        let operation: Result<Operation, Error> = self
            .rpc(
                &self.compute,
                "/nebius.compute.v1.InstanceService/Create",
                Resource {
                    metadata: Some(metadata.clone()),
                    spec: Some(VmSpec {
                        resources: Some(Resources {
                            platform: offer.platform,
                            preset: offer.preset,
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
                        preemptible: Some(Preemptible { on_preemption: 1 }),
                        spot_pricing_policy: Some(Id { id: policy.clone() }),
                    }),
                },
                true,
                Some(creation_key("spot-vm", &id.to_string())),
            )
            .await;
        let operation = match operation {
            Ok(operation) => operation,
            Err(Error::Nebius(error)) => {
                return Err(error
                    .with_policy(self.pricing_context(Some(&policy)).await)
                    .into());
            }
            Err(error) => return Err(error),
        };
        let failure = match Diagnostic::operation(CREATE_VM, &operation) {
            Some(error) => Some(error.with_policy(self.pricing_context(Some(&policy)).await)),
            None => None,
        };
        if operation.resource_id.is_empty() {
            if let Some(error) = failure {
                return Err(error.into());
            }
            return Err(Error::Unavailable);
        }
        Ok(Instance {
            status: if failure.is_some() {
                Status::ProvisioningFailed
            } else {
                Status::Booting
            },
            id: operation.resource_id,
            diagnostic: failure.map(|error| error.to_string()),
        })
    }

    async fn delete(
        &self,
        channel: &Channel,
        path: &'static str,
        id: String,
    ) -> Result<bool, Error> {
        match self
            .rpc::<_, Operation>(channel, path, Id { id }, true, None)
            .await
        {
            Ok(operation) => {
                let stage = match path {
                    "/nebius.compute.v1.DiskService/Delete" => "boot disk deletion",
                    "/nebius.billing.v1.PricingPolicyService/Delete" => {
                        "spot pricing policy deletion"
                    }
                    _ => "VM deletion",
                };
                match Diagnostic::operation(stage, &operation) {
                    Some(error) => Err(error.into()),
                    None => Ok(false),
                }
            }
            Err(Error::Missing) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn terminate(&self, id: Uuid) -> Result<bool, Error> {
        if let Some(vm) = self.owned_vm(id).await? {
            let metadata = vm.metadata.ok_or(Error::Unavailable)?;
            return self
                .delete(
                    &self.compute,
                    "/nebius.compute.v1.InstanceService/Delete",
                    metadata.id,
                )
                .await;
        }
        let disk = self
            .by_name::<Resource<DiskSpec>>(
                &self.compute,
                "/nebius.compute.v1.DiskService/GetByName",
                format!("{}-boot", name(id)),
            )
            .await?;
        if let Some(metadata) = disk.and_then(|disk| disk.metadata) {
            if self.own_id(&metadata) != Some(id) {
                return Err(Error::Rejected);
            }
            return self
                .delete(
                    &self.compute,
                    "/nebius.compute.v1.DiskService/Delete",
                    metadata.id,
                )
                .await;
        }
        if let Some(policy) = self.policy(id).await? {
            return self
                .delete(
                    &self.pricing,
                    "/nebius.billing.v1.PricingPolicyService/Delete",
                    policy,
                )
                .await;
        }
        Ok(true)
    }

    async fn tagged(&self) -> Result<Vec<Uuid>, Error> {
        let vms: Vec<Vm> = self
            .list(
                &self.compute,
                "/nebius.compute.v1.InstanceService/List",
                &self.settings.project_id,
            )
            .await?;
        let disks: Vec<Resource<DiskSpec>> = self
            .list(
                &self.compute,
                "/nebius.compute.v1.DiskService/List",
                &self.settings.project_id,
            )
            .await?;
        let policies: Vec<Resource<PricingSpec>> = self
            .list(
                &self.pricing,
                "/nebius.billing.v1.PricingPolicyService/List",
                &self.settings.project_id,
            )
            .await?;
        Ok(vms
            .into_iter()
            .filter_map(|resource| resource.metadata)
            .chain(disks.into_iter().filter_map(|resource| resource.metadata))
            .chain(
                policies
                    .into_iter()
                    .filter_map(|resource| resource.metadata),
            )
            .filter_map(|metadata| self.own_id(&metadata))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect())
    }
}

fn name(id: Uuid) -> String {
    format!("inferic-{}", id.simple())
}

fn completed_operation_code(operation: &Operation) -> Option<i32> {
    operation.status.as_ref().map(|status| status.code)
}

fn needs_create_outcome(status: &VmStatus) -> bool {
    !status.reconciling && matches!(status.state(), VmState::Stopped | VmState::Error)
}

fn is_operation(operation: &Operation, action: &str, description: &str) -> bool {
    operation.description == description
        || operation.request.as_ref().is_some_and(|request| {
            request
                .type_url
                .strip_prefix("type.googleapis.com/nebius.compute.v1.")
                .and_then(|name| name.strip_suffix("InstanceRequest"))
                == Some(action)
        })
}

fn pricing_context(status: PricingPolicyStatus) -> Option<&'static str> {
    match (status.state, status.scheduling_state) {
        (2, 2) => Some("Nebius reports the spot price is above the policy cap for scheduling"),
        (1, _) => Some("the spot pricing policy is still being created"),
        (3, _) => Some("the spot pricing policy is being deleted"),
        (4, _) => Some("the spot pricing policy is being updated"),
        _ => None,
    }
}

fn known_maintenance_reason(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "HW_GPU_PCI_FALLEN_OFF_BUS" => "GPU fell off the PCI bus",
        "HW_GPU_PCI_CONFIG_ERROR" => "GPU PCI configuration error",
        "HW_GPU_NVLINK_DOWN" => "GPU NVLink down",
        "HW_GPU_XID_62" => "GPU microcontroller halted (Xid 62)",
        "HW_GPU_XID_109" => "GPU context-switch timeout (Xid 109)",
        "HW_GPU_XID_119" => "GPU system processor timeout (Xid 119)",
        "HW_GPU_FW_VERSION_UNAVAILABLE" => "GPU firmware version unavailable",
        "HW_GPU_DRIVER_INIT_FAILED" => "NVIDIA driver initialization failed",
        "HW_IB_LINK_DOWN" => "InfiniBand link down",
        "HW_IB_PCI_FALLEN_OFF_BUS" => "InfiniBand adapter fell off the PCI bus",
        "HW_IB_PCI_CONFIG_ERROR" => "InfiniBand PCI configuration error",
        "HW_NODE_OFFLINE" => "VM host went offline",
        "OTHER" => "other provider maintenance",
        _ => return None,
    })
}

fn lifecycle_evidence(operations: &[Operation]) -> Option<(i64, String)> {
    let lifecycle = operations
        .iter()
        .filter_map(|operation| {
            let finished = operation.finished_at.as_ref()?.seconds;
            if completed_operation_code(operation) != Some(0) {
                return None;
            }
            let description = operation.description.as_str();
            let reason = if matches!(description, "Preempt Instance" | "Instance preempted") {
                Some("Nebius recorded spot preemption")
            } else if is_operation(operation, "Stop", "Stop Instance") {
                Some("Nebius recorded a Stop Instance operation")
            } else if is_operation(operation, "Start", "Start Instance") {
                None
            } else {
                return None;
            };
            Some((finished, reason, operation))
        })
        .max_by_key(|(finished, _, _)| *finished);
    match lifecycle {
        Some((_, Some(reason), operation)) => {
            let mut line = reason.to_owned();
            if let Some(id) = safe_reference(&operation.id) {
                line.push_str(&format!(" · operation {id}"));
            }
            Some((operation.finished_at.as_ref()?.seconds, line))
        }
        _ => None,
    }
}

fn stop_diagnostic(
    status: &VmStatus,
    operations: &[Operation],
    operations_observed: bool,
    pricing: Option<&str>,
) -> String {
    let mut line = match lifecycle_evidence(operations) {
        Some((_, line)) => line,
        _ if status.state() == VmState::Error => {
            "Nebius reported VM state ERROR without a confirmed cause".into()
        }
        _ => "Nebius reported a stopped spot VM. Preemption was not confirmed".into(),
    };
    if !operations_observed {
        line.push_str(" · VM operation history unavailable");
    }
    if let Some(id) = safe_reference(&status.maintenance_event_id) {
        line.push_str(&format!(" · associated Nebius maintenance event {id}"));
    }
    if let Some(pricing) = pricing {
        line.push_str(&format!(" · {pricing}"));
    }
    line
}

fn observed_vm_status(status: Option<&VmStatus>, create_code: Option<i32>) -> Status {
    let Some(status) = status else {
        return Status::Booting;
    };
    match (status.state(), status.reconciling, create_code) {
        (VmState::Running, _, _) => Status::Ready,
        (VmState::Deleting, _, _) => Status::Stopped,
        (VmState::Stopped | VmState::Error, false, Some(code)) if code != 0 => {
            Status::ProvisioningFailed
        }
        (VmState::Stopped, false, _) => Status::Stopped,
        (VmState::Error, false, _) => Status::RuntimeError,
        _ => Status::Booting,
    }
}

fn policy_created_for(
    operation: &Operation,
    actual: &Metadata,
    expected: &Metadata,
    service_account: &str,
) -> bool {
    operation.resource_id == actual.id
        && operation.created_by == service_account
        && completed_operation_code(operation) == Some(0)
        && operation.request.as_ref().is_some_and(|request| {
            request.type_url == CREATE_POLICY_REQUEST
                && Resource::<PricingSpec>::decode(request.value.as_slice())
                    .ok()
                    .and_then(|request| request.metadata)
                    .is_some_and(|metadata| {
                        metadata.name == expected.name
                            && metadata.parent_id == expected.parent_id
                            && expected
                                .labels
                                .iter()
                                .all(|(key, value)| metadata.labels.get(key) == Some(value))
                    })
        })
}

// Resource-scoped keys survive retries and restarts. Nebius parses this header as a UUID.
fn creation_key(operation: &str, resource: &str) -> Uuid {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(format!("inferic-nebius:{operation}:{resource}"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

fn channel(uri: &'static str) -> Result<Channel, Error> {
    Ok(Endpoint::from_static(uri)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(14))
        .tls_config(ClientTlsConfig::new().with_webpki_roots())
        .map_err(|_| Error::Unavailable)?
        .connect_lazy())
}

fn price_microusd(price: &str) -> Option<u64> {
    let (whole, fraction) = price.split_once('.').unwrap_or((price, ""));
    if fraction.len() > 6
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let whole = whole.parse::<u64>().ok()?.checked_mul(1_000_000)?;
    if fraction.is_empty() {
        return Some(whole);
    }
    whole.checked_add(fraction.parse::<u64>().ok()? * 10_u64.pow(6 - fraction.len() as u32))
}

impl Provider for Nebius {
    fn list_offers(&self) -> Request<'_, Vec<Offer>> {
        Box::pin(async { self.connection().await.map(|(_, offers)| offers) })
    }
    fn create_instance<'a>(&'a self, request: &'a InstanceRequest) -> Request<'a, Instance> {
        Box::pin(self.create(request))
    }
    fn get_instance(&self, id: Uuid) -> Request<'_, Option<Instance>> {
        Box::pin(self.vm(id))
    }
    fn terminate_instance(&self, id: Uuid) -> Request<'_, bool> {
        Box::pin(self.terminate(id))
    }
    fn list_tagged_instances(&self) -> Request<'_, Vec<Uuid>> {
        Box::pin(self.tagged())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_reconciliation_before_treating_a_stopped_vm_as_terminal() {
        for state in [VmState::Stopped, VmState::Error] {
            let mut observed = VmStatus {
                state: state as i32,
                reconciling: true,
                ..Default::default()
            };
            assert_eq!(observed_vm_status(Some(&observed), None), Status::Booting);
            observed.reconciling = false;
            let terminal = if state == VmState::Stopped {
                Status::Stopped
            } else {
                Status::RuntimeError
            };
            assert_eq!(observed_vm_status(Some(&observed), None), terminal);
            assert_eq!(observed_vm_status(Some(&observed), Some(0)), terminal);
            assert_eq!(
                observed_vm_status(Some(&observed), Some(10)),
                Status::ProvisioningFailed
            );
        }
    }

    #[test]
    fn attributes_preemption_only_to_explicit_provider_evidence() {
        let stopped = VmStatus {
            state: VmState::Stopped as i32,
            ..Default::default()
        };
        let pricing = pricing_context(PricingPolicyStatus {
            state: 2,
            scheduling_state: 2,
        });
        let line = stop_diagnostic(&stopped, &[], true, pricing);
        assert!(line.contains("Preemption was not confirmed"));
        assert!(line.contains("above the policy cap"));
        let operation = |description: &str, seconds| Operation {
            id: "operation-fixture".into(),
            description: description.into(),
            finished_at: Some(Timestamp { seconds }),
            status: Some(RpcStatus::default()),
            ..Default::default()
        };
        let stopped = operation("Stop Instance", 1);
        assert!(
            lifecycle_evidence(std::slice::from_ref(&stopped))
                .unwrap()
                .1
                .contains("Stop Instance")
        );
        let preempted = operation("Preempt Instance", 2);
        assert!(
            lifecycle_evidence(&[preempted.clone(), stopped])
                .unwrap()
                .1
                .contains("recorded spot preemption")
        );
        let restarted = operation("Start Instance", 3);
        assert!(lifecycle_evidence(&[preempted, restarted]).is_none());
    }

    #[test]
    fn unlabeled_policy_requires_an_exact_successful_creation_by_the_service_account() {
        let expected = Metadata {
            parent_id: "project-test".into(),
            name: "inferic-unique".into(),
            labels: HashMap::from([(TAG.into(), "instance".into())]),
            ..Default::default()
        };
        let mut actual = expected.clone();
        actual.id = "pricingpolicy-test".into();
        actual.labels.clear();
        let encoded_request = |metadata| {
            Resource::<PricingSpec> {
                metadata: Some(metadata),
                spec: None,
            }
            .encode_to_vec()
        };
        let mut operation = Operation {
            created_by: "serviceaccount-test".into(),
            resource_id: actual.id.clone(),
            status: Some(RpcStatus::default()),
            request: Some(Any {
                type_url: CREATE_POLICY_REQUEST.into(),
                value: encoded_request(expected.clone()),
            }),
            ..Default::default()
        };
        let owns = |operation: &Operation| {
            policy_created_for(operation, &actual, &expected, "serviceaccount-test")
        };
        assert!(owns(&operation));
        operation.created_by = "serviceaccount-other".into();
        assert!(!owns(&operation));
        operation.created_by = "serviceaccount-test".into();
        operation.resource_id = "pricingpolicy-other".into();
        assert!(!owns(&operation));
        operation.resource_id.clone_from(&actual.id);
        let mut wrong = expected.clone();
        wrong.parent_id = "project-other".into();
        operation.request.as_mut().expect("fixture request").value = encoded_request(wrong);
        assert!(!owns(&operation));
    }

    #[test]
    fn parses_exact_spot_prices_without_rounding_them_below_the_cap() {
        assert_eq!(price_microusd("1.500001"), Some(1_500_001));
        assert_eq!(price_microusd("0.15"), Some(150_000));
        assert_eq!(price_microusd("3"), Some(3_000_000));
        assert_eq!(price_microusd("1.5000001"), None);
        assert_eq!(price_microusd("-1.2"), None);
    }

    #[tokio::test]
    #[ignore = "read-only live check of Nebius public pricing"]
    async fn public_spot_prices_decode() {
        let prices = market::current()
            .await
            .expect("public Nebius price response");
        assert!(
            prices
                .iter()
                .any(|price| price.region.starts_with("eu-") && price.microusd > 0)
        );
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let history = market::history(now - 86_400, now, false)
            .await
            .expect("public Nebius history");
        assert!(
            history
                .iter()
                .any(|price| price.region.starts_with("eu-") && price.microusd > 0)
        );
    }
}

#[cfg(test)]
mod idempotency_tests {
    use super::*;

    #[test]
    fn creation_keys_are_stable_uuids_scoped_to_the_operation_and_resource() {
        let bucket = "project-fixture/inferic-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let key = creation_key("bucket", bucket);
        let encoded = key.to_string();
        assert_eq!(encoded.len(), 36);
        assert_eq!(Uuid::parse_str(&encoded), Ok(key));
        assert_eq!(creation_key("bucket", bucket), key);
        assert_ne!(creation_key("bucket", "project-other/inferic-fixture"), key);
        let id = "1f24f297-948c-4553-80cd-66ea93c4b3c4";
        let operations = ["staging-vm", "spot-vm", "spot-policy"];
        assert_eq!(
            operations
                .iter()
                .map(|operation| creation_key(operation, id))
                .collect::<std::collections::HashSet<_>>()
                .len(),
            operations.len()
        );
    }
}
