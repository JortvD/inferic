use crate::{
    Error, Nebius,
    diagnostics::{CREATE_POLICY, CREATE_VM, Diagnostic},
    id_has_prefix,
    lifecycle::{
        completed_operation_code, is_operation, known_maintenance_reason, needs_create_outcome,
        observed_vm_status, pricing_context, stop_diagnostic,
    },
    transport::creation_key,
    wire::*,
};
use inferic_provider::{Instance, InstanceRequest, Status};
use prost::Message;
use std::{collections::HashMap, time::Duration};
use tonic::transport::Channel;
use uuid::Uuid;

const TAG: &str = "inferic-instance-id";
pub(crate) const PROVIDER_TAG: &str = "inferic-provider-id";
const LIST_OPERATIONS: &str = "/nebius.common.v1.OperationService/List";
const CREATE_POLICY_REQUEST: &str =
    "type.googleapis.com/nebius.billing.v1.CreatePricingPolicyRequest";

impl Nebius {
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

    pub(crate) async fn owned_vm(
        &self,
        id: Uuid,
        provider_id: Option<&str>,
    ) -> Result<Option<Vm>, Error> {
        let vm = match provider_id {
            Some(provider_id) => match self.get_known_vm(id, provider_id).await {
                Err(Error::Nebius(error)) if error.lookup_can_fallback() => {
                    match self.vm_by_name(id).await? {
                        Some(vm) => Some(vm),
                        None => return Err(Error::Nebius(error)),
                    }
                }
                result => return result,
            },
            None => self.vm_by_name(id).await?,
        };
        let Some(vm) = vm else { return Ok(None) };
        let metadata = vm.metadata.as_ref().ok_or(Error::Unavailable)?;
        if self.own_id(metadata) != Some(id)
            || provider_id.is_some_and(|expected| metadata.id != expected)
        {
            return Err(Error::Rejected);
        }
        Ok(Some(vm))
    }

    async fn vm_by_name(&self, id: Uuid) -> Result<Option<Vm>, Error> {
        self.lookup_cleanup_resource(
            &self.compute,
            "/nebius.compute.v1.InstanceService/GetByName",
            "/nebius.compute.v1.InstanceService/List",
            &name(id),
            |vm: &Vm| vm.metadata.as_ref(),
        )
        .await
    }

    async fn lookup_cleanup_resource<T>(
        &self,
        channel: &Channel,
        get: &'static str,
        list: &'static str,
        target: &str,
        metadata: impl Fn(&T) -> Option<&Metadata> + Send,
    ) -> Result<Option<T>, Error>
    where
        T: Message + Default + std::fmt::Debug + Send + Sync + 'static,
    {
        match self.by_name(channel, get, target.to_owned()).await {
            Err(Error::Nebius(error)) if error.lookup_can_fallback() => {
                let resources = self.list(channel, list, self.project_id()).await?;
                Ok(resources.into_iter().find(|resource| {
                    metadata(resource).is_some_and(|entry| {
                        entry.name == target && entry.parent_id == self.project_id()
                    })
                }))
            }
            result => result,
        }
    }

    pub(crate) async fn confirm_vm_inactive(
        &self,
        id: Uuid,
        provider_id: &str,
    ) -> Result<bool, Error> {
        // With a saved ID, owned_vm only returns absence from a direct lookup.
        Ok(match self.owned_vm(id, Some(provider_id)).await? {
            None => true,
            Some(vm) => vm
                .status
                .is_some_and(|status| status.state() == VmState::Stopped && !status.reconciling),
        })
    }

