//! Types shared by the gateway and the Linux worker.

pub mod benchmark;
pub mod checkpoints;
pub mod control;

use inferic_artifacts::Manifest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

pub const WORKER_CONFIG_PATH: &str = "/opt/inferic/config.json";

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkerMode {
    Infer,
    Stage,
}

#[derive(Serialize, Deserialize)]
pub struct BootstrapObject {
    pub url: String,
    pub sha256: String,
}

#[derive(Serialize, Deserialize)]
pub struct BootstrapArtifacts {
    pub worker: Uuid,
    pub owner: Uuid,
    pub manifest: Manifest,
    pub urls: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerCapacity {
    pub max_num_seqs: u32,
    pub max_num_batched_tokens: u32,
    pub kv_cache_gib: u32,
}

impl Default for WorkerCapacity {
    fn default() -> Self {
        Self {
            max_num_seqs: 16,
            max_num_batched_tokens: 4096,
            kv_cache_gib: 0,
        }
    }
}

impl WorkerCapacity {
    pub const MINIMUM_VRAM_GIB: u32 = 80;
    pub const BASE_KV_BYTES: u64 = 24 << 30;

    pub fn kv_cache_bytes(self, vram_bytes: Option<u64>) -> u64 {
        if self.kv_cache_gib == 0 {
            let extra = vram_bytes
                .unwrap_or_default()
                .saturating_sub(u64::from(Self::MINIMUM_VRAM_GIB) << 30);
            Self::BASE_KV_BYTES + extra / 4 * 3
        } else {
            u64::from(self.kv_cache_gib) << 30
        }
    }

