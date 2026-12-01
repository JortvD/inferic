//! Versioned wire types for same-worker benchmarks.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCHEMA_VERSION: u32 = 1;
pub const CORPUS_VERSION: &str = "codex-synthetic-1";
pub const CORPUS_SEED: u64 = 682_317;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Simple,
    Deep,
}

impl Mode {
    pub fn target_secs(self) -> u64 {
        match self {
            Self::Simple => 30 * 60,
            Self::Deep => 120 * 60,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Event {
    pub sequence: u64,
    pub utc_ms: u64,
    pub offset_ms: u64,
    pub candidate: Option<String>,
    pub phase: String,
    #[serde(flatten)]
    pub evidence: Evidence,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Evidence {
    Hardware(Value),
    Plan(Value),
    Transition(Value),
    Request(Value),
    Scenario(Scenario),
    Resource(Value),
    Metrics(Value),
    Log(Value),
    Dropped(Value),
    Terminal(Terminal),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Terminal {
    pub status: Status,
    pub restored: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Completed,
    Cancelled,
    Failed,
    Interrupted,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Solo,
    Concurrent,
    LongContext,
}

pub const GROUPS: [Group; 3] = [Group::Solo, Group::Concurrent, Group::LongContext];

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Scenario {
    pub fixture: String,
    pub scenario: String,
    pub group: Group,
    pub concurrency: u32,
    pub achieved_concurrency: u32,
    pub requests: u32,
    pub correct: bool,
    pub scoreable: bool,
    pub first_useful_ms: Option<f64>,
    pub decode_tokens_per_sec: Option<f64>,
    pub p95_gap_ms: Option<f64>,
}

/// Ratios are oriented so that a value above one is an improvement.
#[derive(Clone, Debug, Serialize)]
pub struct GroupScore {
    pub group: Group,
    pub fixtures: usize,
    pub requests: u32,
    pub first_useful: f64,
    pub throughput: f64,
    pub stream_gap: f64,
    pub score: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Score {
    pub groups: Vec<GroupScore>,
    pub balanced: Option<f64>,
    pub correct: bool,
    pub passes_threshold: bool,
}

pub fn compare(baseline: &[Scenario], candidate: &[Scenario]) -> Score {
    use std::collections::BTreeSet;
    let mut groups = Vec::new();
    let mut correct = !baseline.is_empty()
        && candidate.iter().all(|s| s.correct)
        && baseline.iter().all(|s| s.correct);
    for group in GROUPS {
        let expected: BTreeSet<_> = baseline
            .iter()
            .filter(|row| row.group == group && row.scoreable)
            .map(|row| (&row.fixture, row.concurrency))
            .collect();
        if expected.is_empty() {
            continue;
        }
        let mut sums = [0.0; 3];
        let mut requests = 0;
        let count = expected.len();
        let mut matched = 0;
        for (fixture, concurrency) in expected {
            let matching = |row: &&Scenario| {
                row.group == group
                    && row.scoreable
                    && &row.fixture == fixture
                    && row.concurrency == concurrency
            };
            let base: Vec<_> = baseline.iter().filter(matching).collect();
            let tuned: Vec<_> = candidate.iter().filter(matching).collect();
            let values = |rows: &[&Scenario], field: fn(&Scenario) -> Option<f64>| {
                let mut numbers: Vec<_> = rows
                    .iter()
                    .filter_map(|row| field(row))
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .collect();
                numbers.sort_by(f64::total_cmp);
                let middle = numbers.len() / 2;
                numbers
                    .get(middle)
                    .map(|n| {
                        if numbers.len() % 2 == 0 {
                            (numbers[middle - 1] + *n) / 2.0
                        } else {
                            *n
                        }
                    })
                    .map(|n| n.max(0.001))
            };
            let measures: [fn(&Scenario) -> Option<f64>; 3] = [
                |s| s.first_useful_ms,
                |s| s.decode_tokens_per_sec,
                |s| s.p95_gap_ms,
            ];
            let ratios = measures
                .into_iter()
                .enumerate()
                .map(|(index, field)| {
                    let a = values(&base, field)?;
                    let b = values(&tuned, field)?;
                    Some(if index == 1 { b / a } else { a / b })
                })
                .collect::<Option<Vec<_>>>();
            if let Some(ratios) = ratios {
                for (sum, ratio) in sums.iter_mut().zip(ratios) {
                    *sum += ratio.ln();
                }
                matched += 1;
                requests += tuned.into_iter().map(|s| s.requests).sum::<u32>();
            }
        }
        if matched == count {
            let [first_useful, throughput, stream_gap] = sums.map(|n| (n / count as f64).exp());
            groups.push(GroupScore {
                group,
                fixtures: count,
                requests,
                first_useful,
                throughput,
                stream_gap,
                score: (first_useful * throughput * stream_gap).cbrt(),
            });
        } else {
            correct = false;
        }
    }
    let balanced = (groups.len() == GROUPS.len())
        .then(|| (groups.iter().map(|g| g.score.ln()).sum::<f64>() / GROUPS.len() as f64).exp());
    let passes_threshold = correct
        && balanced.is_some_and(|score| score >= 1.03)
        && groups
            .iter()
            .all(|g| g.first_useful >= 1.0 / 1.10 && g.stream_gap >= 1.0 / 1.10);
    Score {
        groups,
        balanced,
        correct,
        passes_threshold,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workload() -> Vec<Scenario> {
        GROUPS
            .into_iter()
            .map(|group| Scenario {
                group,
                fixture: format!("{group:?}"),
                scenario: "fixture".into(),
                concurrency: 1,
                achieved_concurrency: 1,
                requests: 4,
                correct: true,
                scoreable: true,
                first_useful_ms: Some(100.0),
                decode_tokens_per_sec: Some(40.0),
                p95_gap_ms: Some(20.0),
            })
            .collect()
    }

    #[test]
    fn ranking_requires_all_groups_and_rejects_regressed_latency() {
        let baseline = workload();
        assert!(!compare(&baseline, &baseline).passes_threshold);
        assert!(compare(&baseline, &baseline[1..]).balanced.is_none());
        let mut candidate = baseline.clone();
        for row in &mut candidate {
            row.decode_tokens_per_sec = Some(64.0);
        }
        assert!(compare(&baseline, &candidate).passes_threshold);
        candidate[0].first_useful_ms = Some(111.0);
        let result = compare(&baseline, &candidate);
        assert!(result.balanced.unwrap() >= 1.03);
        assert!(!result.passes_threshold);
        candidate[0].first_useful_ms = Some(110.0);
        assert!(compare(&baseline, &candidate).passes_threshold);
    }
}