    async fn get_known_vm(&self, id: Uuid, provider_id: &str) -> Result<Option<Vm>, Error> {
        if !id_has_prefix(provider_id, "computeinstance-") {
            return Err(Error::Invalid);
        }
        match self
            .rpc::<_, Vm>(
                &self.compute,
                "/nebius.compute.v1.InstanceService/Get",
                Id {
                    id: provider_id.to_owned(),
                },
                None,
            )
            .await
        {
            Ok(vm) => {
                let metadata = vm.metadata.as_ref().ok_or(Error::Unavailable)?;
                if metadata.id != provider_id || self.own_id(metadata) != Some(id) {
                    return Err(Error::Rejected);
                }
                Ok(Some(vm))
            }
            Err(Error::Missing) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn vm(
        &self,
        id: Uuid,
        provider_id: Option<&str>,
    ) -> Result<Option<Instance>, Error> {
        let Some(vm) = self.owned_vm(id, provider_id).await? else {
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

    pub(crate) async fn resource_operations(&self, id: &str) -> Result<Vec<Operation>, Error> {
        if !id_has_prefix(id, "computeinstance-") {
            return Err(Error::Invalid);
        }
        let page: Page<Operation> = self
            .rpc(
                &self.compute,
                LIST_OPERATIONS,
                ResourceOperations {
                    resource_id: id.to_owned(),
                    page_size: 50,
                },
                None,
            )
            .await?;
        Ok(page
            .items
            .into_iter()
            .filter(|operation| operation.resource_id == id)
            .collect())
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
            .lookup_cleanup_resource(
                &self.pricing,
                "/nebius.billing.v1.PricingPolicyService/GetByName",
                "/nebius.billing.v1.PricingPolicyService/List",
                &name(id),
                |policy: &Resource<PricingSpec>| policy.metadata.as_ref(),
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

    pub(crate) async fn create(&self, request: &InstanceRequest) -> Result<Instance, Error> {
        if request.launch.project_id != self.project_id() {
            return Err(Error::Invalid);
        }
        let id = request.id;
        if let Some(instance) = self.vm(id, None).await? {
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
                        Some(creation_key("spot-policy", &id.to_string())),
                    )
                    .await?;
                self.finish(&self.pricing, CREATE_POLICY, operation).await?
            }
        };
        if policy.is_empty() {
            return Err(Error::Unavailable);
        }
        let operation = self.submit_vm(request, Some(&policy)).await;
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

    pub(crate) async fn submit_vm(
        &self,
        request: &InstanceRequest,
        policy: Option<&str>,
    ) -> Result<Operation, Error> {
        let metadata = self.metadata(request.id);
        let operation = if policy.is_some() {
            "spot-vm"
        } else {
            "staging-vm"
        };
        self.rpc(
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
                    preemptible: policy.map(|_| Preemptible { on_preemption: 1 }),
                    spot_pricing_policy: policy.map(|id| Id { id: id.into() }),
                }),
            },
            Some(creation_key(operation, &request.id.to_string())),
        )
        .await
    }

    async fn delete(
        &self,
        channel: &Channel,
        path: &'static str,
        id: String,
    ) -> Result<bool, Error> {
        match self
            .rpc::<_, Operation>(channel, path, Id { id }, None)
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

    pub(crate) async fn terminate(
        &self,
        id: Uuid,
        provider_id: Option<&str>,
    ) -> Result<bool, Error> {
        if let Some(vm) = self.owned_vm(id, provider_id).await? {
            let metadata = vm.metadata.ok_or(Error::Unavailable)?;
            return self
                .delete(
                    &self.compute,
                    "/nebius.compute.v1.InstanceService/Delete",
                    metadata.id,
                )
                .await;
        }
        let (disk, policy) = tokio::join!(self.release_disk(id), self.release_policy(id));
        Ok(disk? && policy?)
    }

    async fn release_disk(&self, id: Uuid) -> Result<bool, Error> {
        let disk = self
            .lookup_cleanup_resource(
                &self.compute,
                "/nebius.compute.v1.DiskService/GetByName",
                "/nebius.compute.v1.DiskService/List",
                &format!("{}-boot", name(id)),
                |disk: &Resource<DiskSpec>| disk.metadata.as_ref(),
            )
            .await?;
        let Some(disk) = disk else { return Ok(true) };
        let metadata = disk.metadata.ok_or(Error::Unavailable)?;
        if self.own_id(&metadata) != Some(id) {
            return Err(Error::Rejected);
        }
        self.delete(
            &self.compute,
            "/nebius.compute.v1.DiskService/Delete",
            metadata.id,
        )
        .await
    }

    async fn release_policy(&self, id: Uuid) -> Result<bool, Error> {
        match self.policy(id).await? {
            Some(policy) => {
                self.delete(
                    &self.pricing,
                    "/nebius.billing.v1.PricingPolicyService/Delete",
                    policy,
                )
                .await
            }
            None => Ok(true),
        }
    }
}

fn name(id: Uuid) -> String {
    format!("inferic-{}", id.simple())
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
