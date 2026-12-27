//! Cron timing: 5-field expressions in an IANA timezone, and the count of
//! fires a schedule missed while the server was away.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use meepo_core::DomainError;

/// Missed fires are counted up to this many, so a long outage cannot stall a tick.
const MAX_COALESCED: u32 = 10_000;

/// Days searched for the next match; the rarest valid expression (`0 0 29 2 *`) recurs within
/// eight years.
const SEARCH_DAYS: u32 = 3_000;

/// A parsed 5-field cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    /// Bit 0 is Sunday.
    weekdays: u64,
    any_day: bool,
    any_weekday: bool,
}

impl CronExpr {
    /// Parses `minute hour day-of-month month day-of-week`: `*`, lists, ranges, steps, month
    /// and weekday names, `7` as Sunday. Anything else is a validation error.
    pub fn parse(expression: &str) -> Result<CronExpr, DomainError> {
        let fields: Vec<&str> = expression.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(DomainError::Validation(format!(
                "a cron expression has exactly 5 fields: {expression:?}"
            )));
        }
        let invalid = |what: &str| {
            DomainError::Validation(format!("invalid cron expression {expression:?}: {what}"))
        };
        let minutes = field(fields[0], 0, 59, &[]).map_err(|e| invalid(&e))?;
        let hours = field(fields[1], 0, 23, &[]).map_err(|e| invalid(&e))?;
        let days = field(fields[2], 1, 31, &[]).map_err(|e| invalid(&e))?;
        let months = field(fields[3], 1, 12, &MONTHS).map_err(|e| invalid(&e))?;
        let mut weekdays = field(fields[4], 0, 7, &WEEKDAYS).map_err(|e| invalid(&e))?;
        if weekdays & (1 << 7) != 0 {
            weekdays = (weekdays | 1) & !(1 << 7);
        }
        let is_any = |text: &str| text == "*" || text == "?";
        Ok(CronExpr {
            minutes,
            hours,
            days,
            months,
            weekdays,
            any_day: is_any(fields[2]),
            any_weekday: is_any(fields[4]),
        })
    }

    /// The first fire strictly after `after_ms` (Unix milliseconds) in `timezone`; `None` when
    /// nothing matches within the search window. A local time that does not exist (a clock jump
    /// forward) fires at the shifted instant, and one that occurs twice fires once.
    pub fn next_after(&self, after_ms: i64, timezone: &str) -> Option<i64> {
        let zone = TimeZone::get(timezone).ok()?;
        let after = Timestamp::from_millisecond(after_ms).ok()?;
        let local = zone.to_datetime(after);
        let first = local.date().at(local.hour(), local.minute(), 0, 0);
        let start = first.checked_add(jiff::Span::new().minutes(1)).ok()?;
        let mut date = start.date();
        for _ in 0..SEARCH_DAYS {
            if self.matches_day(date) {
                for hour in bits(self.hours) {
                    for minute in bits(self.minutes) {
                        let candidate = date.at(hour, minute, 0, 0);
                        if candidate < start {
                            continue;
                        }
                        let Ok(instant) = zone.to_ambiguous_timestamp(candidate).compatible()
                        else {
                            continue;
                        };
                        if instant > after {
                            return Some(instant.as_millisecond());
                        }
                    }
                }
            }
            date = date.tomorrow().ok()?;
        }
        None
    }

    fn matches_day(&self, date: Date) -> bool {
        if self.months & (1 << date.month()) == 0 {
            return false;
        }
        let day = self.days & (1 << date.day()) != 0;
        let weekday = self.weekdays & (1 << date.weekday().to_sunday_zero_offset()) != 0;
        // Like Vixie cron: when both are restricted a match of either counts.
        match (self.any_day, self.any_weekday) {
            (false, false) => day || weekday,
            (false, true) => day,
            (true, false) => weekday,
            (true, true) => true,
        }
    }

    /// Count missed slots and return the last represented one. Bound recovery work.
    pub fn due(&self, base: i64, timezone: &str, now: i64) -> (u32, i64) {
        let mut last = base;
        let mut count = 0;
        while count < MAX_COALESCED {
            let Some(next) = self.next_after(last, timezone).filter(|t| *t <= now) else {
                break;
            };
            last = next;
            count += 1;
        }
        (count, last)
    }
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// The values a field selects as a bit set; `names` maps `min`, `min + 1`, ... to a name.
fn field(text: &str, min: u32, max: u32, names: &[&str]) -> Result<u64, String> {
    let mut set = 0u64;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step: u32 = step
                    .parse()
                    .ok()
                    .filter(|step| *step > 0)
                    .ok_or_else(|| format!("bad step in {part:?}"))?;
                (range, Some(step))
            }
            None => (part, None),
        };
        let value = |token: &str| -> Result<u32, String> {
            let numeric = token.parse::<u32>().ok().or_else(|| {
                let lower = token.to_ascii_lowercase();
                names
                    .iter()
                    .position(|name| *name == lower)
                    .map(|index| index as u32 + min)
            });
            numeric
                .filter(|v| (min..=max).contains(v))
                .ok_or_else(|| format!("{token:?} is not in {min}-{max}"))
        };
        let (from, to) = match range {
            "*" | "?" => (min, if max == 7 { 6 } else { max }),
            _ => match range.split_once('-') {
                Some((from, to)) => (value(from)?, value(to)?),
                None => {
                    let from = value(range)?;
                    (from, if step.is_some() { max } else { from })
                }
            },
        };
        if from > to {
            return Err(format!("{part:?} is a backwards range"));
        }
        let mut current = from;
        while current <= to {
            set |= 1 << current;
            current += step.unwrap_or(1);
        }
    }
    Ok(set)
}

