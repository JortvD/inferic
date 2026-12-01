use inferic_protocol::{
    Report,
    benchmark::{Event, Evidence},
};
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Semaphore, mpsc, watch},
    time::Instant,
};
use uuid::Uuid;

const WINDOW: usize = 128;
const SOFT_WINDOW: usize = 80;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Phase {
    pub candidate: Option<String>,
    pub name: String,
    pub generation: u64,
    pub concurrency: u32,
}

pub struct Journal {
    pub id: Uuid,
    pub started: Instant,
    utc_start: u64,
    reports: mpsc::Sender<Report>,
    state: Mutex<State>,
    space: Semaphore,
    dropped: AtomicU64,
    pub phase: watch::Sender<Phase>,
    pub in_flight: AtomicU32,
    graph: Mutex<(u64, GraphUsage)>,
}

#[derive(Default, Clone, Copy, serde::Serialize)]
pub struct GraphUsage {
    pub full: u64,
    pub piecewise: u64,
    pub eager: u64,
    pub padding_tokens: u64,
}

#[derive(Default)]
struct State {
    sent: u64,
    ack: u64,
    pending: VecDeque<Event>,
}

impl Journal {
    pub fn new(id: Uuid, reports: mpsc::Sender<Report>) -> Arc<Self> {
        Arc::new(Self {
            id,
            reports,
            started: Instant::now(),
            utc_start: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            state: Mutex::default(),
            space: Semaphore::new(WINDOW),
            dropped: AtomicU64::default(),
            in_flight: AtomicU32::default(),
            graph: Mutex::default(),
            phase: watch::channel(Phase {
                name: "prepare".into(),
                ..Phase::default()
            })
            .0,
        })
    }

    pub fn put_phase(&self, phase: &str, candidate: Option<&str>, restart: bool, concurrency: u32) {
        self.phase.send_modify(|state| {
            state.name = phase.to_owned();
            state.candidate = candidate.map(str::to_owned);
            state.generation += u64::from(restart);
            state.concurrency = concurrency;
        });
    }

    pub fn observe_graph(&self, generation: u64, graph: &serde_json::Value) {
        let count = graph["count"].as_u64().unwrap_or_default();
        let mut usage = self.graph.lock().unwrap();
        if generation != usage.0 {
            *usage = (generation, GraphUsage::default());
        }
        match graph["dispatch"].as_str() {
            Some("FULL") => usage.1.full += count,
            Some("PIECEWISE") => usage.1.piecewise += count,
            Some("NONE") => usage.1.eager += count,
            _ => {}
        }
        usage.1.padding_tokens += graph["padding_tokens"].as_u64().unwrap_or_default() * count;
    }

    pub fn graph(&self) -> GraphUsage {
        let (generation, usage) = *self.graph.lock().unwrap();
        if generation == self.phase.borrow().generation {
            usage
        } else {
            GraphUsage::default()
        }
    }

    fn record(&self, permit: mpsc::Permit<'_, Report>, evidence: Evidence) -> u64 {
        let mut state = self.state.lock().unwrap();
        let phase = self.phase.borrow();
        let offset_ms = self.started.elapsed().as_millis() as u64;
        state.sent += 1;
        let event = Event {
            sequence: state.sent,
            utc_ms: self.utc_start + offset_ms,
            offset_ms,
            phase: phase.name.clone(),
            candidate: phase.candidate.clone(),
            evidence,
        };
        state.pending.push_back(event.clone());
        permit.send(Report::Benchmark { id: self.id, event });
        state.sent
    }

    pub async fn emit(&self, evidence: Evidence) -> anyhow::Result<u64> {
        let space = self.space.acquire().await?;
        let permit = self.reports.reserve().await?;
        let sequence = self.record(permit, evidence);
        space.forget();
        Ok(sequence)
    }

    pub fn sample(&self, evidence: Evidence) {
        if self.space.available_permits() > WINDOW - SOFT_WINDOW
            && let Ok(space) = self.space.try_acquire()
            && let Ok(permit) = self.reports.try_reserve()
        {
            self.record(permit, evidence);
            space.forget();
        } else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub async fn flush_drop_count(&self) -> anyhow::Result<()> {
        let dropped = self.dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            self.emit(Evidence::Dropped(
                json!({"count":dropped,"reason":"diagnostic buffer full"}),
            ))
            .await?;
        }
        Ok(())
    }

    pub fn acknowledge(&self, sequence: u64) {
        let mut state = self.state.lock().unwrap();
        if sequence <= state.ack || sequence > state.sent {
            return;
        }
        let count = (sequence - state.ack) as usize;
        state.pending.drain(..count);
        state.ack = sequence;
        self.space.add_permits(count);
    }

    pub fn acknowledged(&self, sequence: u64) -> bool {
        self.state.lock().unwrap().ack >= sequence
    }

    pub fn resend(&self) {
        let event = self.state.lock().unwrap().pending.front().cloned();
        if let Some(event) = event {
            let _ = self
                .reports
                .try_send(Report::Benchmark { id: self.id, event });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_lost_ack_replays_without_allocating_another_sequence() {
        let (reports, mut incoming) = mpsc::channel(128);
        let journal = Journal::new(Uuid::new_v4(), reports);
        let sequence = journal
            .emit(Evidence::Log(json!({"source":"runner"})))
            .await
            .unwrap();
        let Some(Report::Benchmark { event: first, .. }) = incoming.recv().await else {
            panic!()
        };
        journal.resend();
        let Some(Report::Benchmark { event: second, .. }) = incoming.recv().await else {
            panic!()
        };
        assert_eq!(first.sequence, second.sequence);
        assert_eq!(first.utc_ms, second.utc_ms);
        assert_eq!(first.offset_ms, second.offset_ms);
        journal.acknowledge(sequence);
        journal.resend();
        assert!(incoming.try_recv().is_err());
    }
}
