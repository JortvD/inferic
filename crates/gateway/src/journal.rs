use crate::metrics::LiveMetrics;
use inferic_protocol::{CheckpointBatch, CheckpointObject, GpuCheckpoint, PendingFrame};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use uuid::Uuid;

pub struct Journal<'a> {
    pub gpu: Option<Arc<GpuCheckpoint>>,
    pub input: Option<CheckpointObject>,
    pub batches: Vec<CheckpointBatch>,
    pub tail: VecDeque<PendingFrame>,
    pub next: u64,
    metrics: &'a LiveMetrics,
    id: Uuid,
    response_id: String,
    sequence: u64,
    created: Option<u64>,
    items: HashMap<u64, String>,
    calls: HashMap<u64, String>,
}

impl<'a> Journal<'a> {
    pub fn new(id: Uuid, metrics: &'a LiveMetrics) -> Self {
        Self {
            gpu: None,
            input: None,
            batches: Vec::new(),
            tail: VecDeque::new(),
            next: 0,
            metrics,
            id,
            response_id: crate::store::timelines::response_id(id),
            sequence: 0,
            created: None,
            items: HashMap::new(),
            calls: HashMap::new(),
        }
    }

    pub fn received(&mut self, ordinal: u64, pending: PendingFrame) -> bool {
        if ordinal != self.next {
            return false;
        }
        self.next += 1;
        self.metrics.add_pending(pending.bytes);
        self.tail.push_back(pending);
        true
    }

    pub fn saved(&mut self, batch: CheckpointBatch) -> bool {
        let committed = self.batches.last().map_or(0, |batch| batch.end);
        if batch.first != committed || batch.end <= committed || batch.end > self.next {
            return false;
        }
        let mut bytes = 0;
        for _ in committed..batch.end {
            if let Some(pending) = self.tail.pop_front() {
                bytes += pending.bytes;
            }
        }
        self.metrics.remove_pending(bytes);
        self.metrics.checkpoint_confirmed(batch.object.bytes);
        self.batches.push(batch);
        true
    }

    pub fn normalize(&mut self, events: &mut Vec<Value>) {
        events.retain_mut(|event| {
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
                response.insert("id".into(), json!(self.response_id));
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

impl Drop for Journal<'_> {
    fn drop(&mut self) {
        self.metrics
            .remove_pending(self.tail.iter().map(|frame| frame.bytes).sum());
    }
}
