use super::{Store, benchmarks::utc_ms};
use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use uuid::Uuid;

const DAY: i64 = 86_400_000;
const HOUR: f64 = 3_600_000.0;
const GIB: f64 = 1_073_741_824.0;
pub(crate) const SETTING: &str = "cost_rates";
const TAX_PRECISION: f64 = 1_000_000.0;
pub(super) const TAX_BASE: i128 = 100_000_000;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS cost_turn (
        id TEXT PRIMARY KEY, key_id TEXT NOT NULL, ended INTEGER, completed INTEGER,
        input_tokens INTEGER, output_tokens INTEGER
    );
    CREATE INDEX IF NOT EXISTS cost_turn_end ON cost_turn(ended);
    CREATE TABLE IF NOT EXISTS cost_worker (
        id TEXT PRIMARY KEY, quote INTEGER NOT NULL, disk_gib INTEGER NOT NULL,
        disk_start INTEGER, disk_end INTEGER, gpu_start INTEGER, gpu_end INTEGER
    );
    CREATE INDEX IF NOT EXISTS cost_worker_gpu_end ON cost_worker(gpu_end);
    CREATE TABLE IF NOT EXISTS cost_attempt (
        worker TEXT NOT NULL, turn TEXT NOT NULL, attempt INTEGER NOT NULL,
        began INTEGER NOT NULL, ended INTEGER, PRIMARY KEY(worker, turn, attempt)
    );
    CREATE TABLE IF NOT EXISTS cost_storage (
        id TEXT PRIMARY KEY, turn TEXT NOT NULL, at INTEGER NOT NULL, operation TEXT NOT NULL,
        bytes INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS cost_storage_time ON cost_storage(at);
    CREATE TABLE IF NOT EXISTS cost_object (
        id TEXT PRIMARY KEY, turn TEXT NOT NULL, bytes INTEGER NOT NULL,
        began INTEGER NOT NULL, ended INTEGER
    );
";

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rates {
    disk_microusd_per_gib_hour: Option<u32>,
    object_microusd_per_gib_hour: Option<u32>,
    object_microusd_per_operation: Option<u32>,
    transfer_microusd_per_gib: Option<u32>,
    pub(crate) tax_percent: Option<f64>,
}

impl Rates {
    pub(crate) fn valid_tax(self) -> bool {
        self.tax_percent.is_none_or(|percent| {
            let units = (percent * TAX_PRECISION).round();
            (0.0..=f64::from(u32::MAX)).contains(&units) && units / TAX_PRECISION == percent
        })
    }

    pub(super) fn tax_factor(self) -> i128 {
        TAX_BASE
            + self
                .tax_percent
                .map_or(0, |percent| (percent * TAX_PRECISION).round() as i128)
    }

    pub(crate) fn multiplier(self) -> f64 {
        self.tax_factor() as f64 / TAX_BASE as f64
    }

    pub(super) fn load(db: &Connection) -> Result<Self> {
        super::budget::setting(db, SETTING)
    }

    fn taxed(self, rate: f64) -> f64 {
        rate * self.multiplier()
    }
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct Estimate {
    pub(crate) microusd: f64,
    pub(crate) completed: u64,
    pub(crate) missing: BTreeSet<&'static str>,
}

impl Estimate {
    fn add(&mut self, other: &Self) {
        self.microusd += other.microusd;
        self.completed += other.completed;
        self.missing.extend(&other.missing);
    }

    fn charge(&mut self, rate: Option<f64>, quantity: f64, missing: &'static str) {
        if quantity > 0.0 {
            if let Some(rate) = rate {
                self.microusd += rate * quantity;
            } else {
                self.missing.insert(missing);
            }
        }
    }

    fn share(&self, n: usize) -> Self {
        Self {
            microusd: self.microusd / n as f64,
            ..self.clone()
        }
    }
}

#[derive(Default, Serialize)]
pub(crate) struct TokenEstimate {
    microusd: f64,
    tokens: u64,
    missing: BTreeSet<&'static str>,
}

impl TokenEstimate {
    fn add(&mut self, tokens: Option<u64>, cost: &Estimate) {
        if let Some(tokens) = tokens {
            self.tokens += tokens;
            self.microusd += cost.microusd;
            self.missing.extend(&cost.missing);
        } else {
            self.missing.insert("token_usage");
        }
    }
}

#[derive(Default, Serialize)]
pub(crate) struct Report {
    pub(crate) inference: Estimate,
    pub(crate) input_tokens: TokenEstimate,
    pub(crate) output_tokens: TokenEstimate,
    pub(crate) unallocated: Estimate,
    pub(crate) benchmark: Estimate,
    pub(crate) keys: BTreeMap<String, Estimate>,
    pub(crate) turns: BTreeMap<String, Estimate>,
    pub(crate) rates: Option<Rates>,
    pub(crate) tax_percent: Option<f64>,
}

#[derive(Clone)]
struct Turn {
    id: String,
    key: String,
    ended: Option<i64>,
    completed: bool,
    visible: bool,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

struct Attempt {
    worker: String,
    turn: String,
    began: i64,
    ended: i64,
}

struct Worker {
    id: String,
    quote: i64,
    disk_gib: i64,
    disk: Option<(i64, i64)>,
    gpu: Option<(i64, i64)>,
}

struct Meter {
    now: i64,
    lower: i64,
    usage_lower: i64,
    rates: Rates,
    direct: HashMap<String, Estimate>,
    overhead: BTreeMap<i64, Estimate>,
    benchmark: Estimate,
}

impl Meter {
    fn split(
        &mut self,
        turn: Option<&str>,
        start: i64,
        end: i64,
        rate: Option<f64>,
        missing: &'static str,
    ) {
        let start = start.max(self.usage_lower);
        let end = end.min(self.now);
        if start >= end {
            return;
        }
        if let Some(turn) = turn {
            self.direct.entry(turn.into()).or_default().charge(
                rate,
                (end - start) as f64 / HOUR,
                missing,
            );
        } else {
            for (day, duration) in daily(start.max(self.lower), end) {
                self.overhead
                    .entry(day)
                    .or_default()
                    .charge(rate, duration as f64 / HOUR, missing);
            }
        }
    }

    fn charge_worker(&mut self, worker: Worker, attempts: &[Attempt], benchmarks: &[(i64, i64)]) {
        let windows = [
            (
                worker.gpu,
                (worker.quote > 0).then(|| self.rates.taxed(worker.quote as f64)),
                "gpu_rate",
            ),
            (
                worker.disk,
                self.rates
                    .disk_microusd_per_gib_hour
                    .map(|r| self.rates.taxed(f64::from(r)) * worker.disk_gib as f64),
                "boot_disk_rate",
            ),
        ];
        for (window, rate, missing) in windows {
            let Some((start, end)) = window else { continue };
            if start >= end {
                continue;
            }
            let mut boundaries = BTreeMap::<i64, Vec<(bool, usize)>>::new();
            boundaries.entry(start).or_default();
            boundaries.entry(end).or_default();
            for (index, attempt) in attempts.iter().enumerate() {
                let from = attempt.began.max(start);
                let to = attempt.ended.min(end);
                if from < to {
                    boundaries.entry(from).or_default().push((true, index));
                    boundaries.entry(to).or_default().push((false, index));
                }
            }
            let bench_marker = attempts.len();
            for (from, to) in benchmarks {
                let from = (*from).max(start);
                let to = (*to).min(end);
                if from < to {
                    boundaries
                        .entry(from)
                        .or_default()
                        .push((true, bench_marker));
                    boundaries
                        .entry(to)
                        .or_default()
                        .push((false, bench_marker));
                }
            }
            let mut active = BTreeSet::<usize>::new();
            let mut previous = start;
            for (at, updates) in boundaries {
                if active.contains(&bench_marker) {
                    let duration = (at - previous.max(self.lower)).max(0);
                    self.benchmark.charge(rate, duration as f64 / HOUR, missing);
                } else if active.is_empty() {
                    self.split(None, previous, at, rate, missing);
                } else {
                    let shared = rate.map(|rate| rate / active.len() as f64);
                    for &index in &active {
                        self.split(Some(&attempts[index].turn), previous, at, shared, missing);
                    }
                }
                for (active_now, index) in updates {
                    if active_now {
                        active.insert(index);
                    } else {
                        active.remove(&index);
                    }
                }
                previous = at;
            }
        }
    }

    fn resolve(mut self, turns: Vec<Turn>, owner: Option<&str>) -> Report {
        let mut report = Report {
            benchmark: self.benchmark,
            rates: owner.is_none().then_some(self.rates),
            tax_percent: self.rates.tax_percent,
            ..Default::default()
        };
        let mut finished = BTreeMap::<i64, Vec<(Turn, Estimate)>>::new();
        for turn in turns {
            let estimate = self.direct.remove(&turn.id).unwrap_or_default();
            let Some(ended) = turn.ended.filter(|at| *at >= self.lower) else {
                if turn.ended.is_none() {
                    self.overhead
                        .entry(self.now.div_euclid(DAY))
                        .or_default()
                        .add(&estimate);
                }
                continue;
            };
            let day = ended.div_euclid(DAY);
            if turn.completed {
                finished.entry(day).or_default().push((turn, estimate));
            } else {
                self.overhead.entry(day).or_default().add(&estimate);
            }
        }
        for (day, turns) in finished {
            let shared = self
                .overhead
                .remove(&day)
                .unwrap_or_default()
                .share(turns.len());
            for (turn, mut estimate) in turns {
                estimate.add(&shared);
                estimate.completed = 1;
                if turn.visible {
                    report.inference.add(&estimate);
                    report.input_tokens.add(turn.input_tokens, &estimate);
                    report.output_tokens.add(turn.output_tokens, &estimate);
                    report.keys.entry(turn.key).or_default().add(&estimate);
                    if turn
                        .ended
                        .is_some_and(|at| at >= self.now.saturating_sub(DAY))
                    {
                        report.turns.insert(turn.id, estimate);
                    }
                }
            }
        }
        if owner.is_none() {
            for cost in self.overhead.values() {
                report.unallocated.add(cost);
            }
            report.inference.add(&report.unallocated);
        } else {
            report.benchmark = Estimate::default();
        }
        report
    }
}

fn daily(mut start: i64, end: i64) -> impl Iterator<Item = (i64, i64)> {
    std::iter::from_fn(move || {
        if start >= end {
            return None;
        }
        let day = start.div_euclid(DAY);
        let next = ((day + 1) * DAY).min(end);
        let duration = next - start;
        start = next;
        Some((day, duration))
    })
}

pub(super) fn admit(db: &Connection, id: &str, key: &str) -> Result<()> {
    db.execute(
        "INSERT INTO cost_turn(id,key_id) VALUES (?,?)",
        params![id, key],
    )?;
    Ok(())
}

pub(super) fn upgrade(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)?;
    let has_token_usage: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('cost_turn') WHERE name='input_tokens')",
        [],
        |row| row.get(0),
    )?;
    if !has_token_usage {
        db.execute_batch(
            "ALTER TABLE cost_turn ADD COLUMN input_tokens INTEGER;
             ALTER TABLE cost_turn ADD COLUMN output_tokens INTEGER;
             UPDATE cost_turn AS c
             SET input_tokens=json_extract(t.numeric_json,'$.prompt_tokens'),
                 output_tokens=json_extract(t.numeric_json,'$.output_tokens')
             FROM request_telemetry t WHERE c.id=t.id AND c.completed=1",
        )?;
    }
    Ok(())
}

