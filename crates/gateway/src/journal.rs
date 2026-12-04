use inferic_protocol::{Chunk, Frame, GpuCheckpoint, PendingFrame};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub(crate) struct ReplayBudget(Mutex<ReplayMemory>);

struct ReplayMemory {
    limit: usize,
    used: usize,
    exhausted_streams: u64,
}

impl ReplayBudget {
    pub fn new(limit: usize) -> Self {
        Self(Mutex::new(ReplayMemory {
            limit,
            used: 0,
            exhausted_streams: 0,
        }))
    }

    pub fn resize(&self, limit: usize) {
        self.0.lock().unwrap().limit = limit;
    }

    pub fn sample(&self) -> (usize, usize, u64) {
        let memory = self.0.lock().unwrap();
        (memory.used, memory.limit, memory.exhausted_streams)
    }

    fn reserve(&self, bytes: usize) -> bool {
        let mut memory = self.0.lock().unwrap();
        if bytes > memory.limit.saturating_sub(memory.used) {
            return false;
        }
        memory.used += bytes;
        true
    }

    fn release(&self, bytes: usize) {
        self.0.lock().unwrap().used -= bytes;
    }
}

pub(crate) struct ReplayState {
    budget: Arc<ReplayBudget>,
    request: Arc<str>,
    // Each frame stores four little-endian lengths, followed by its token IDs,
    // UTF-8 text and optional finish metadata. This avoids per-token allocations.
    packed: Vec<u8>,
}

impl ReplayState {
    pub fn new(budget: Arc<ReplayBudget>, request: Arc<str>) -> Option<Self> {
        budget.reserve(request.len()).then(|| Self {
            budget,
            request,
            packed: Vec::new(),
        })
    }

    pub fn request(&self) -> Arc<str> {
        self.request.clone()
    }

    fn append(&mut self, pending: &PendingFrame) -> bool {
        let chunk = pending.frame.chunk.as_ref();
        let tokens = chunk.map_or(&[][..], |chunk| chunk.tokens.as_slice());
        let text = chunk.map_or("", |chunk| chunk.text.as_str());
        let finish = chunk
            .filter(|chunk| chunk.finish_reason.is_some() || chunk.stop_reason.is_some())
            .map(|chunk| serde_json::to_vec(&(&chunk.finish_reason, &chunk.stop_reason)).unwrap());
        let finish = finish.as_deref().unwrap_or_default();
        let needed = self.packed.len() + 16 + tokens.len() * 4 + text.len() + finish.len();
        let capacity = self.packed.capacity();
        if needed > capacity {
            let preferred = needed.max(capacity.saturating_mul(2)).max(4096);
            let growth = if self.budget.reserve(preferred - capacity) {
                preferred - capacity
            } else if self.budget.reserve(needed - capacity) {
                needed - capacity
            } else {
                return false;
            };
            if self
                .packed
                .try_reserve_exact(capacity + growth - self.packed.len())
                .is_err()
            {
                self.budget.release(growth);
                return false;
            }
        }
        for length in [
            chunk.map_or(u32::MAX, |_| tokens.len() as u32),
            text.len() as u32,
            finish.len() as u32,
            pending.bytes as u32,
        ] {
            self.packed.extend_from_slice(&length.to_le_bytes());
        }
        for token in tokens {
            self.packed.extend_from_slice(&token.to_le_bytes());
        }
        self.packed.extend_from_slice(text.as_bytes());
        self.packed.extend_from_slice(finish);
        true
    }

    pub fn frames(&self) -> impl Iterator<Item = PendingFrame> + '_ {
        let mut packed = self.packed.as_slice();
        std::iter::from_fn(move || {
            if packed.is_empty() {
                return None;
            }
            let mut length = || {
                let (value, rest) = packed.split_at(4);
                packed = rest;
                u32::from_le_bytes(value.try_into().unwrap())
            };
            let tokens = length();
            let text_len = length() as usize;
            let finish_len = length() as usize;
            let bytes = length() as usize;
            let chunk = (tokens != u32::MAX).then(|| {
                let (ids, rest) = packed.split_at(tokens as usize * 4);
                let (text, rest) = rest.split_at(text_len);
                let (finish, rest) = rest.split_at(finish_len);
                packed = rest;
                let (finish_reason, stop_reason) = if finish.is_empty() {
                    (None, None)
                } else {
                    serde_json::from_slice(finish).unwrap()
                };
                Chunk {
                    tokens: ids
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .copied()
                        .map(u32::from_le_bytes)
                        .collect(),
                    text: String::from_utf8(text.to_vec()).unwrap(),
                    finish_reason,
                    stop_reason,
                }
            });
            Some(PendingFrame {
                frame: Frame {
                    chunk,
                    events: Vec::new(),
                },
                bytes,
            })
        })
    }
}

impl Drop for ReplayState {
    fn drop(&mut self) {
        self.budget
            .release(self.request.len() + self.packed.capacity());
    }
}

pub struct Journal {
    pub gpu: Option<Arc<GpuCheckpoint>>,
    pub replay: Option<ReplayState>,
    pub next: u64,
    id: Uuid,
    response_id: String,
    sequence: u64,
    created: Option<u64>,
    items: HashMap<u64, String>,
    calls: HashMap<u64, String>,
}

impl Journal {
    pub fn new(id: Uuid, replay: ReplayState) -> Self {
        Self {
            gpu: None,
            replay: Some(replay),
            next: 0,
            id,
            response_id: crate::store::timelines::response_id(id),
            sequence: 0,
            created: None,
            items: HashMap::new(),
            calls: HashMap::new(),
        }
    }

    pub fn received(&mut self, ordinal: u64, pending: &PendingFrame, terminal: bool) -> bool {
        if ordinal != self.next {
            return false;
        }
        self.next += 1;
        if !terminal
            && let Some(replay) = &mut self.replay
            && !replay.append(pending)
        {
            replay.budget.0.lock().unwrap().exhausted_streams += 1;
            self.replay = None;
        }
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
