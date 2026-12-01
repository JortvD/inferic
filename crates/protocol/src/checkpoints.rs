use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    #[default]
    Auto,
    Recompute,
    Import,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Estimates {
    pub prefill_ms_per_kib: f64,
    pub import_ms_per_mib: f64,
    pub import_queue_ms: f64,
    pub cached_fraction: f64,
}

impl Estimates {
    pub fn favors_import(self, work_bytes: u64, import_bytes: u64, busy: bool) -> bool {
        let prefill = self.prefill_ms_per_kib * work_bytes as f64 / 1024.0;
        let copy = self.import_ms_per_mib * import_bytes as f64 / 1_048_576.0;
        let queue = if busy {
            self.import_queue_ms.max(100.0)
        } else {
            self.import_queue_ms
        };
        queue + copy + prefill * (1.0 - self.cached_fraction) < prefill
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct Pressure {
    pub buffered_bytes: u64,
    pub high_water_bytes: u64,
    pub credit_wait_ms: u64,
    pub acknowledgement_wait_ms: u64,
    pub acknowledged_frames: u64,
    pub batches: u64,
    pub batch_bytes: u64,
    pub batch_age_ms: u64,
    pub upload_ms: u64,
    pub retries: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    NoCheckpoint,
    RecomputeRequested,
    RecomputeSparseEvidence,
    RecomputeFaster,
    ImportRequested,
    ImportEstimatedFaster,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct Recovery {
    pub decision: Option<Decision>,
    pub work_bytes: u64,
    pub prefill_ms: Option<f64>,
    pub prompt_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub import_bytes: Option<u64>,
    pub import_ms: Option<u64>,
    pub import_queue_ms: Option<u64>,
    pub import_succeeded: bool,
}

impl Policy {
    pub fn decision(
        self,
        estimates: Option<Estimates>,
        work_bytes: u64,
        import_bytes: u64,
        busy: bool,
    ) -> Decision {
        match (self, estimates, import_bytes) {
            (_, _, 0) => Decision::NoCheckpoint,
            (Self::Recompute, _, _) => Decision::RecomputeRequested,
            (Self::Import, _, _) => Decision::ImportRequested,
            (Self::Auto, None, _) => Decision::RecomputeSparseEvidence,
            (Self::Auto, Some(rates), _) if rates.favors_import(work_bytes, import_bytes, busy) => {
                Decision::ImportEstimatedFaster
            }
            (Self::Auto, Some(_), _) => Decision::RecomputeFaster,
        }
    }
}

impl Decision {
    pub fn imports(self) -> bool {
        matches!(self, Self::ImportRequested | Self::ImportEstimatedFaster)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn auto_compares_transfer_queue_and_remaining_prefill() {
        let rates = Estimates {
            prefill_ms_per_kib: 8.0,
            import_ms_per_mib: 10.0,
            import_queue_ms: 20.0,
            cached_fraction: 0.75,
        };
        assert!(
            !Policy::Auto
                .decision(None, 131_072, 1_000_000, false)
                .imports()
        );
        assert!(
            Policy::Auto
                .decision(Some(rates), 131_072, 1_000_000, false)
                .imports()
        );
        assert!(
            !Policy::Auto
                .decision(Some(rates), 1024, 1_000_000, true)
                .imports()
        );
        assert!(
            !Policy::Import
                .decision(Some(rates), 1024, 0, false)
                .imports()
        );
        assert!(
            Policy::Import
                .decision(None, 1024, 1_000_000, true)
                .imports()
        );
        assert!(
            !Policy::Recompute
                .decision(Some(rates), 131_072, 1_000_000, false)
                .imports()
        );
    }
}