    pub fn validate(self) -> Result<(), &'static str> {
        if !(1..=512).contains(&self.max_num_seqs) {
            return Err("Worker sequence slots must be between 1 and 512.");
        }
        // The default MTP profile can schedule two speculative tokens and one
        // new token per sequence. Leave room for that full decode batch.
        if !(1024.max(self.max_num_seqs * 3)..=65_536).contains(&self.max_num_batched_tokens) {
            return Err(
                "Use 1024–65536 batched tokens and budget at least three tokens per sequence slot.",
            );
        }
        if self.kv_cache_gib > 512 {
            return Err("KV cache size must be 0 (automatic) or up to 512 GiB.");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HandoffSettings {
    pub drain_seconds: u64,
    pub export_seconds: u64,
    pub upload_concurrency: usize,
    pub staging_cache_gib: u64,
}

impl Default for HandoffSettings {
    fn default() -> Self {
        Self {
            drain_seconds: 20,
            export_seconds: 30,
            upload_concurrency: 32,
            staging_cache_gib: 8,
        }
    }
}

impl HandoffSettings {
    pub const MAX_WORK_SECONDS: u64 = 55;
    pub const PUBLICATION_RESERVE_SECONDS: u64 = 8;
    pub const EXPORT_CUTOFF_SECONDS: u64 =
        Self::GATEWAY_TIMEOUT_SECONDS - Self::PUBLICATION_RESERVE_SECONDS;
    // Leave one second after the gateway deadline before systemd kills the worker.
    pub const GATEWAY_TIMEOUT_SECONDS: u64 = Self::MAX_WORK_SECONDS + 3;
    pub const SERVICE_TIMEOUT_SECONDS: u64 = Self::GATEWAY_TIMEOUT_SECONDS + 1;

    pub fn export_window(self) -> (std::time::Duration, std::time::Duration) {
        let export = self.export_seconds.min(Self::EXPORT_CUTOFF_SECONDS);
        let drain = self.drain_seconds.min(Self::EXPORT_CUTOFF_SECONDS - export);
        (
            std::time::Duration::from_secs(drain),
            std::time::Duration::from_secs(export),
        )
    }

    pub fn validate(self) -> Result<(), &'static str> {
        if self.export_seconds == 0
            || self.drain_seconds.saturating_add(self.export_seconds) > Self::MAX_WORK_SECONDS
        {
            return Err("Use at least one second for GPU export and at most 55 seconds total.");
        }
        if !(1..=64).contains(&self.upload_concurrency) {
            return Err("Use between 1 and 64 concurrent GPU checkpoint uploads.");
        }
        if !(2..=16).contains(&self.staging_cache_gib) {
            return Err("Use between 2 and 16 GiB for the GPU checkpoint staging cache.");
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub struct WorkerConfig {
    pub origin: String,
    pub id: Uuid,
    pub token: String,
    pub mode: WorkerMode,
    pub release: String,
    pub image: String,
    pub model: String,
    pub revision: String,
    pub context: u32,
    #[serde(default)]
    pub capacity: WorkerCapacity,
    #[serde(default)]
    pub automatic_capacity: bool,
    #[serde(default)]
    pub handoff: HandoffSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootstrap: Option<BootstrapObject>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct EngineCapacity {
    pub kv_capacity_tokens: Option<u64>,
    pub max_num_seqs: u32,
}

impl EngineCapacity {
    pub fn coding_slots(kv_capacity_tokens: u64) -> u64 {
        // Use 80% of group-aware capacity and plan for 200 Ki tokens per agent.
        (kv_capacity_tokens / 256_000).max(1)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Chunk {
    pub tokens: Vec<u32>,
    pub text: String,
    pub finish_reason: Option<String>,
    pub stop_reason: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Frame {
    pub chunk: Option<Chunk>,
    pub events: Vec<Value>,
}

pub const CHECKPOINT_WINDOW: usize = 4 * 1024 * 1024;
pub const WORKER_MESSAGE_LIMIT: usize = 48 * 1024 * 1024;
// A resume command can carry one large frame plus an unacknowledged prompt.
pub const WORKER_COMMAND_LIMIT: usize = 80 * 1024 * 1024;
// GPU blocks are uploaded directly to Object Storage. Qwen's 1,600-token
// hybrid cache layout produces block files larger than the WebSocket limit.
pub const GPU_CACHE_BLOCK_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CheckpointObject {
    pub key: String,
    pub bytes: usize,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CheckpointBatch {
    pub first: u64,
    pub end: u64,
    pub object: CheckpointObject,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PendingFrame {
    pub frame: Frame,
    pub bytes: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GpuFile {
    pub path: String,
    pub object: CheckpointObject,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GpuCheckpoint {
    pub worker: Uuid,
    pub files: Vec<GpuFile>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum Handoff {
    Checkpoint { gpu: GpuCheckpoint },
    NoActiveRequests,
    NoUsableCheckpoint,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffRegistration {
    pub handoff: Handoff,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<SessionSnapshot>,
}

pub const HANDOFF_SESSION_ERROR_HEADER: &str = "x-inferic-handoff-session-error";

pub const SESSION_CACHE_PREFIX: &str = "inferic-session-";
pub const SESSION_CACHE_SLOTS: usize = 2;
pub const SESSION_CACHE_BYTES: u64 = 16 << 30;
pub const SESSION_CACHE_SECONDS: u64 = 24 * 60 * 60;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionSnapshot {
    pub id: Uuid,
    pub session: String,
    pub compatibility: String,
    pub expires: u64,
    pub gpu: GpuCheckpoint,
}

pub fn session_cache_salt(salt: &str) -> Option<&str> {
    salt.strip_prefix(SESSION_CACHE_PREFIX)
        .filter(|value| inferic_artifacts::valid_digest(value))
}

#[derive(Debug, Deserialize, Serialize)]
pub struct CheckpointAccess {
    pub request: Uuid,
    pub object: CheckpointObject,
    pub write: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceApi {
    #[default]
    Responses,
    ChatCompletions,
    Messages,
    CountTokens,
}

impl InferenceApi {
    fn is_responses(&self) -> bool {
        *self == Self::Responses
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    ControlAck {
        sequence: u64,
    },
    Reliable {
        sequence: u64,
        message: Box<Command>,
    },
    PlannedDrain,
    IdleDrain,
    BenchmarkStart {
        id: Uuid,
        mode: benchmark::Mode,
    },
    BenchmarkCancel {
        id: Uuid,
    },
    BenchmarkAck {
        id: Uuid,
        sequence: u64,
    },
    Infer {
        id: Uuid,
        #[serde(default, skip_serializing_if = "InferenceApi::is_responses")]
        api: InferenceApi,
        #[serde(default)]
        attempt: u32,
        request: Option<Arc<Value>>,
        input: Option<CheckpointObject>,
        batches: Vec<CheckpointBatch>,
        tail: Vec<PendingFrame>,
        gpu: Option<GpuCheckpoint>,
        #[serde(default)]
        checkpoint_policy: checkpoints::Policy,
        #[serde(default)]
        estimates: Option<checkpoints::Estimates>,
        #[serde(default)]
        resume_output_tokens: u64,
    },
    Cancel {
        id: Uuid,
    },
    Completed {
        id: Uuid,
    },
    Consumed {
        id: Uuid,
        end: u64,
    },
    Artifacts {
        manifest: Manifest,
        owner: Uuid,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        urls: BTreeMap<String, String>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStep {
    PrepareBucket,
    CheckRelease,
    PlanVm,
    StartVm,
    BootVm,
    ConnectWorker,
    PrepareWorkspace,
    PrepareRuntime,
    InspectModel,
    DownloadModel,
    UploadArtifacts,
    PublishManifest,
    VerifyRelease,
    ReleaseVm,
    Ready,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Transfer {
    pub bytes: u64,
    pub total_bytes: u64,
    pub files: usize,
    pub total_files: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct StageTransfer {
    pub bytes: u64,
    pub total_bytes: u64,
    pub files: usize,
    pub total_files: usize,
    #[serde(default)]
    pub verified_bytes: u64,
    #[serde(default)]
    pub reused_bytes: u64,
    #[serde(default)]
    pub reused_files: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseStatus {
    Running,
    Done,
    Failed,
    Interrupted,
    Skipped,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WorkerPhase {
    pub key: String,
    pub title: String,
    pub status: PhaseStatus,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_start_ms: Option<u64>,
    pub detail: Option<String>,
    pub transfer: Option<Transfer>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct WorkerResources {
    pub cpu_percent: Option<f64>,
    pub gpu_percent: Option<f64>,
    pub ram_used_bytes: Option<u64>,
    pub ram_total_bytes: Option<u64>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub output_tokens_per_second: Option<f64>,
    /// Locally computed prompt tokens. Keep this field for compatibility with older workers.
    pub prefill_tokens_per_second: Option<f64>,
    pub prompt_tokens_per_second: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_cache_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<EngineResources>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct EngineResources {
    pub prefix_cache_hit_percent: Option<f64>,
    pub running: Option<u64>,
    pub waiting: Option<u64>,
    pub max_num_seqs: Option<u32>,
    pub kv_capacity_tokens: Option<u64>,
    pub preemptions: Option<u64>,
    pub drafts: Option<u64>,
    pub draft_tokens: Option<u64>,
    pub accepted_tokens: Option<u64>,
    pub finish_stop: Option<u64>,
    pub finish_length: Option<u64>,
    pub finish_abort: Option<u64>,
}

#[derive(Deserialize, Serialize)]
pub struct GuestExit {
    pub result: String,
    pub code: String,
    pub status: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
    WorkerReconnect,
    EngineRecovery,
    CheckpointCredits,
    CheckpointUpload,
    CheckpointAcknowledgement,
}

impl WaitKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::WorkerReconnect => "worker_reconnect",
            Self::EngineRecovery => "engine_recovery",
            Self::CheckpointCredits => "checkpoint_credits",
            Self::CheckpointUpload => "checkpoint_upload",
            Self::CheckpointAcknowledgement => "checkpoint_acknowledgement",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct EngineError {
    pub status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param: Option<String>,
}

pub const CONTEXT_LENGTH_EXCEEDED: &str = "context_length_exceeded";

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Report {
    SessionSnapshots {
        snapshots: Vec<SessionSnapshot>,
    },
    Attempt {
        id: Uuid,
        attempt: u32,
        message: Box<Report>,
    },
    EngineRecovering,
    CheckpointMeasurement {
        id: Uuid,
        pressure: checkpoints::Pressure,
        recovery: Option<checkpoints::Recovery>,
    },
    RequestWait {
        id: Uuid,
        kind: WaitKind,
        active: bool,
    },
    ControlAck {
        sequence: u64,
    },
    Reliable {
        sequence: u64,
        message: Box<Report>,
    },
    BenchmarkAvailable,
    Benchmark {
        id: Uuid,
        event: benchmark::Event,
    },
    Resources {
        sample: WorkerResources,
    },
    Ready {
        context: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        engine_capacity: Option<EngineCapacity>,
    },
    WorkerPhase {
        update: WorkerPhase,
    },
    Phase {
        phase: String,
        elapsed_ms: u64,
        bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Frame {
        id: Uuid,
        ordinal: u64,
        pending: PendingFrame,
    },
    InputSaved {
        id: Uuid,
        object: CheckpointObject,
    },
    CheckpointUsage {
        event: Uuid,
        id: Uuid,
        key: String,
        write: bool,
        bytes: usize,
        stored: bool,
    },
    BatchSaved {
        id: Uuid,
        batch: CheckpointBatch,
    },
    Draining {
        id: Uuid,
    },
    /// The worker received a shutdown signal. The wire name predates provider attribution.
    Preempting,
    Handoff {
        gpu: Option<GpuCheckpoint>,
    },
    Failed {
        id: Option<Uuid>,
        message: String,
        retryable: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        checkpoint: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        engine_error: Option<EngineError>,
    },
    StageProgress {
        step: StageStep,
        transfer: Option<StageTransfer>,
    },
    Staged {
        manifest: Manifest,
    },
}

impl Report {
    pub fn inference_request(&self) -> Option<Uuid> {
        match self {
            Self::Attempt { id, .. }
            | Self::Frame { id, .. }
            | Self::InputSaved { id, .. }
            | Self::BatchSaved { id, .. }
            | Self::CheckpointUsage { id, .. }
            | Self::CheckpointMeasurement { id, .. }
            | Self::Draining { id }
            | Self::RequestWait { id, .. }
            | Self::Failed { id: Some(id), .. } => Some(*id),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn engine_error_is_additive_on_the_failure_report() {
        let legacy = json!({
            "type": "failed", "id": null, "message": "fixture", "retryable": false
        });
        let report: Report = serde_json::from_value(legacy.clone()).unwrap();
        assert!(matches!(
            report,
            Report::Failed {
                engine_error: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_value(report).unwrap(), legacy);

        let mut current = legacy;
        current["engine_error"] = json!({
            "status": 400, "category": CONTEXT_LENGTH_EXCEEDED, "param": "input_tokens"
        });
        let report: Report = serde_json::from_value(current.clone()).unwrap();
        assert!(matches!(
            &report,
            Report::Failed { engine_error: Some(EngineError {status: 400, category: Some(category), param: Some(param)}), .. }
                if category == CONTEXT_LENGTH_EXCEEDED && param == "input_tokens"
        ));
        assert_eq!(serde_json::to_value(report).unwrap(), current);

        // The original tagged variant accepts unknown fields, so a newer
        // worker can include metadata when attached to an older gateway.
        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum LegacyReport {
            Failed { message: String, retryable: bool },
        }
        let LegacyReport::Failed { message, retryable } = serde_json::from_value(current).unwrap();
        assert_eq!(message, "fixture");
        assert!(!retryable);
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::HandoffSettings;
    use std::time::Duration;

    #[test]
    fn legacy_settings_keep_their_export_budget_within_the_acknowledgment_window() {
        for (requested_drain, requested_export, drain, export) in [
            (20, 30, 20, 30),
            (25, 30, 20, 30),
            (54, 1, 49, 1),
            (0, 55, 0, 50),
        ] {
            let handoff = HandoffSettings {
                drain_seconds: requested_drain,
                export_seconds: requested_export,
                ..HandoffSettings::default()
            };
            assert!(handoff.validate().is_ok());
            assert_eq!(
                handoff.export_window(),
                (Duration::from_secs(drain), Duration::from_secs(export))
            );
        }
    }
}
