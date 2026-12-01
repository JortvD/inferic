use inferic_protocol::WorkerCapacity;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore, TryAcquireError};

pub(crate) const SETTING: &str = "request_capacity";

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CapacitySettings {
    pub active_requests: usize,
    pub total_requests: usize,
    pub worker: WorkerCapacity,
}

impl Default for CapacitySettings {
    fn default() -> Self {
        Self {
            active_requests: 160,
            total_requests: 192,
            worker: WorkerCapacity::default(),
        }
    }
}

impl CapacitySettings {
    pub fn validate(self) -> Result<(), &'static str> {
        if !(1..=512).contains(&self.active_requests)
            || !(self.active_requests..=1024).contains(&self.total_requests)
        {
            return Err(
                "Use 1–512 active requests and an admission limit between the active limit and 1024.",
            );
        }
        self.worker.validate()?;
        if self.worker.max_num_seqs < self.active_requests as u32 {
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
