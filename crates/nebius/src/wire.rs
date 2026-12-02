// Wire projection of nebius/api at 9ddafd40aa07e8545ba9698cec200aadb0894957.
// Field numbers follow the upstream protos. Unused fields are omitted.
use std::collections::HashMap;

use prost::Message;

#[derive(Clone, Message)]
pub struct Id {
    #[prost(string, tag = "1")]
    pub id: String,
}

#[derive(Clone, Message)]
pub struct Name {
    #[prost(string, tag = "1")]
    pub parent_id: String,
    #[prost(string, tag = "2")]
    pub name: String,
}

#[derive(Clone, Message)]
pub struct Metadata {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub parent_id: String,
    #[prost(string, tag = "3")]
    pub name: String,
    #[prost(map = "string, string", tag = "7")]
    pub labels: HashMap<String, String>,
}

#[derive(Clone, Message)]
pub struct Timestamp {
    #[prost(int64, tag = "1")]
    pub seconds: i64,
}

#[derive(Clone, Message)]
pub struct Operation {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub description: String,
    #[prost(message, optional, tag = "3")]
    pub created_at: Option<Timestamp>,
    #[prost(string, tag = "4")]
    pub created_by: String,
    #[prost(message, optional, tag = "5")]
    pub finished_at: Option<Timestamp>,
    #[prost(message, optional, tag = "6")]
    pub request: Option<Any>,
    #[prost(string, tag = "7")]
    pub resource_id: String,
    #[prost(message, optional, tag = "10")]
    pub status: Option<RpcStatus>,
}

#[derive(Clone, Message)]
pub struct Any {
    #[prost(string, tag = "1")]
    pub type_url: String,
    #[prost(bytes = "vec", tag = "2")]
    pub value: Vec<u8>,
}

#[derive(Clone, Message)]
pub struct RpcStatus {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(message, repeated, tag = "3")]
    pub details: Vec<Any>,
}

#[derive(Clone, Message)]
pub struct ServiceError {
    #[prost(string, tag = "2")]
    pub code: String,
    #[prost(int32, tag = "30")]
    pub retry_type: i32,
    #[prost(
        oneof = "ServiceErrorDetail",
        tags = "100, 110, 111, 113, 120, 132, 140, 141, 142, 999"
    )]
    pub detail: Option<ServiceErrorDetail>,
}

// Project only details used by our sanitizer. Other nested fields can contain
// arbitrary messages, request values or policy information.
#[derive(Clone, prost::Oneof)]
pub enum ServiceErrorDetail {
    #[prost(message, tag = "100")]
    BadRequest(BadRequestFields),
    #[prost(message, tag = "110")]
    BadResourceState(Empty),
    #[prost(message, tag = "111")]
    ResourceNotFound(Empty),
    #[prost(message, tag = "113")]
    OutOfRange(Empty),
    #[prost(message, tag = "120")]
    PermissionDenied(Empty),
    #[prost(message, tag = "132")]
    OperationConflict(Empty),
    #[prost(message, tag = "140")]
    TooManyRequests(Empty),
    #[prost(message, tag = "141")]
    QuotaFailure(QuotaFailure),
    #[prost(message, tag = "142")]
    NotEnoughResources(Empty),
    #[prost(message, tag = "999")]
    InternalError(InternalError),
}

#[derive(Clone, Message)]
pub struct BadRequestFields {
    #[prost(message, repeated, tag = "1")]
    pub violations: Vec<BadRequestField>,
}

#[derive(Clone, Message)]
pub struct BadRequestField {
    #[prost(string, tag = "1")]
    pub field: String,
}

#[derive(Clone, Message)]
pub struct QuotaFailure {
    #[prost(message, repeated, tag = "1")]
    pub violations: Vec<QuotaViolation>,
}

#[derive(Clone, Message)]
pub struct QuotaViolation {
    #[prost(string, tag = "3")]
    pub limit: String,
    #[prost(string, tag = "4")]
    pub requested: String,
}

#[derive(Clone, Message)]
pub struct InternalError {
    #[prost(string, tag = "1")]
    pub request_id: String,
    #[prost(string, tag = "2")]
    pub trace_id: String,
}

#[derive(Clone, Message)]
pub struct Project {
    #[prost(message, optional, tag = "1")]
    pub metadata: Option<Metadata>,
    #[prost(message, optional, tag = "2")]
    pub spec: Option<ProjectSpec>,
}

#[derive(Clone, Message)]
pub struct ProjectSpec {
    #[prost(string, tag = "1")]
    pub region: String,
}

#[derive(Clone, Message)]
pub struct List {
    #[prost(string, tag = "1")]
    pub parent_id: String,
    #[prost(int64, tag = "2")]
    pub page_size: i64,
    #[prost(string, tag = "3")]
    pub page_token: String,
}

