//! Types shared by the gateway and the Linux worker.

use inferic_artifacts::Manifest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

pub const WORKER_CONFIG_PATH: &str = "/opt/inferic/config.json";

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkerMode {
    Infer,
    Stage,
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

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Infer {
        id: Uuid,
        request: Value,
        prefix: Vec<Chunk>,
    },
    Cancel {
        id: Uuid,
    },
    Artifacts {
        manifest: Manifest,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        urls: BTreeMap<String, String>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStep {
    PrepareBucket,
    StartVm,
    PrepareRuntime,
    DownloadModel,
    UploadArtifacts,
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

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Report {
    Ready {
        context: u32,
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
        frame: Frame,
    },
    Failed {
        id: Option<Uuid>,
        message: String,
        retryable: bool,
    },
    StageProgress {
        step: StageStep,
        transfer: Option<Transfer>,
    },
    Staged {
        manifest: Manifest,
    },
}
