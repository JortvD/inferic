use anyhow::{Context, Result, ensure};
use jiff::{
    Timestamp,
    civil::{Date, Time},
    tz::{TimeZone, db},
};
use serde::{Deserialize, Serialize};

pub(crate) const SETTING: &str = "warm_schedule";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScheduleSettings {
    enabled: bool,
    timezone: String,
    weekdays: Vec<u8>,
    start: String,
    end: String,
}

impl Default for ScheduleSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            timezone: "Europe/Amsterdam".into(),
            weekdays: vec![1, 2, 3, 4, 5],
            start: "08:00".into(),
            end: "18:00".into(),
        }
    }
}

pub(crate) struct Schedule {
    pub(crate) settings: ScheduleSettings,
    zone: TimeZone,
    start: Time,
    end: Time,
}

#[derive(Serialize)]
pub(crate) struct ScheduleStatus {
    pub(crate) active: bool,
    pub(crate) next_change_ms: Option<i64>,
}

impl ScheduleSettings {
    pub(crate) fn build(mut self) -> Result<Schedule> {
        ensure!(self.timezone.len() <= 128, "Enter a valid IANA timezone.");
        let zone = db()
            .get(&self.timezone)
            .context("Enter a valid IANA timezone.")?;
        ensure!(
            !self.weekdays.is_empty() && self.weekdays.iter().all(|day| (1..=7).contains(day)),
            "Select at least one valid weekday."
        );
        self.weekdays.sort_unstable();
        self.weekdays.dedup();
        let start = time(&self.start)?;
        let end = time(&self.end)?;
        ensure!(start != end, "Choose different start and end times.");
        Ok(Schedule {
            settings: self,
            zone,
            start,
            end,
        })
    }
}

fn time(input: &str) -> Result<Time> {
    ensure!(
        input.len() == 5
            && input.as_bytes()[2] == b':'
            && input
                .bytes()
                .enumerate()
                .all(|(index, ch)| index == 2 || ch.is_ascii_digit()),
        "Times must use HH:MM."
    );
    input.parse().context("Times must use HH:MM.")
}

impl Schedule {
    fn window(&self, date: Date) -> Option<(Timestamp, Timestamp)> {
        if !self
            .settings
            .weekdays
            .contains(&(date.weekday().to_monday_one_offset() as u8))
        {
            return None;
        }
        let end_date = if self.end < self.start {
            date.tomorrow().ok()?
        } else {
            date
        };
        // Use the earlier opening and later closing on a repeated hour.
        let opening = self
            .zone
            .to_ambiguous_timestamp(date.to_datetime(self.start));
        let closing = self
            .zone
            .to_ambiguous_timestamp(end_date.to_datetime(self.end));
        let start = if matches!(opening.offset(), jiff::tz::AmbiguousOffset::Fold { .. }) {
            opening.earlier().ok()?
        } else {
            opening.compatible().ok()?
        };
        let end = closing.later().ok()?;
        (start < end).then_some((start, end))
    }

    pub(crate) fn status(&self, now: Timestamp) -> ScheduleStatus {
        let mut status = ScheduleStatus {
            active: false,
            next_change_ms: None,
        };
        if !self.settings.enabled {
            return status;
        }
        let today = now.to_zoned(self.zone.clone()).date();
        let mut date = today.yesterday().unwrap_or(today);
        let mut next = None;
        for _ in 0..=8 {
            if let Some((start, end)) = self.window(date).filter(|(_, end)| *end > now) {
                // A timezone change can make consecutive overnight windows overlap.
                if start <= now || next.is_some_and(|close| start <= close) {
                    status.active = true;
                    next = Some(next.map_or(end, |close| end.max(close)));
                } else {
                    next.get_or_insert(start);
                    break;
                }
            }
            let Ok(tomorrow) = date.tomorrow() else { break };
            date = tomorrow;
        }
        status.next_change_ms = next.map(Timestamp::as_millisecond);
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekday_window_uses_local_time_across_spring_transition() {
        let schedule = ScheduleSettings {
            enabled: true,
            ..Default::default()
        }
        .build()
        .unwrap();
        let friday = schedule.status("2026-03-27T07:00:00Z".parse().unwrap());
        assert!(friday.active);
        let weekend = schedule.status("2026-03-27T17:00:00Z".parse().unwrap());
        assert!(!weekend.active);
        let monday: Timestamp = "2026-03-30T06:00:00Z".parse().unwrap();
        assert_eq!(weekend.next_change_ms, Some(monday.as_millisecond()));
        assert!(schedule.status(monday).active);
        assert!(
            !schedule
                .status("2026-03-30T16:00:00Z".parse().unwrap())
                .active
        );
    }

    #[test]
    fn overnight_window_belongs_to_the_day_on_which_it_opens() {
        let schedule = ScheduleSettings {
            enabled: true,
            weekdays: vec![5],
            start: "22:00".into(),
            end: "04:00".into(),
            ..Default::default()
        }
        .build()
        .unwrap();
        assert!(
            schedule
                .status("2026-04-04T01:59:59Z".parse().unwrap())
                .active
        );
        assert!(
            !schedule
                .status("2026-04-04T02:00:00Z".parse().unwrap())
                .active
        );
    }

    #[test]
    fn overlapping_overnight_windows_have_one_close_across_the_repeated_hour() {
        let schedule = ScheduleSettings {
            enabled: true,
            weekdays: vec![6, 7],
            start: "02:45".into(),
            end: "02:30".into(),
            ..Default::default()
        }
        .build()
        .unwrap();
        let close: Timestamp = "2026-10-26T01:30:00Z".parse().unwrap();
        for now in [
            "2026-10-25T00:30:00Z",
            "2026-10-25T00:45:00Z",
            "2026-10-25T01:30:00Z",
        ] {
            let status = schedule.status(now.parse().unwrap());
            assert!(status.active, "{now}");
            assert_eq!(status.next_change_ms, Some(close.as_millisecond()), "{now}");
        }
        assert!(!schedule.status(close).active);
    }
}