#[derive(Clone, Message)]
pub struct ListPlatforms {
    #[prost(int64, tag = "1")]
    pub page_size: i64,
    #[prost(string, tag = "2")]
    pub page_token: String,
    #[prost(string, tag = "3")]
    pub parent_id: String,
}

#[derive(Clone, Message)]
pub struct Page<T: Message + Default + std::fmt::Debug> {
    #[prost(message, repeated, tag = "1")]
    pub items: Vec<T>,
    #[prost(string, tag = "2")]
    pub next_page_token: String,
}

#[derive(Clone, Message)]
pub struct SpotPrice {
    #[prost(string, tag = "2")]
    pub title: String,
    #[prost(string, tag = "3")]
    pub region: String,
    #[prost(message, optional, tag = "4")]
    pub compute_instance: Option<SpotCompute>,
    #[prost(message, optional, tag = "5")]
    pub price: Option<SpotValue>,
}

#[derive(Clone, Message)]
pub struct SpotCompute {
    #[prost(string, tag = "1")]
    pub platform: String,
}

#[derive(Clone, Message)]
pub struct SpotValue {
    #[prost(string, tag = "1")]
    pub value: String,
    #[prost(string, tag = "2")]
    pub currency: String,
    #[prost(string, tag = "3")]
    pub unit_title: String,
}

#[derive(Clone, Message)]
pub struct Platform {
    #[prost(message, optional, tag = "1")]
    pub metadata: Option<Metadata>,
    #[prost(message, optional, tag = "2")]
    pub spec: Option<PlatformSpec>,
    #[prost(message, optional, tag = "3")]
    pub status: Option<PlatformStatus>,
}

#[derive(Clone, Message)]
pub struct PlatformSpec {
    #[prost(message, repeated, tag = "1")]
    pub presets: Vec<Preset>,
    #[prost(string, tag = "4")]
    pub human_readable_name: String,
    #[prost(int32, tag = "12")]
    pub gpu_memory_gigabytes: i32,
}

#[derive(Clone, Message)]
pub struct Preset {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub resources: Option<PresetResources>,
}

#[derive(Clone, Message)]
pub struct PresetResources {
    #[prost(int32, tag = "4")]
    pub gpu_count: i32,
}

#[derive(Clone, Message)]
pub struct PlatformStatus {
    #[prost(bool, tag = "3")]
    pub allowed_for_preemptibles: bool,
}

#[derive(Clone, Message)]
pub struct Resource<T: Message + Default + std::fmt::Debug> {
    #[prost(message, optional, tag = "1")]
    pub metadata: Option<Metadata>,
    #[prost(message, optional, tag = "2")]
    pub spec: Option<T>,
}

#[derive(Clone, Message)]
pub struct PricingSpec {
    #[prost(message, optional, tag = "1")]
    pub compute_instance_spec: Option<ComputeSpec>,
    #[prost(message, optional, tag = "2")]
    pub pricing: Option<Pricing>,
}

#[derive(Clone, Message)]
pub struct ComputeSpec {
    #[prost(message, optional, tag = "1")]
    pub v1: Option<SpotCompute>,
}

#[derive(Clone, Message)]
pub struct Pricing {
    #[prost(message, optional, tag = "1")]
    pub max_price_v1: Option<MaxPrice>,
}

#[derive(Clone, Message)]
pub struct MaxPrice {
    #[prost(string, tag = "1")]
    pub max_price: String,
}

#[derive(Clone, Message)]
pub struct Vm {
    #[prost(message, optional, tag = "1")]
    pub metadata: Option<Metadata>,
    #[prost(message, optional, tag = "2")]
    pub spec: Option<VmBillingSpec>,
    #[prost(message, optional, tag = "3")]
    pub status: Option<VmStatus>,
}

#[derive(Clone, Message)]
pub struct VmBillingSpec {
    #[prost(message, optional, tag = "27")]
    pub spot_pricing_policy: Option<Id>,
}

#[derive(Clone, Message)]
pub struct VmStatus {
    #[prost(enumeration = "VmState", tag = "1")]
    pub state: i32,
    #[prost(bool, tag = "5")]
    pub reconciling: bool,
    #[prost(string, tag = "7")]
    pub maintenance_event_id: String,
}

#[derive(Clone, Message)]
pub struct PricingPolicy {
    #[prost(message, optional, tag = "3")]
    pub status: Option<PricingPolicyStatus>,
}

#[derive(Clone, Message)]
pub struct PricingPolicyStatus {
    #[prost(int32, tag = "1")]
    pub state: i32,
    #[prost(int32, tag = "3")]
    pub scheduling_state: i32,
}

