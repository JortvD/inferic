use axum::response::sse::Event;
use futures::Stream;
use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, time::Instant};
use uuid::Uuid;

const DETACHED: Duration = Duration::from_secs(120);
const TERMINAL: Duration = Duration::from_secs(600);
const ENTRY_LIMIT: usize = 1024;
const EVENT_LIMIT: usize = 8_192;
const PER_RESPONSE_BYTES: usize = 48 * 1024 * 1024;
const TOTAL_BYTES: usize = 128 * 1024 * 1024;

pub(crate) type EventStream = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

#[derive(Clone, Default)]
pub(crate) struct ReplayHub(Arc<Mutex<Registry>>);

#[derive(Default)]
struct Registry {
    entries: HashMap<Uuid, Response>,
    bytes: usize,
}

struct Response {
    key: String,
    next: u64,
    after_detach: Option<Instant>,
    after_completion: Option<Instant>,
    attached: bool,
    queue: VecDeque<Recorded>,
    bytes: usize,
    changed: watch::Sender<u64>,
}

#[derive(Clone)]
struct Recorded {
    sequence: u64,
    kind: Arc<str>,
    data: Arc<str>,
    bytes: usize,
    added: Instant,
}

impl Response {
    fn expires_at(&self) -> Option<Instant> {
        self.after_completion.or(self.after_detach)
    }

    fn live(&self, now: Instant) -> bool {
        self.expires_at().is_none_or(|expires| now < expires)
    }

    fn floor(&self) -> u64 {
        self.queue.front().map_or(self.next, |event| event.sequence)
    }

    fn wake(&self) {
        self.changed
            .send_modify(|turn| *turn = turn.wrapping_add(1));
    }

    fn pop(&mut self) -> usize {
        let bytes = self.queue.pop_front().map_or(0, |event| event.bytes);
        self.bytes -= bytes;
        bytes
    }
}

impl Registry {
    fn evict(&mut self, id: Uuid) {
        if let Some(response) = self.entries.remove(&id) {
            self.bytes -= response.bytes;
        }
    }

    fn expire(&mut self, now: Instant) {
        let mut reclaimed = 0;
        self.entries.retain(|_, response| {
            let keep = response.live(now);
            if !keep {
                reclaimed += response.bytes;
            }
            keep
        });
        self.bytes -= reclaimed;
    }

    fn expire_one(&mut self, id: Uuid, now: Instant) {
        if self.entries.get(&id).is_some_and(|entry| !entry.live(now)) {
            self.evict(id);
        }
    }

