use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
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

#[derive(Serialize)]
pub struct Journal {
    pub prefix: Vec<Chunk>,
    #[serde(skip)]
    id: Uuid,
    #[serde(skip)]
    sequence: u64,
    #[serde(skip)]
    created: Option<u64>,
    #[serde(skip)]
    items: HashMap<u64, String>,
    #[serde(skip)]
    calls: HashMap<u64, String>,
}

impl Journal {
    pub fn new(id: Uuid) -> Self {
        Self {
            id,
            sequence: 0,
            created: None,
            prefix: Vec::new(),
            items: HashMap::new(),
            calls: HashMap::new(),
        }
    }

    pub fn normalize(&mut self, frame: &mut Frame) {
        frame.events.retain_mut(|event| {
            let kind = event["type"].as_str().unwrap_or_default();
            if kind == "response.created" {
                if self.created.is_some() {
                    return false;
                }
                self.created = Some(
                    event["response"]["created_at"]
                        .as_u64()
                        .unwrap_or_else(crate::store::now),
                );
            }
            if kind == "response.in_progress" && self.sequence > 1 {
                return false;
            }
            if let Some(response) = event.get_mut("response").and_then(Value::as_object_mut) {
                response.insert("id".into(), json!(format!("resp_{}", self.id.simple())));
                response.insert(
                    "created_at".into(),
                    json!(self.created.unwrap_or_else(crate::store::now)),
                );
                if let Some(output) = response.get_mut("output").and_then(Value::as_array_mut) {
                    for (index, item) in output.iter_mut().enumerate() {
                        self.item(index as u64, item);
                    }
                }
            }
            if let Some(index) = event["output_index"].as_u64() {
                if let Some(item) = event.get_mut("item") {
                    self.item(index, item);
                }
                if event.get("item_id").is_some() {
                    event["item_id"] = json!(self.item_id(index));
                }
            }
            if let Some(event) = event.as_object_mut() {
                event.insert("sequence_number".into(), json!(self.sequence));
                self.sequence += 1;
            }
            true
        });
        if let Some(chunk) = &frame.chunk {
            self.prefix.push(chunk.clone());
        }
    }

    fn item_id(&mut self, index: u64) -> &str {
        self.items
            .entry(index)
            .or_insert_with(|| format!("item_{}_{index}", self.id.simple()))
    }

    fn item(&mut self, index: u64, item: &mut Value) {
        if item.get("id").is_some() {
            item["id"] = json!(self.item_id(index));
        }
        if item["call_id"].is_string() {
            item["call_id"] = json!(
                self.calls
                    .entry(index)
                    .or_insert_with(|| format!("call_{}_{index}", self.id.simple()))
            );
        }
    }
}
