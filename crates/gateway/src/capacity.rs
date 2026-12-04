use inferic_protocol::{EngineCapacity, WorkerCapacity};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore, TryAcquireError};

pub(crate) const SETTING: &str = "request_capacity";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Sizing {
    #[default]
    Manual,
    Automatic,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CapacitySettings {
    #[serde(default)]
    pub sizing: Sizing,
    pub active_requests: usize,
    pub total_requests: usize,
    #[serde(default = "default_replay_memory_mib")]
    pub replay_memory_mib: u32,
    pub worker: WorkerCapacity,
}

const fn default_replay_memory_mib() -> u32 {
    512
}

impl Default for CapacitySettings {
    fn default() -> Self {
        Self {
            sizing: Sizing::Automatic,
            active_requests: 16,
            total_requests: 32,
            replay_memory_mib: default_replay_memory_mib(),
            worker: WorkerCapacity::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct EffectiveCapacity {
    pub active_requests: usize,
    pub total_requests: usize,
    pub kv_capacity_tokens: Option<u64>,
    pub worker_sequence_slots: Option<u32>,
    pub using_fallback: bool,
}

impl CapacitySettings {
    pub fn replay_bytes(self) -> usize {
        self.replay_memory_mib as usize * 1024 * 1024
    }

    pub fn effective(self, engine: Option<EngineCapacity>) -> EffectiveCapacity {
        let kv_capacity_tokens = engine.and_then(|capacity| capacity.kv_capacity_tokens);
        let worker_sequence_slots = engine.map(|capacity| capacity.max_num_seqs.max(1));
        let automatic = self.sizing == Sizing::Automatic;
        let (active_requests, total_requests) = if automatic {
            let active = kv_capacity_tokens.map_or(4, EngineCapacity::coding_slots);
            let active = active.min(u64::from(worker_sequence_slots.unwrap_or(4))) as usize;
            (active, (active * 5).div_ceil(3))
        } else {
            (self.active_requests, self.total_requests)
        };
        EffectiveCapacity {
            active_requests,
            total_requests,
            kv_capacity_tokens,
            worker_sequence_slots,
            using_fallback: automatic && kv_capacity_tokens.is_none(),
        }
    }

    pub fn launch_worker(self) -> WorkerCapacity {
        if self.sizing == Sizing::Automatic {
            WorkerCapacity {
                max_num_seqs: WorkerCapacity::default().max_num_seqs,
                ..self.worker
            }
        } else {
            self.worker
        }
    }

    pub fn validate(self) -> Result<(), &'static str> {
        if self.replay_memory_mib == 0
            || u64::from(self.replay_memory_mib) * (1 << 20) > usize::MAX as u64
        {
            return Err("Gateway replay memory must be positive and fit on this platform.");
        }
        if !(1..=512).contains(&self.active_requests)
            || !(self.active_requests..=1024).contains(&self.total_requests)
        {
            return Err(
                "Use 1–512 active requests and an admission limit between the active limit and 1024.",
            );
        }
        self.worker.validate()?;
        if self.sizing == Sizing::Manual && self.worker.max_num_seqs < self.active_requests as u32 {
            return Err("Worker sequence slots must cover the gateway's active request limit.");
        }
        Ok(())
    }
}

pub(crate) struct Limit {
    semaphore: Arc<Semaphore>,
    state: Mutex<LimitState>,
}

struct LimitState {
    capacity: usize,
    retire_on_release: usize,
}

impl Limit {
    pub fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            semaphore: Arc::new(Semaphore::new(capacity)),
            state: Mutex::new(LimitState {
                capacity,
                retire_on_release: 0,
            }),
        })
    }

    pub fn resize(&self, capacity: usize) {
        let mut state = self.state.lock().unwrap();
        if capacity < state.capacity {
            let removed = state.capacity - capacity;
            state.retire_on_release += removed - self.semaphore.forget_permits(removed);
        } else {
            let added = capacity - state.capacity;
            let retained = added.min(state.retire_on_release);
            state.retire_on_release -= retained;
            self.semaphore.add_permits(added - retained);
        }
        state.capacity = capacity;
    }

    pub fn try_acquire(self: &Arc<Self>) -> Result<Permit, TryAcquireError> {
        loop {
            let permit = self.semaphore.clone().try_acquire_owned()?;
            if let Some(permit) = self.admit_permit(permit) {
                return Ok(permit);
            }
        }
    }

    pub async fn acquire(self: &Arc<Self>) -> Result<Permit, AcquireError> {
        loop {
            let permit = self.semaphore.clone().acquire_owned().await?;
            if let Some(permit) = self.admit_permit(permit) {
                return Ok(permit);
            }
        }
    }

    fn admit_permit(self: &Arc<Self>, permit: OwnedSemaphorePermit) -> Option<Permit> {
        let mut state = self.state.lock().unwrap();
        // Tokio can also return a reserved permit when it cancels an acquisition.
        // Settle any pending reduction before handing such a permit to a request.
        retire(&mut state, permit).map(|permit| Permit {
            limit: self.clone(),
            permit: Some(permit),
        })
    }
}