pub(super) fn terminal(
    db: &Connection,
    id: &str,
    completed: bool,
    input_tokens: Option<u64>,
    output_tokens: u64,
) -> Result<()> {
    db.execute(
        "UPDATE cost_turn SET ended=?, completed=?, input_tokens=?, output_tokens=?
         WHERE id=? AND ended IS NULL",
        params![
            utc_ms(),
            completed,
            input_tokens.map(i64::try_from).transpose()?,
            i64::try_from(output_tokens)?,
            id,
        ],
    )?;
    Ok(())
}

pub(super) fn recover(db: &Connection) -> Result<()> {
    let now = utc_ms();
    db.execute(
        "UPDATE cost_turn SET ended=?, completed=0 WHERE ended IS NULL",
        [now],
    )?;
    db.execute("UPDATE cost_attempt SET ended=? WHERE ended IS NULL", [now])?;
    Ok(())
}

pub(super) fn worker_start(db: &Connection, id: &str, quote: u64) -> Result<()> {
    db.execute(
        "INSERT INTO cost_worker(id, quote, disk_gib) VALUES (?,?,?)",
        params![id, i64::try_from(quote)?, inferic_installer::BOOT_DISK_GIB],
    )?;
    Ok(())
}

pub(super) fn disk_start(db: &Connection, id: &str) -> Result<()> {
    db.execute(
        "UPDATE cost_worker SET disk_start=coalesce(disk_start,?) WHERE id=?",
        params![utc_ms(), id],
    )?;
    Ok(())
}