fn bits(set: u64) -> impl Iterator<Item = i8> {
    (0..64i8).filter(move |bit| set & (1u64 << bit) != 0)
}

#[cfg(test)]
mod tests {
    use jiff::civil::DateTime;
    use meepo_core::format_time;

    use super::*;

    /// Whether a civil datetime exists as written in the zone.
    fn exists(zone: &TimeZone, datetime: DateTime) -> bool {
        zone.to_ambiguous_timestamp(datetime).unambiguous().is_ok()
    }

    fn at(iso: &str) -> i64 {
        iso.parse::<Timestamp>()
            .map(Timestamp::as_millisecond)
            .unwrap_or_default()
    }

    fn next(expression: &str, after: &str, zone: &str) -> String {
        let expr = CronExpr::parse(expression).unwrap();
        let ms = expr.next_after(at(after), zone).unwrap();
        format_time(ms, zone)
    }

    #[test]
    fn a_daily_expression_fires_at_the_next_local_time() {
        assert_eq!(
            next("30 9 * * *", "2026-12-12T00:00:00Z", "Asia/Shanghai"),
            "2026-12-12T09:30:00+08:00"
        );
        // Strictly after: the instant itself does not count.
        assert_eq!(
            next("30 9 * * *", "2026-12-12T01:30:00Z", "Asia/Shanghai"),
            "2026-12-13T09:30:00+08:00"
        );
    }

    #[test]
    fn lists_ranges_steps_and_names_combine() {
        assert_eq!(
            next("*/20 8-9 * * mon-fri", "2026-12-12T00:00:00Z", "UTC"),
            "2026-12-14T08:00:00+00:00"
        );
        assert_eq!(
            next("0,30 12 1 jan *", "2026-12-12T00:00:00Z", "UTC"),
            "2027-01-01T12:00:00+00:00"
        );
        // 7 is Sunday, like 0.
        assert_eq!(
            next("0 0 * * 7", "2026-12-12T00:00:00Z", "UTC"),
            next("0 0 * * 0", "2026-12-12T00:00:00Z", "UTC")
        );
    }

    #[test]
    fn day_of_month_and_weekday_match_when_either_does() {
        // The 13th or any Sunday: 2026-12-13 is both a Sunday and the 13th; the 14th is neither.
        let expr = CronExpr::parse("0 0 13 * 0").unwrap();
        let first = expr.next_after(at("2026-12-12T00:00:00Z"), "UTC").unwrap();
        assert_eq!(format_time(first, "UTC"), "2026-12-13T00:00:00+00:00");
        let second = expr.next_after(first, "UTC").unwrap();
        assert_eq!(format_time(second, "UTC"), "2026-12-20T00:00:00+00:00");
    }

    #[test]
    fn a_leap_day_is_found_years_ahead() {
        assert_eq!(
            next("0 0 29 2 *", "2026-12-12T00:00:00Z", "UTC"),
            "2028-02-29T00:00:00+00:00"
        );
    }

    #[test]
    fn a_time_skipped_by_a_clock_jump_fires_at_the_shifted_instant() {
        let zone = TimeZone::get("America/New_York").unwrap();
        let gap = jiff::civil::date(2026, 3, 8).at(2, 30, 0, 0);
        assert!(!exists(&zone, gap));
        assert_eq!(
            next("30 2 * * *", "2026-03-08T00:00:00Z", "America/New_York"),
            "2026-03-08T03:30:00-04:00"
        );
    }

    #[test]
    fn a_time_that_occurs_twice_fires_once() {
        // 2026-11-01 01:30 happens at 05:30Z (EDT) and 06:30Z (EST).
        let expr = CronExpr::parse("30 1 * * *").unwrap();
        let first = expr
            .next_after(at("2026-11-01T00:00:00Z"), "America/New_York")
            .unwrap();
        assert_eq!(first, at("2026-11-01T05:30:00Z"));
        let second = expr.next_after(first, "America/New_York").unwrap();
        assert_eq!(
            format_time(second, "America/New_York"),
            "2026-11-02T01:30:00-05:00"
        );
    }

    #[test]
    fn malformed_expressions_are_rejected() {
        for bad in [
            "* * * *",
            "* * * * * *",
            "61 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "*/0 * * * *",
            "5-1 * * * *",
            "L * * * *",
            "@daily",
        ] {
            assert!(CronExpr::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn calendar_slots_have_no_offset() {
        let expr = CronExpr::parse("0 10 * * *").unwrap();
        let base = at("2026-12-12T00:00:00Z");
        let ten = at("2026-12-12T02:00:00Z");
        assert_eq!(expr.next_after(base, "Asia/Shanghai"), Some(ten));
        assert_eq!(expr.due(base, "Asia/Shanghai", ten - 1).0, 0);
        assert_eq!(expr.due(base, "Asia/Shanghai", ten), (1, ten));
    }
}