pub(crate) struct Permit {
    limit: Arc<Limit>,
    permit: Option<OwnedSemaphorePermit>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let permit = self.permit.take().unwrap();
        let mut state = self.limit.state.lock().unwrap();
        drop(retire(&mut state, permit));
    }
}

fn retire(state: &mut LimitState, permit: OwnedSemaphorePermit) -> Option<OwnedSemaphorePermit> {
    if state.retire_on_release == 0 {
        return Some(permit);
    }
    state.retire_on_release -= 1;
    permit.forget();
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_limits_follow_cache_capacity_and_initialized_sequence_slots() {
        let settings = CapacitySettings::default();
        assert_eq!(settings.sizing, Sizing::Automatic);
        for (tokens, slots, active, admitted) in [
            (None, 16, 4, 7),
            (Some(1), 16, 1, 2),
            (Some(1_000_000), 16, 3, 5),
            (Some(2_000_000), 16, 7, 12),
            (Some(8_000_000), 64, 31, 52),
            (Some(8_000_000), 16, 16, 27),
        ] {
            let limits = settings.effective(Some(EngineCapacity {
                kv_capacity_tokens: tokens,
                max_num_seqs: slots,
            }));
            assert_eq!(
                (limits.active_requests, limits.total_requests),
                (active, admitted)
            );
            assert_eq!(limits.using_fallback, tokens.is_none());
        }
    }

    #[test]
    fn saved_limits_without_a_sizing_mode_keep_manual_admission() {
        let settings: CapacitySettings = serde_json::from_value(serde_json::json!({
            "active_requests": 24, "total_requests": 40,
            "worker": {"max_num_seqs": 24, "max_num_batched_tokens": 4096, "kv_cache_gib": 0},
        }))
        .unwrap();
        assert_eq!(settings.sizing, Sizing::Manual);
        assert_eq!(settings.replay_memory_mib, 512);
        let limits = settings.effective(None);
        assert_eq!((limits.active_requests, limits.total_requests), (24, 40));
        assert!(!limits.using_fallback);
    }

    #[tokio::test]
    async fn resize_retires_in_use_permits_and_leaves_existing_work_alive() {
        let limit = Limit::new(4);
        let mut occupied = (0..4)
            .map(|_| limit.try_acquire().unwrap())
            .collect::<Vec<_>>();
        let mut waiter = tokio::spawn({
            let limit = limit.clone();
            async move { limit.acquire().await.unwrap() }
        });
        limit.resize(1);
        limit.resize(2);
        drop(occupied.pop());
        drop(occupied.pop());
        assert!(limit.try_acquire().is_err());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(5), &mut waiter)
                .await
                .is_err()
        );
        drop(occupied.pop());
        let next = waiter.await.unwrap();
        assert!(limit.try_acquire().is_err());
        limit.resize(3);
        assert!(limit.try_acquire().is_ok());
        drop(next);
    }
}