pub(super) fn gpu_start(db: &Connection, id: &str) -> Result<()> {
    disk_start(db, id)?;
    db.execute(
        "UPDATE cost_worker SET gpu_start=coalesce(gpu_start,?) WHERE id=?",
        params![utc_ms(), id],
    )?;
    Ok(())
}

pub(super) fn gpu_end(db: &Connection, id: &str) -> Result<()> {
    db.execute(
        "UPDATE cost_worker SET gpu_end=coalesce(gpu_end,?) WHERE id=?",
        params![utc_ms(), id],
    )?;
    Ok(())
}

pub(super) fn worker_end(db: &Connection, id: &str) -> Result<()> {
    gpu_end(db, id)?;
    db.execute(
        "UPDATE cost_worker SET disk_end=coalesce(disk_end,?) WHERE id=?",
        params![utc_ms(), id],
    )?;
    Ok(())
}

impl Store {
    pub(crate) fn cost_attempt(
        &self,
        worker: Uuid,
        turn: Uuid,
        attempt: u32,
        started: bool,
    ) -> Result<()> {
        let db = self.0.lock().unwrap();
        let parameters = params![worker.to_string(), turn.to_string(), attempt, utc_ms()];
        if started {
            db.execute(
                "INSERT OR IGNORE INTO cost_attempt(worker,turn,attempt,began) VALUES (?,?,?,?)",
                parameters,
            )?;
        } else {
            db.execute("UPDATE cost_attempt SET ended=?4 WHERE worker=?1 AND turn=?2 AND attempt=?3 AND ended IS NULL", parameters)?;
        }
        Ok(())
    }

