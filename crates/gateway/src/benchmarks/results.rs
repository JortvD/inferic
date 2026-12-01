use crate::store::benchmarks::Record;
use inferic_protocol::benchmark::{self, Group, Scenario, Score};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
pub struct Filter {
    pub group: Option<Group>,
    pub concurrency: Option<u32>,
}

impl Filter {
    fn matches(&self, row: &Scenario) -> bool {
        self.group.is_none_or(|group| group == row.group)
            && self
                .concurrency
                .is_none_or(|concurrency| concurrency == row.concurrency)
    }

    fn unrestricted(&self) -> bool {
        self.group.is_none() && self.concurrency.is_none()
    }
}

#[derive(Default)]
struct Trial {
    scenarios: Vec<Scenario>,
    requested: Option<Value>,
    effective: Option<Value>,
    tokenizer: Option<Value>,
    startup_ms: Option<u64>,
    outcome: Option<String>,
    reason: Option<String>,
    eligible: bool,
    accepted_draft_tokens: Option<f64>,
}

#[derive(Serialize)]
pub struct Candidate {
    id: String,
    phase: String,
    outcome: Option<String>,
    reason: Option<String>,
    requested: Option<Value>,
    effective: Option<Value>,
    tokenizer: Option<Value>,
    startup_ms: Option<u64>,
    accepted_draft_tokens: Option<f64>,
    eligible: bool,
    pub score: Score,
    scenarios: Vec<Scenario>,
    submitted_scenarios: usize,
    requests: u32,
    first_useful_ms: Option<f64>,
    throughput_tokens_per_sec: Option<f64>,
    p95_gap_ms: Option<f64>,
}

#[derive(Serialize)]
pub struct Results {
    pub candidates: Vec<Candidate>,
    pub recommendation: Value,
}

