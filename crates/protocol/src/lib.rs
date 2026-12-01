//! Types shared by the gateway and the Linux worker.

pub mod benchmark;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootstrap: Option<BootstrapObject>,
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
pub struct CheckpointAccess {
    pub request: Uuid,
    pub object: CheckpointObject,
    pub write: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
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
        request: Option<Arc<Value>>,
        input: Option<CheckpointObject>,
        batches: Vec<CheckpointBatch>,
        tail: Vec<PendingFrame>,
        gpu: Option<GpuCheckpoint>,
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
    pub prefill_tokens_per_second: Option<f64>,
}

#[derive(Deserialize, Serialize)]
pub struct GuestExit {
    pub result: String,
    pub code: String,
    pub status: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Report {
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
    BatchSaved {
        id: Uuid,
        batch: CheckpointBatch,
    },
    Draining {
        id: Uuid,
    },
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
    },
    StageProgress {
        step: StageStep,
        transfer: Option<StageTransfer>,
    },
    Staged {
        manifest: Manifest,
    },
}
