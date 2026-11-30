use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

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
        manifest: Value,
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
        manifest: Value,
    },
}