pub fn summarize(records: &[Record], filter: &Filter, completed: bool) -> Results {
    let mut trials = BTreeMap::<(String, String), Trial>::new();
    let mut tokenizer = BTreeMap::new();
    for record in records {
        let event = &record.event;
        let Some(candidate) = event["candidate"].as_str() else {
            continue;
        };
        let Some(phase) = event["phase"].as_str() else {
            continue;
        };
        if phase == "tokenizer_parity" && event["data"]["state"] == "tokenizer_parity" {
            tokenizer.insert(candidate, event["data"].clone());
            continue;
        }
        if !matches!(phase, "screen" | "confirm") {
            continue;
        }
        let data = &event["data"];
        let trial = trials.entry((phase.into(), candidate.into())).or_default();
        match event["kind"].as_str() {
            Some("scenario") => {
                if let Ok(row) = serde_json::from_value::<Scenario>(data.clone()) {
                    trial.scenarios.push(row);
                }
            }
            Some("transition") => match data["state"].as_str() {
                Some(
                    state @ ("active_baseline"
                    | "intentional_restart"
                    | "engine_ready"
                    | "failed"
                    | "unsupported"
                    | "skipped"
                    | "trial_complete"),
                ) => {
                    trial.outcome = Some(state.into());
                    if let Some(reason) = data["reason"].as_str() {
                        trial.reason = Some(reason.into());
                    }
                    if data["requested"].is_object() {
                        trial.requested = Some(data["requested"].clone());
                    }
                    if data["effective"].is_object() {
                        trial.effective = Some(data["effective"].clone());
                    }
                    if let Some(startup) = data["startup_ms"].as_u64() {
                        trial.startup_ms = Some(startup);
                    }
                    if state == "trial_complete" {
                        trial.eligible = data["eligible"] == true;
                        trial.accepted_draft_tokens = data["accepted_draft_tokens"].as_f64();
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    let base: BTreeMap<_, _> = trials
        .iter()
        .filter(|((_, id), _)| id == "baseline")
        .map(|((phase, _), trial)| {
            (
                phase.clone(),
                (
                    trial.eligible,
                    trial
                        .scenarios
                        .iter()
                        .filter(|row| filter.matches(row))
                        .cloned()
                        .collect::<Vec<_>>(),
                ),
            )
        })
        .collect();

    let mut candidates: Vec<_> = trials
        .into_iter()
        .map(|((phase, id), mut trial)| {
            trial.tokenizer = tokenizer.get(id.as_str()).cloned();
            let submitted_scenarios = trial.scenarios.len();
            trial.scenarios.retain(|row| filter.matches(row));
            let (base_eligible, baseline) = base
                .get(&phase)
                .map_or((false, &[][..]), |(eligible, rows)| {
                    (*eligible, rows.as_slice())
                });
            let score = benchmark::compare(baseline, &trial.scenarios);
            let metric = |field: fn(&Scenario) -> Option<f64>| {
                median(
                    trial
                        .scenarios
                        .iter()
                        .filter(|row| row.scoreable)
                        .filter_map(field)
                        .collect(),
                )
            };
            Candidate {
                id,
                phase,
                outcome: trial.outcome,
                reason: trial.reason,
                requested: trial.requested,
                effective: trial.effective,
                tokenizer: trial.tokenizer,
                startup_ms: trial.startup_ms,
                accepted_draft_tokens: trial.accepted_draft_tokens,
                eligible: base_eligible && trial.eligible,
                requests: trial.scenarios.iter().map(|row| row.requests).sum(),
                first_useful_ms: metric(|row| row.first_useful_ms),
                throughput_tokens_per_sec: metric(|row| row.decode_tokens_per_sec),
                p95_gap_ms: metric(|row| row.p95_gap_ms),
                scenarios: trial.scenarios,
                submitted_scenarios,
                score,
            }
        })
        .collect();
    candidates.sort_by(|a, b| {
        a.phase
            .cmp(&b.phase)
            .then_with(|| {
                b.score
                    .balanced
                    .unwrap_or_default()
                    .total_cmp(&a.score.balanced.unwrap_or_default())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    let confirmed = || {
        candidates.iter().filter(|c| {
            c.phase == "confirm" && c.eligible && c.score.correct && c.score.balanced.is_some()
        })
    };
    let winner = completed && filter.unrestricted();
    let best_balanced = winner
        .then(|| confirmed().find(|c| c.id != "baseline" && c.score.passes_threshold))
        .flatten();
    let top = |metric: fn(&Candidate) -> Option<f64>| {
        confirmed()
            .filter_map(|c| Some((c, metric(c)?)))
            .max_by(|(a, va), (b, vb)| va.total_cmp(vb).then_with(|| b.id.cmp(&a.id)))
            .map(|(c, _)| c.id.as_str())
    };
    let reason = if !completed {
        "Run is active or did not finish. Committed measurements remain available."
    } else if !filter.unrestricted() {
        "Filtered comparisons show matched fixtures. The balanced recommendation uses all three workload groups."
    } else if best_balanced.is_some() {
        "Confirmed improvement of at least 3% with all three groups and no first useful output or p95 gap regression above 10%."
    } else if confirmed().any(|c| c.id != "baseline") {
        "Confirmed alternatives did not improve the balanced score by at least 3% within the group latency and gap limits."
    } else {
        "No candidate passed correctness and completed matched confirmation in all three workload groups."
    };
    let recommendation = json!({
        "balanced":best_balanced.map_or("baseline",|c|c.id.as_str()),
        "reason":reason,
        "final":winner,
        "best_first_useful":top(|c|geometric(c,|g|g.first_useful)),
        "highest_throughput":top(|c|geometric(c,|g|g.throughput)),
        "best_long_context":top(|c|c.score.groups.iter().find(|g|g.group==Group::LongContext).map(|g|g.score)),
    });
    Results {
        candidates,
        recommendation,
    }
}

fn geometric(candidate: &Candidate, field: fn(&benchmark::GroupScore) -> f64) -> Option<f64> {
    (!candidate.score.groups.is_empty()).then(|| {
        (candidate
            .score
            .groups
            .iter()
            .map(|g| field(g).ln())
            .sum::<f64>()
            / candidate.score.groups.len() as f64)
            .exp()
    })
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    values.get(middle).map(|n| {
        if values.len() % 2 == 0 {
            (values[middle - 1] + *n) / 2.0
        } else {
            *n
        }
    })
}

pub fn csv(results: &Results) -> String {
    use std::fmt::Write;
    let mut csv = String::from(
        "candidate,phase,outcome,eligible,requests,first_useful_ms,decode_tokens_per_sec,p95_gap_ms,balanced_ratio,solo_ratio,concurrent_ratio,long_context_ratio,threshold_passed\r\n",
    );
    let fixed = |value: Option<f64>| value.map(|n| format!("{n:.6}")).unwrap_or_default();
    for row in &results.candidates {
        let group = |group| {
            fixed(
                row.score
                    .groups
                    .iter()
                    .find(|score| score.group == group)
                    .map(|g| g.score),
            )
        };
        writeln!(
            csv,
            "{},{},{},{},{},{},{},{},{},{},{},{},{}\r",
            cell(&row.id),
            cell(&row.phase),
            cell(row.outcome.as_deref().unwrap_or_default()),
            row.eligible,
            row.requests,
            fixed(row.first_useful_ms),
            fixed(row.throughput_tokens_per_sec),
            fixed(row.p95_gap_ms),
            fixed(row.score.balanced),
            group(Group::Solo),
            group(Group::Concurrent),
            group(Group::LongContext),
            row.score.passes_threshold,
        )
        .expect("write to string");
    }
    csv
}

fn cell(value: &str) -> String {
    let value = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    format!("\"{}\"", value.replace('"', "\"\""))
}
