use super::{
    Store,
    costs::{self, Rates, TAX_BASE},
    webhooks::{Event, emit, incident, once},
};
use anyhow::Result;
use jiff::{Timestamp, ToSpan, tz::TimeZone};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::ops::Range;

const SETTINGS: &str = "spending_limits";
const STATE: &str = "spending_limit_state";
const HOUR_MS: i128 = 3_600_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
    pub daily_microusd: Option<u64>,
    pub monthly_microusd: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Period {
    pub limit_microusd: Option<u64>,
    pub estimate_microusd: f64,
    pub starts_at: Timestamp,
    pub resets_at: Timestamp,
    pub reached: bool,
    pub incomplete: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Gate {
    pub configured: bool,
    pub daily_reset: Option<Timestamp>,
    pub monthly_reset: Option<Timestamp>,
    pub draining: bool,
}

impl Gate {
    pub fn blocked(&self) -> bool {
        self.daily_reset.is_some() || self.monthly_reset.is_some() || self.draining
    }

    pub fn message(&self) -> String {
        match (self.daily_reset, self.monthly_reset) {
            (Some(daily), Some(monthly)) => {
                format!(
                    "Inferic reached its daily spending limit (resets {daily}) and monthly spending limit (resets {monthly})."
                )
            }
            (Some(reset), None) => {
                format!("Inferic reached its daily spending limit (resets {reset}).")
            }
            (None, Some(reset)) => {
                format!("Inferic reached its monthly spending limit (resets {reset}).")
            }
            (None, None) => {
                "Inferic is finishing worker cleanup after a spending limit was reached.".into()
            }
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Status {
    pub limits: Limits,
    pub tax_percent: Option<f64>,
    pub daily: Period,
    pub monthly: Period,
    pub reliable_since: Option<Timestamp>,
    pub blocked: bool,
    pub draining: bool,
    #[serde(skip)]
    pub gate: Gate,
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    blocked: bool,
    draining: bool,
}

pub(super) fn upgrade(db: &Connection) -> Result<()> {
    // Older releases may have worker history without allocation timestamps.
    // Mark when tracking was installed if historical coverage is incomplete.
    db.execute(
        "INSERT OR IGNORE INTO settings
         SELECT 'gpu_cost_coverage_since_ms', max(coalesce(w.ended_at*1000+1000,?))
         FROM spot_workers w LEFT JOIN cost_worker c USING(id)
         WHERE c.id IS NULL OR (w.ready_ms IS NOT NULL AND c.gpu_start IS NULL)
         HAVING count(*)>0",
        [super::benchmarks::utc_ms().to_string()],
    )?;
    Ok(())
}

pub(super) fn coverage(db: &Connection) -> Result<Option<Timestamp>> {
    let ms: Option<i64> = db
        .query_row(
            "SELECT value FROM settings WHERE key='gpu_cost_coverage_since_ms'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|s| s.parse())
        .transpose()?;
    Ok(ms.map(Timestamp::from_millisecond).transpose()?)
}

pub(super) fn setting<T: serde::de::DeserializeOwned + Default>(
    db: &Connection,
    key: &str,
) -> Result<T> {
    let encoded = db
        .query_row("SELECT value FROM settings WHERE key=?", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    Ok(encoded
        .map(|value| serde_json::from_str(&value))
        .transpose()?
        .unwrap_or_default())
}

fn save(db: &Connection, key: &str, value: &impl Serialize) -> Result<()> {
    db.execute(
        "INSERT INTO settings VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, serde_json::to_string(value)?],
    )?;
    Ok(())
}

fn period(
    db: &Connection,
    now: Timestamp,
    window: Range<Timestamp>,
    limit: Option<u64>,
    (reliable_since, tax_factor): (Option<Timestamp>, i128),
    name: &str,
    events: (Event, Event),
) -> Result<Period> {
    let Range { start, end: reset } = window;
    let now = now.as_millisecond();
    let lower = start.as_millisecond();
    let mut stmt = db.prepare_cached(
        "SELECT quote, max(gpu_start,?1), min(coalesce(gpu_end,?2),?2)
         FROM cost_worker WHERE gpu_start<?2 AND (gpu_end IS NULL OR gpu_end>?1)",
    )?;
    let mut rows = stmt.query(params![lower, now])?;
    let mut cost = 0i128;
    let mut incomplete = reliable_since.is_some_and(|since| start < since);
    while let Some(row) = rows.next()? {
        let quote: i64 = row.get(0)?;
        let from: i64 = row.get(1)?;
        let to: i64 = row.get(2)?;
        if quote <= 0 {
            incomplete = true;
        } else {
            cost += i128::from(quote) * i128::from((to - from).max(0));
        }
    }
    let taxed = cost * tax_factor;
    let unit = HOUR_MS * TAX_BASE;
    let baseline = Period {
        limit_microusd: limit,
        estimate_microusd: taxed as f64 / unit as f64,
        starts_at: start,
        resets_at: reset,
        reached: limit.is_some_and(|limit| taxed >= i128::from(limit) * unit),
        incomplete,
    };
    if let Some(limit) = limit {
        if baseline.reached {
            // Mark the warning as consumed even if the limit was crossed in one jump.
            db.execute(
                "INSERT OR IGNORE INTO webhook_once VALUES (?,?)",
                params![format!("budget:{name}:{start}:warning"), now],
            )?;
            once(
                db,
                &format!("budget:{name}:{start}:reached"),
                events.1,
                json!(baseline),
                now,
            )?;
        } else if taxed * 5 >= i128::from(limit) * unit * 4 {
            once(
                db,
                &format!("budget:{name}:{start}:warning"),
                events.0,
                json!(baseline),
                now,
            )?;
        }
    }
    Ok(baseline)
}

impl Store {
    pub(crate) fn evaluate_budget(
        &self,
        now: Timestamp,
        updated: Option<Limits>,
    ) -> Result<Status> {
        self.budget_with_rates(now, updated, None)
    }

    pub(crate) fn save_cost_rates(&self, now: Timestamp, rates: Rates) -> Result<Status> {
        self.budget_with_rates(now, None, Some(rates))
    }

    fn budget_with_rates(
        &self,
        now: Timestamp,
        updated: Option<Limits>,
        rates: Option<Rates>,
    ) -> Result<Status> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let rates = if let Some(rates) = rates {
            save(&tx, costs::SETTING, &rates)?;
            rates
        } else {
            Rates::load(&tx)?
        };
        let now_ms = now.as_millisecond();
        let previous: Limits = setting(&tx, SETTINGS)?;
        let limits = updated.unwrap_or(previous);
        if limits != previous {
            save(&tx, SETTINGS, &limits)?;
            emit(
                &tx,
                Event::SpendingLimitsChanged,
                json!({"previous":previous,"current":limits}),
                now_ms,
            )?;
        }

        let today = now.to_zoned(TimeZone::UTC).date();
        let month = today.with().day(1).build()?;
        let midnight = |date: jiff::civil::Date| {
            date.at(0, 0, 0, 0)
                .to_zoned(TimeZone::UTC)
                .map(|time| time.timestamp())
        };
        let reliable_since = coverage(&tx)?;
        let daily = period(
            &tx,
            now,
            midnight(today)?..midnight(today.tomorrow()?)?,
            limits.daily_microusd,
            (reliable_since, rates.tax_factor()),
            "daily",
            (Event::DailyBudgetWarning, Event::DailyBudgetReached),
        )?;
        let monthly = period(
            &tx,
            now,
            midnight(month)?..midnight(month.checked_add(1.month())?)?,
            limits.monthly_microusd,
            (reliable_since, rates.tax_factor()),
            "monthly",
            (Event::MonthlyBudgetWarning, Event::MonthlyBudgetReached),
        )?;

        let previous_state: State = setting(&tx, STATE)?;
        let reached = daily.reached || monthly.reached;
        let draining = (reached || previous_state.draining)
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE (key IN ('slot','candidate_slot','draining_slot') OR key GLOB 'draining_slot_*')
                           AND json_extract(value,'$.staging')=0)
                 OR EXISTS(SELECT 1 FROM worker_cleanup)",
                [],
                |r| r.get::<_, bool>(0),
            )?;
        let blocked = reached || draining;
        if previous_state.blocked && !blocked {
            emit(
                &tx,
                Event::InferenceUnblocked,
                json!({"daily":daily,"monthly":monthly}),
                now_ms,
            )?;
        }
        if previous_state.blocked != blocked || previous_state.draining != draining {
            save(&tx, STATE, &State { blocked, draining })?;
        }
        let incomplete = daily.incomplete || monthly.incomplete;
        incident(
            &tx,
            "spend_estimate",
            incomplete,
            if incomplete {
                Event::SpendEstimateDegraded
            } else {
                Event::SpendEstimateRestored
            },
            json!({"daily":daily,"monthly":monthly,"reliable_since":reliable_since}),
            now_ms,
        )?;
        let gate = Gate {
            configured: limits.daily_microusd.is_some() || limits.monthly_microusd.is_some(),
            daily_reset: daily.reached.then_some(daily.resets_at),
            monthly_reset: monthly.reached.then_some(monthly.resets_at),
            draining,
        };
        tx.commit()?;
        Ok(Status {
            limits,
            tax_percent: rates.tax_percent,
            daily,
            monthly,
            reliable_since,
            blocked,
            draining,
            gate,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{tests::TestDir, worker::SlotRecord};

    fn at(value: &str) -> Timestamp {
        value.parse().unwrap()
    }

    fn gpu(store: &Store, start: Timestamp, end: Option<Timestamp>, quote: i64) {
        store
            .0
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO cost_worker(id,quote,disk_gib,gpu_start,gpu_end) VALUES (?,?,1,?,?)",
                params![
                    uuid::Uuid::new_v4().to_string(),
                    quote,
                    start.as_millisecond(),
                    end.map(|ts| ts.as_millisecond())
                ],
            )
            .unwrap();
    }

    #[test]
    fn clips_idle_gpu_spend_at_utc_day_and_month_boundaries_and_blocks_at_equality() {
        let dir = TestDir::new();
        let store = Store::open(&dir.0.join("budget.sqlite")).unwrap();
        gpu(&store, at("2026-10-31T23:00:00Z"), None, 2_000_000);
        gpu(
            &store,
            at("2026-11-01T22:00:00Z"),
            Some(at("2026-11-01T23:00:00Z")),
            1_000_000,
        );

        let status = store
            .evaluate_budget(
                at("2026-11-02T00:30:00Z"),
                Some(Limits {
                    daily_microusd: Some(1_000_000),
                    monthly_microusd: Some(50_000_000),
                }),
            )
            .unwrap();

        assert_eq!(status.daily.estimate_microusd, 1_000_000.0);
        assert_eq!(status.monthly.estimate_microusd, 50_000_000.0);
        assert_eq!(status.gate.daily_reset, Some(at("2026-11-03T00:00:00Z")));
        assert_eq!(status.gate.monthly_reset, Some(at("2026-12-01T00:00:00Z")));
        let status = store
            .evaluate_budget(at("2026-11-03T00:00:00Z"), None)
            .unwrap();
        assert!(!status.daily.reached);
        assert!(status.monthly.reached);
    }

    #[test]
    fn saving_fractional_tax_recalculates_both_periods_and_fires_exact_thresholds() {
        let dir = TestDir::new();
        let store = Store::open(&dir.0.join("tax.sqlite")).unwrap();
        let start = at("2026-11-02T00:00:00Z");
        let month = at("2026-11-01T00:00:00Z");
        let now = at("2026-11-02T01:00:00Z");
        gpu(&store, start, Some(now), 800_000);
        store
            .evaluate_budget(
                now,
                Some(Limits {
                    daily_microusd: Some(1_225_000),
                    monthly_microusd: Some(980_000),
                }),
            )
            .unwrap();
        let mut rates = Rates::default();
        rates.tax_percent = Some(0.0);
        let zero = store.save_cost_rates(now, rates).unwrap();
        assert_eq!(zero.tax_percent, Some(0.0));
        assert_eq!(zero.daily.estimate_microusd, 800_000.0);
        rates.tax_percent = Some(22.5);
        let taxed = store.save_cost_rates(now, rates).unwrap();
        assert_eq!(taxed.daily.estimate_microusd, 980_000.0);
        assert!(taxed.monthly.reached);
        assert!(taxed.blocked);
        assert!(!taxed.daily.reached);
        for (window, start, phase) in [("daily", start, "warning"), ("monthly", month, "reached")] {
            let count: i64 = store
                .0
                .lock()
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM webhook_once WHERE key=?",
                    [format!("budget:{window}:{start}:{phase}")],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1);
        }
        let unset = store.save_cost_rates(now, Rates::default()).unwrap();
        assert_eq!(unset.tax_percent, None);
        assert_eq!(unset.monthly.estimate_microusd, 800_000.0);
        assert!(!unset.blocked);
    }

    #[test]
    fn rollover_and_restart_hold_shutdown_until_the_cleanup_lease_is_gone() {
        let dir = TestDir::new();
        let path = dir.0.join("budget.sqlite");
        let store = Store::open(&path).unwrap();
        gpu(
            &store,
            at("2026-11-30T23:00:00Z"),
            Some(at("2026-12-01T00:00:00Z")),
            1_000_000,
        );
        let slot = SlotRecord {
            id: uuid::Uuid::new_v4(),
            project: "fixture".into(),
            staging: false,
        };
        store.put("slot", &slot).unwrap();
        let previous = at("2026-11-30T23:59:59Z");
        let next = at("2026-12-01T00:01:00Z");
        let limits = Limits {
            daily_microusd: Some(500_000),
            monthly_microusd: None,
        };
        assert!(
            store
                .evaluate_budget(previous, Some(limits))
                .unwrap()
                .draining
        );
        store.enqueue_worker_cleanup(&slot, "slot").unwrap();
        drop(store);

        let store = Store::open(&path).unwrap();
        let status = store.evaluate_budget(next, None).unwrap();
        assert!(!status.daily.reached);
        assert!(status.blocked && status.draining);
        store.cleanup_vm_gone(slot.id).unwrap();
        assert!(store.evaluate_budget(next, None).unwrap().blocked);
        store.finish_spot_worker(slot.id).unwrap();
        assert!(!store.evaluate_budget(next, None).unwrap().blocked);
    }
}