#[derive(Clone, Message)]
pub struct MaintenanceEvent {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(message, optional, tag = "3")]
    pub status: Option<MaintenanceEventStatus>,
}

#[derive(Clone, Message)]
pub struct MaintenanceEventStatus {
    #[prost(string, tag = "12")]
    pub maintenance_reason: String,
}

#[derive(Clone, Message)]
pub struct ResourceOperations {
    #[prost(string, tag = "1")]
    pub resource_id: String,
    #[prost(int64, tag = "2")]
    pub page_size: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
pub enum VmState {
    Unspecified = 0,
    Creating = 1,
    Updating = 2,
    Starting = 3,
    Running = 4,
    Stopping = 5,
    Stopped = 6,
    Deleting = 7,
    Error = 8,
}

#[derive(Clone, Message)]
pub struct VmSpec {
    #[prost(message, optional, tag = "2")]
    pub resources: Option<Resources>,
    #[prost(message, repeated, tag = "4")]
    pub network_interfaces: Vec<NetworkInterface>,
    #[prost(message, optional, tag = "5")]
    pub boot_disk: Option<AttachedDisk>,
    #[prost(string, tag = "8")]
    pub cloud_init_user_data: String,
    #[prost(int32, tag = "15")]
    pub recovery_policy: i32,
    #[prost(message, optional, tag = "19")]
    pub preemptible: Option<Preemptible>,
    #[prost(message, optional, tag = "27")]
    pub spot_pricing_policy: Option<Id>,
}

#[derive(Clone, Message)]
pub struct Resources {
    #[prost(string, tag = "1")]
    pub platform: String,
    #[prost(string, tag = "2")]
    pub preset: String,
}

#[derive(Clone, Message)]
pub struct Empty {}

#[derive(Clone, Message)]
pub struct NetworkInterface {
    #[prost(string, tag = "1")]
    pub subnet_id: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(message, optional, tag = "3")]
    pub ip_address: Option<Empty>,
}

#[derive(Clone, Message)]
pub struct AttachedDisk {
    #[prost(int32, tag = "1")]
    pub attach_mode: i32,
    #[prost(message, optional, tag = "4")]
    pub managed_disk: Option<ManagedDisk>,
}

#[derive(Clone, Message)]
pub struct ManagedDisk {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(map = "string, string", tag = "2")]
    pub labels: HashMap<String, String>,
    #[prost(message, optional, tag = "4")]
    pub spec: Option<DiskSpec>,
}

#[derive(Clone, Message)]
pub struct DiskSpec {
    #[prost(int64, tag = "4")]
    pub size_gibibytes: i64,
    #[prost(int32, tag = "6")]
    pub disk_type: i32,
    #[prost(string, tag = "8")]
    pub source_image_id: String,
}

#[derive(Clone, Message)]
pub struct Preemptible {
    #[prost(int32, tag = "1")]
    pub on_preemption: i32,
}

#[derive(Clone, Message)]
pub struct Profile {
    #[prost(message, optional, tag = "2")]
    pub service_account: Option<ServiceAccountProfile>,
}

#[derive(Clone, Message)]
pub struct ServiceAccountProfile {
    #[prost(message, optional, tag = "1")]
    pub info: Option<Resource<Empty>>,
}

#[derive(Clone, Message)]
pub struct PublicImagesRequest {
    #[prost(string, tag = "1")]
    pub region: String,
    #[prost(int64, tag = "2")]
    pub page_size: i64,
    #[prost(string, tag = "3")]
    pub page_token: String,
}

#[derive(Clone, Message)]
pub struct PublicImages {
    #[prost(message, repeated, tag = "1")]
    pub items: Vec<PublicImage>,
    #[prost(string, tag = "2")]
    pub next_page_token: String,
}

#[derive(Clone, Message)]
pub struct PublicImage {
    #[prost(message, optional, tag = "1")]
    pub metadata: Option<Metadata>,
    #[prost(message, optional, tag = "2")]
    pub spec: Option<PublicImageSpec>,
    #[prost(message, optional, tag = "3")]
    pub status: Option<PublicImageStatus>,
}

#[derive(Clone, Message)]
pub struct PublicImageSpec {
    #[prost(string, tag = "2")]
    pub image_family: String,
    #[prost(int32, tag = "6")]
    pub cpu_architecture: i32,
    #[prost(string, repeated, tag = "8")]
    pub recommended_platforms: Vec<String>,
}

#[derive(Clone, Message)]
pub struct PublicImageStatus {
    #[prost(int32, tag = "1")]
    pub state: i32,
}

#[derive(Clone, Message)]
pub struct BucketSpec {
    #[prost(int32, tag = "9")]
    pub default_storage_class: i32,
}