    pub(crate) fn cost_checkpoint(
        &self,
        event: Uuid,
        turn: Uuid,
        object: &str,
        operation: &str,
        bytes: usize,
        stored: bool,
    ) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let now = utc_ms();
        let turn = turn.to_string();
        let bytes = i64::try_from(bytes)?;
        let new = tx.execute(
            "INSERT OR IGNORE INTO cost_storage(id,turn,at,operation,bytes) VALUES (?,?,?,?,?)",
            params![event.to_string(), turn, now, operation, bytes],
        )?;
        if new == 0 {
            return Ok(());
        }
        if stored {
            tx.execute(
                "INSERT OR IGNORE INTO cost_object(id,turn,bytes,began) VALUES (?,?,?,?)",
                params![object, turn, bytes, now],
            )?;
        }
        if operation == "delete" {
            tx.execute(
                "UPDATE cost_object SET ended=? WHERE id=? AND ended IS NULL",
                params![now, object],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn cost_report(&self, days: u8, owner: Option<&str>) -> Result<Report> {
        let db = self.0.lock().unwrap();
        let rates = Rates::load(&db)?;
        let now = utc_ms();
        let lower = (now.div_euclid(DAY) + 1 - i64::from(days)) * DAY;
        let usage_lower = lower - DAY;
        let mut meter = Meter {
            now,
            lower,
            usage_lower,
            rates,
            direct: HashMap::new(),
            overhead: BTreeMap::new(),
            benchmark: Estimate::default(),
        };
        let mut turns = db.prepare(
            "SELECT t.id,t.key_id,t.ended,coalesce(t.completed,0),
            ?2 IS NULL OR coalesce(k.owner=?2,0), t.input_tokens, t.output_tokens
            FROM cost_turn t LEFT JOIN api_keys k ON k.id=t.key_id
            WHERE t.ended>=?1 OR t.ended IS NULL",
        )?;
        let turns = turns
            .query_map(params![lower, owner], |r| {
                Ok(Turn {
                    id: r.get(0)?,
                    key: r.get(1)?,
                    ended: r.get(2)?,
                    completed: r.get(3)?,
                    visible: r.get(4)?,
                    input_tokens: r.get::<_, Option<i64>>(5)?.map(|tokens| tokens as u64),
                    output_tokens: r.get::<_, Option<i64>>(6)?.map(|tokens| tokens as u64),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let turn_ids: BTreeSet<&str> = turns.iter().map(|t| t.id.as_str()).collect();
        let mut workers = db.prepare("SELECT id,quote,disk_gib,disk_start,coalesce(disk_end,?2),
            gpu_start,coalesce(gpu_end,?2) FROM cost_worker WHERE (disk_start IS NOT NULL AND coalesce(disk_end,?2)>=?1)
               OR (gpu_start IS NOT NULL AND coalesce(gpu_end,?2)>=?1)")?;
        let workers = workers.query_map(params![usage_lower, now], |r| {
            Ok(Worker {
                id: r.get(0)?,
                quote: r.get(1)?,
                disk_gib: r.get(2)?,
                disk: r
                    .get::<_, Option<i64>>(3)?
                    .map(|start| Ok::<_, rusqlite::Error>((start, r.get(4)?)))
                    .transpose()?,
                gpu: r
                    .get::<_, Option<i64>>(5)?
                    .map(|start| Ok::<_, rusqlite::Error>((start, r.get(6)?)))
                    .transpose()?,
            })
        })?;
        let mut attempt_query = db.prepare(
            "SELECT worker,turn,began,coalesce(ended,?2)
            FROM cost_attempt WHERE coalesce(ended,?2)>=?1 ORDER BY worker,began",
        )?;
        let mut attempts = HashMap::<String, Vec<Attempt>>::new();
        for row in attempt_query.query_map(params![usage_lower, now], |r| {
            Ok(Attempt {
                worker: r.get(0)?,
                turn: r.get(1)?,
                began: r.get(2)?,
                ended: r.get(3)?,
            })
        })? {
            let row = row?;
            attempts.entry(row.worker.clone()).or_default().push(row);
        }
        let mut benchmark_query = db.prepare(
            "SELECT started_ms,coalesce(ended_ms,?2) FROM benchmark_runs
            WHERE worker_id=?1 AND coalesce(ended_ms,?2)>=?3 ORDER BY started_ms",
        )?;
        for worker in workers {
            let worker = worker?;
            let benchmarks = benchmark_query
                .query_map(params![worker.id, now, usage_lower], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let work = attempts.remove(&worker.id).unwrap_or_default();
            meter.charge_worker(worker, &work, &benchmarks);
        }
        let mut storage_query =
            db.prepare("SELECT turn,at,operation,bytes FROM cost_storage WHERE at>=?")?;
        let storage = storage_query.query_map([usage_lower], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in storage {
            let (turn, at, operation, bytes) = row?;
            let estimate = if turn_ids.contains(turn.as_str()) {
                meter.direct.entry(turn).or_default()
            } else if at >= lower {
                meter.overhead.entry(at.div_euclid(DAY)).or_default()
            } else {
                continue;
            };
            estimate.charge(
                rates
                    .object_microusd_per_operation
                    .map(|rate| rates.taxed(rate.into())),
                1.0,
                "object_operation_rate",
            );
            if operation != "delete" {
                estimate.charge(
                    rates
                        .transfer_microusd_per_gib
                        .map(|rate| rates.taxed(rate.into())),
                    bytes as f64 / GIB,
                    "transfer_rate",
                );
            }
        }
        let mut object_query = db.prepare(
            "SELECT turn,bytes,began,coalesce(ended,began+?2)
            FROM cost_object WHERE coalesce(ended,began+?2)>=?1",
        )?;
        let objects = object_query.query_map(params![usage_lower, DAY], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in objects {
            let (turn, bytes, started, ended) = row?;
            meter.split(
                turn_ids.contains(turn.as_str()).then_some(turn.as_str()),
                started,
                ended,
                rates
                    .object_microusd_per_gib_hour
                    .map(|rate| rates.taxed(rate.into()) * bytes as f64 / GIB),
                "object_storage_rate",
            );
        }
        // Direct worker storage is measured. Provider-side traffic and pre-existing bucket objects
        // require an external inventory or invoice to close the remaining coverage gap.
        let coverage_days = turns
            .iter()
            .filter_map(|turn| turn.ended)
            .map(|at| at.div_euclid(DAY))
            .collect::<BTreeSet<_>>();
        for day in coverage_days.into_iter().chain([now.div_euclid(DAY)]) {
            meter
                .overhead
                .entry(day)
                .or_default()
                .missing
                .insert("provider_storage_and_transfer_usage");
        }
        Ok(meter.resolve(turns, owner))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_turns_retries_idle_and_benchmark_conserve_spend() {
        let mut meter = Meter {
            now: 1_000,
            lower: 0,
            usage_lower: 0,
            rates: Rates {
                disk_microusd_per_gib_hour: Some(0),
                ..Default::default()
            },
            direct: HashMap::new(),
            overhead: BTreeMap::new(),
            benchmark: Estimate::default(),
        };
        let worker = |end| Worker {
            id: "worker".into(),
            quote: 3_600_000,
            disk_gib: 1,
            disk: Some((0, end)),
            gpu: Some((0, end)),
        };
        let attempt = |turn: &str, began, ended| Attempt {
            worker: "worker".into(),
            turn: turn.into(),
            began,
            ended,
        };
        meter.charge_worker(
            worker(1_000),
            &[attempt("a", 0, 500), attempt("b", 250, 750)],
            &[(900, 1_000)],
        );
        meter.charge_worker(
            worker(300),
            &[attempt("a", 0, 100), attempt("never_finished", 100, 200)],
            &[],
        );
        let turn = |id: &str, completed, visible| Turn {
            id: id.into(),
            key: id.into(),
            ended: Some(1_000),
            completed,
            visible,
            input_tokens: if id == "b" { None } else { Some(200) },
            output_tokens: Some(50),
        };
        let report = meter.resolve(
            vec![
                turn("a", true, true),
                turn("b", true, true),
                turn("never_finished", false, false),
            ],
            None,
        );
        assert_eq!(report.benchmark.microusd, 100.0);
        assert_eq!(report.unallocated.microusd, 0.0);
        assert_eq!(report.inference.microusd, 1_200.0);
        assert_eq!(report.inference.completed, 2);
        assert_eq!(report.input_tokens.tokens, 200);
        assert_eq!(report.input_tokens.microusd, 650.0);
        assert!(report.input_tokens.missing.contains("token_usage"));
        assert_eq!(report.output_tokens.tokens, 100);
        assert_eq!(report.output_tokens.microusd, 1_200.0);
        assert!(!report.output_tokens.missing.contains("token_usage"));
        assert_eq!(report.keys["a"].microusd, 650.0);
        assert_eq!(report.turns["b"].microusd, 550.0);
    }

    #[test]
    fn historical_costs_use_current_tax_once_across_measured_charges_and_allocations() {
        let dir = crate::tests::TestDir::new();
        let store = Store::open(&dir.0.join("tax-costs.sqlite")).unwrap();
        let now = utc_ms();
        let start = now - HOUR as i64;
        let db = store.0.lock().unwrap();
        db.execute(
            "INSERT INTO cost_turn VALUES ('request','key',?,1,100,20)",
            [now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO cost_worker VALUES ('worker',3600000,1,?1,?2,?1,?2)",
            params![start, now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO cost_attempt VALUES ('worker','request',1,?,?)",
            params![start, now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO cost_storage VALUES ('put','request',?,'put',1073741824)",
            [now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO cost_object VALUES ('object','request',1073741824,?,?)",
            params![start, now],
        )
        .unwrap();
        drop(db);
        let mut rates = Rates {
            disk_microusd_per_gib_hour: Some(100),
            object_microusd_per_gib_hour: Some(200),
            object_microusd_per_operation: Some(300),
            transfer_microusd_per_gib: Some(400),
            tax_percent: None,
        };
        let report = || store.cost_report(7, None).unwrap();
        store.put(SETTING, &rates).unwrap();
        let before = report();
        assert_eq!(before.tax_percent, None);
        assert_eq!(before.inference.microusd, 3_601_000.0);
        rates.tax_percent = Some(0.0);
        store.put(SETTING, &rates).unwrap();
        let zero = report();
        assert_eq!(zero.tax_percent, Some(0.0));
        assert_eq!(zero.inference.microusd, before.inference.microusd);
        rates.tax_percent = Some(19.625);
        store.put(SETTING, &rates).unwrap();
        let taxed = report();
        let expected = before.inference.microusd * 1.19625;
        for cost in [
            taxed.inference.microusd,
            taxed.turns["request"].microusd,
            taxed.keys["key"].microusd,
            taxed.input_tokens.microusd,
            taxed.output_tokens.microusd,
        ] {
            assert!((cost - expected).abs() < 0.000001);
        }
        assert_eq!(taxed.inference.missing, before.inference.missing);
    }

    #[test]
    fn token_usage_survives_expiry_and_backfills_from_retained_telemetry() {
        let dir = crate::tests::TestDir::new();
        let path = dir.0.join("costs.sqlite3");
        let store = Store::open(&path).unwrap();
        let key = store
            .create_api_key("costs", None, false, None)
            .unwrap()
            .unwrap()
            .id
            .to_string();
        let complete = |store: &Store, input, output| {
            let id = Uuid::new_v4();
            let mut timing = crate::request_timing::RequestTiming::default();
            timing.prompt_tokens = Some(input);
            timing.output_tokens = output;
            assert!(store.admit_request(id, &key, None).unwrap());
            store
                .end_with_timing(id, "Completed", output, Some(&timing))
                .unwrap();
        };
        complete(&store, 700, 60);
        let db = store.0.lock().unwrap();
        db.execute_batch(
            "ALTER TABLE cost_turn DROP COLUMN input_tokens;
             ALTER TABLE cost_turn DROP COLUMN output_tokens;",
        )
        .unwrap();
        drop(db);
        drop(store);
        let store = Store::open(&path).unwrap();
        complete(&store, 300, 40);
        {
            let db = store.0.lock().unwrap();
            db.execute("UPDATE request_timings SET started=0", [])
                .unwrap();
        }
        store.expire().unwrap();
        let report = store.cost_report(7, None).unwrap();
        assert_eq!(report.input_tokens.tokens, 1_000);
        assert_eq!(report.output_tokens.tokens, 100);
    }

    #[test]
    fn no_completed_turn_leaves_spend_unallocated_with_missing_rates() {
        let mut meter = Meter {
            now: DAY + 100,
            lower: DAY,
            usage_lower: 0,
            rates: Rates::default(),
            direct: HashMap::new(),
            overhead: BTreeMap::new(),
            benchmark: Estimate::default(),
        };
        meter.split(None, 0, DAY + 100, Some(HOUR), "gpu_lifetime");
        meter.split(None, DAY, DAY + 100, None, "boot_disk_rate");
        let report = meter.resolve(Vec::new(), None);
        assert_eq!(report.unallocated.microusd, 100.0);
        assert!(report.unallocated.missing.contains("boot_disk_rate"));
    }
}