    fn make_room(&mut self, bytes: usize) {
        while self.bytes.saturating_add(bytes) > TOTAL_BYTES {
            let candidate = self
                .entries
                .iter()
                .filter_map(|(id, response)| {
                    let first = response.queue.front()?;
                    let priority = if response.after_completion.is_some() {
                        0
                    } else if response.attached {
                        2
                    } else {
                        1
                    };
                    Some(((priority, first.added, *id), *id))
                })
                .min_by_key(|(priority, _)| *priority)
                .map(|(_, id)| id);
            let Some(id) = candidate else { break };
            let response = self.entries.get_mut(&id).unwrap();
            self.bytes -= response.pop();
            response.wake();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AttachError {
    Missing,
    Active,
    Gone,
    Cursor,
}

#[derive(Clone)]
pub(crate) struct Replay {
    hub: ReplayHub,
    id: Uuid,
}

impl ReplayHub {
    pub(crate) fn create(&self, id: Uuid, key: String) -> Option<(Replay, EventStream)> {
        let mut state = self.0.lock().unwrap();
        state.expire(Instant::now());
        if state.entries.len() >= ENTRY_LIMIT {
            let earliest = state
                .entries
                .iter()
                .filter_map(|(id, response)| response.after_completion.map(|expiry| (expiry, *id)))
                .min();
            state.evict(earliest?.1);
        }
        let (changed, updates) = watch::channel(0);
        state.entries.insert(
            id,
            Response {
                key,
                next: 1,
                attached: true,
                queue: VecDeque::new(),
                bytes: 0,
                after_detach: None,
                after_completion: None,
                changed,
            },
        );
        let replay = Replay {
            hub: self.clone(),
            id,
        };
        let stream = Reader {
            replay: replay.clone(),
            updates,
            next: 1,
            done: false,
        }
        .stream();
        Some((replay, stream))
    }

    pub(crate) fn attach(
        &self,
        id: Uuid,
        key: &str,
        last: u64,
    ) -> Result<EventStream, AttachError> {
        let mut state = self.0.lock().unwrap();
        state.expire(Instant::now());
        let response = state
            .entries
            .get_mut(&id)
            .filter(|response| response.key == key)
            .ok_or(AttachError::Missing)?;
        let next = last.checked_add(1).ok_or(AttachError::Cursor)?;
        if response.attached {
            return Err(AttachError::Active);
        }
        if next < response.floor() {
            return Err(AttachError::Gone);
        }
        if next > response.next {
            return Err(AttachError::Cursor);
        }
        response.attached = true;
        response.after_detach = None;
        response.wake();
        Ok(Reader {
            replay: Replay {
                hub: self.clone(),
                id,
            },
            updates: response.changed.subscribe(),
            next,
            done: false,
        }
        .stream())
    }

    pub(crate) fn expire(&self) {
        self.0.lock().unwrap().expire(Instant::now());
    }
}

impl Replay {
    pub(crate) fn publish(&self, kind: &str, data: String) -> Option<Instant> {
        let bytes = kind.len().saturating_add(data.len()).saturating_add(64);
        let mut state = self.hub.0.lock().unwrap();
        let now = Instant::now();
        state.expire_one(self.id, now);
        let response = state.entries.get_mut(&self.id)?;
        if response.after_completion.is_some() {
            return None;
        }
        let mut reclaimed = 0;
        while !response.queue.is_empty()
            && (bytes > PER_RESPONSE_BYTES
                || response.bytes.saturating_add(bytes) > PER_RESPONSE_BYTES
                || response.queue.len() >= EVENT_LIMIT)
        {
            reclaimed += response.pop();
        }
        state.bytes -= reclaimed;
        if bytes <= PER_RESPONSE_BYTES {
            state.make_room(bytes);
        }
        let response = state.entries.get_mut(&self.id)?;
        let sequence = response.next;
        response.next += 1;
        if bytes <= PER_RESPONSE_BYTES {
            response.queue.push_back(Recorded {
                sequence,
                kind: kind.into(),
                data: data.into(),
                bytes,
                added: now,
            });
            response.bytes += bytes;
        }
        response.wake();
        if bytes <= PER_RESPONSE_BYTES {
            state.bytes += bytes;
        }
        Some(now)
    }

    pub(crate) fn discard(&self) {
        self.hub.0.lock().unwrap().evict(self.id);
    }

    pub(crate) fn finish(&self) {
        let mut state = self.hub.0.lock().unwrap();
        let now = Instant::now();
        state.expire_one(self.id, now);
        if let Some(response) = state.entries.get_mut(&self.id) {
            response.after_completion.get_or_insert(now + TERMINAL);
            response.wake();
        }
    }

    pub(crate) async fn closed(&self) {
        let mut updates = {
            let state = self.hub.0.lock().unwrap();
            let Some(response) = state.entries.get(&self.id) else {
                return;
            };
            response.changed.subscribe()
        };
        loop {
            let deadline = {
                let mut state = self.hub.0.lock().unwrap();
                state.expire_one(self.id, Instant::now());
                let Some(response) = state.entries.get(&self.id) else {
                    return;
                };
                response.after_detach
            };
            if let Some(deadline) = deadline {
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => {}
                    result = updates.changed() => if result.is_err() { return; }
                }
            } else if updates.changed().await.is_err() {
                return;
            }
        }
    }
}

struct Reader {
    replay: Replay,
    updates: watch::Receiver<u64>,
    next: u64,
    done: bool,
}

impl Reader {
    fn stream(self) -> EventStream {
        Box::pin(futures::stream::unfold(self, |mut reader| async move {
            let event = reader.next_event().await?;
            Some((Ok(event), reader))
        }))
    }

    async fn next_event(&mut self) -> Option<Event> {
        if self.done {
            return None;
        }
        loop {
            {
                let mut state = self.replay.hub.0.lock().unwrap();
                state.expire_one(self.replay.id, Instant::now());
                let response = state.entries.get(&self.replay.id)?;
                let floor = response.floor();
                if self.next < floor {
                    self.done = true;
                    return Some(Event::default().event("error")
                        .data("{\"type\":\"error\",\"code\":\"inferic_replay_window_lost\",\"message\":\"Requested events are no longer buffered\"}"));
                }
                if let Some(record) = response.queue.get((self.next - floor) as usize) {
                    self.next += 1;
                    return Some(
                        Event::default()
                            .id(record.sequence.to_string())
                            .event(record.kind.as_ref())
                            .data(record.data.as_ref()),
                    );
                }
                if response.after_completion.is_some() {
                    return None;
                }
            }
            if self.updates.changed().await.is_err() {
                return None;
            }
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let mut state = self.replay.hub.0.lock().unwrap();
        if let Some(response) = state.entries.get_mut(&self.replay.id) {
            response.attached = false;
            if response.after_completion.is_none() {
                response.after_detach = Some(Instant::now() + DETACHED);
            }
            response.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[tokio::test(start_paused = true)]
    async fn evicted_ranges_are_gone_and_terminal_responses_expire() {
        let hub = ReplayHub::default();
        let id = Uuid::new_v4();
        let (replay, original) = hub.create(id, "key".into()).unwrap();
        drop(original);
        for sequence in 0..=EVENT_LIMIT {
            assert!(replay.publish("test", sequence.to_string()).is_some());
        }
        assert!(matches!(hub.attach(id, "key", 0), Err(AttachError::Gone)));
        assert!(matches!(
            hub.attach(id, "key", u64::MAX),
            Err(AttachError::Cursor)
        ));
        let mut reader = hub.attach(id, "key", EVENT_LIMIT as u64).unwrap();
        replay.finish();
        assert!(reader.next().await.is_some());
        assert!(reader.next().await.is_none());
        tokio::time::advance(TERMINAL).await;
        assert!(matches!(
            hub.attach(id, "key", EVENT_LIMIT as u64),
            Err(AttachError::Missing)
        ));
    }
}
