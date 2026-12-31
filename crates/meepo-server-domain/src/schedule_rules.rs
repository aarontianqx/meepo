//! Pure rules of schedules: validation, the next fire and what is due now.

use meepo_core::{
    DomainError, Schedule, ScheduleAction, SchedulePolicy, ScheduleStatus, ScheduleTiming,
    validate_timezone,
};

use crate::cron::CronExpr;
use crate::ports::Fire;
use crate::rules::normalize_tags;

const TEXT_CHARS: usize = 32_000;

/// Checks a timing and fills in a cron timezone from the space's.
pub fn normalize_timing(
    timing: ScheduleTiming,
    space_timezone: &str,
) -> Result<ScheduleTiming, DomainError> {
    match timing {
        ScheduleTiming::At { at } => Ok(ScheduleTiming::At { at }),
        ScheduleTiming::Interval { seconds } if seconds >= 60 => Ok(timing),
        ScheduleTiming::Interval { .. } => Err(DomainError::Validation(
            "interval must be at least 60 seconds".into(),
        )),
        ScheduleTiming::Cron {
            expression,
            timezone,
        } => {
            CronExpr::parse(&expression)?;
            let timezone = timezone.unwrap_or_else(|| space_timezone.to_owned());
            validate_timezone(&timezone)?;
            Ok(ScheduleTiming::Cron {
                expression: expression.split_whitespace().collect::<Vec<_>>().join(" "),
                timezone: Some(timezone),
            })
        }
    }
}

/// Checks an action's text and tags.
pub fn normalize_action(action: ScheduleAction) -> Result<ScheduleAction, DomainError> {
    let check = |what: &str, text: &str| {
        if text.trim().is_empty() {
            return Err(DomainError::Validation(format!(
                "a schedule {what} must not be empty"
            )));
        }
        if text.chars().count() > TEXT_CHARS {
            return Err(DomainError::Validation(format!(
                "a schedule {what} is at most {TEXT_CHARS} characters"
            )));
        }
        Ok(())
    };
    match action {
        ScheduleAction::CreateTicket {
            objective,
            context_summary,
            required_tags,
            origin_session_id,
        } => {
            check("objective", &objective)?;
            if context_summary
                .as_deref()
                .is_some_and(|text| text.chars().count() > TEXT_CHARS)
            {
                return Err(DomainError::Validation(format!(
                    "a schedule context summary is at most {TEXT_CHARS} characters"
                )));
            }
            Ok(ScheduleAction::CreateTicket {
                objective,
                context_summary: context_summary.filter(|text| !text.trim().is_empty()),
                required_tags: required_tags.as_deref().map(normalize_tags).transpose()?,
                origin_session_id,
            })
        }
        ScheduleAction::ResumeWindow { window_id, prompt } => {
            check("prompt", &prompt)?;
            Ok(ScheduleAction::ResumeWindow { window_id, prompt })
        }
        ScheduleAction::ResumeSession { session_id, prompt } => {
            check("prompt", &prompt)?;
            Ok(ScheduleAction::ResumeSession { session_id, prompt })
        }
    }
}

pub fn validate_policy(
    policy: SchedulePolicy,
    timing: &ScheduleTiming,
    count: u32,
    now: i64,
) -> Result<(), DomainError> {
    if matches!(timing, ScheduleTiming::At { at } if *at <= now) {
        return Err(DomainError::Validation("Choose a future time".into()));
    }
    if policy.max_fires.is_some_and(|n| n <= count) || policy.end_at.is_some_and(|t| t <= now) {
        return Err(DomainError::Validation(
            "endAt must be in the future and maxFires must exceed the number already fired".into(),
        ));
    }
    if matches!(timing, ScheduleTiming::At { .. })
        && (policy
            .max_fires
            .is_some_and(|n| n != count.saturating_add(1))
            || policy.end_at.is_some())
    {
        return Err(DomainError::Validation(
            "A one-shot allows one more trigger and no endAt".into(),
        ));
    }
    if !matches!(timing, ScheduleTiming::At { .. })
        && next_slot(timing, now).is_none_or(|t| policy.end_at.is_some_and(|end| t > end))
    {
        return Err(DomainError::Validation(
            "no matching slot within the schedule lifetime".into(),
        ));
    }
    Ok(())
}

fn next_slot(timing: &ScheduleTiming, cursor: i64) -> Option<i64> {
    match timing {
        ScheduleTiming::At { at } => Some(*at),
        ScheduleTiming::Interval { seconds } => cursor.checked_add(i64::from(*seconds) * 1000),
        ScheduleTiming::Cron {
            expression,
            timezone,
        } => CronExpr::parse(expression)
            .ok()?
            .next_after(cursor, timezone.as_deref().unwrap_or("UTC")),
    }
}

pub fn next_fire_at(s: &Schedule) -> Option<i64> {
    if s.status != ScheduleStatus::Active {
        return None;
    }
    next_slot(&s.timing, s.cursor).filter(|t| s.policy.end_at.is_none_or(|end| *t <= end))
}

pub fn due_fire(s: &Schedule, now: i64) -> Option<Fire> {
    let next = next_fire_at(s)?;
    if next > now {
        return None;
    }
    let until = s.policy.end_at.map_or(now, |end| end.min(now));
    let (count, scheduled_at, cursor) = match &s.timing {
        ScheduleTiming::At { .. } => (1, next, next),
        ScheduleTiming::Interval { seconds } => {
            let period = i64::from(*seconds) * 1000;
            let n = (until - next) / period;
            let last = next + n * period;
            ((n + 1).min(10_000) as u32, last, last)
        }
        ScheduleTiming::Cron {
            expression,
            timezone,
        } => {
            let (n, last) = CronExpr::parse(expression).ok()?.due(
                s.cursor,
                timezone.as_deref().unwrap_or("UTC"),
                until,
            );
            (n, last, until)
        }
    };
    let done = matches!(s.timing, ScheduleTiming::At { .. })
        || s.policy
            .max_fires
            .is_some_and(|n| s.fire_count.saturating_add(1) >= n)
        || s.policy
            .end_at
            .is_some_and(|end| next_slot(&s.timing, cursor).is_none_or(|t| t > end));
    Some(Fire {
        schedule_id: s.id.clone(),
        expected_last_fired_at: s.last_fired_at,
        revision: s.revision,
        fired_at: now,
        scheduled_at,
        cursor,
        coalesced_count: count,
        status_after: if done {
            ScheduleStatus::Done
        } else {
            ScheduleStatus::Active
        },
    })
}

pub fn schedule_fire_text(schedule_id: &str, coalesced_count: u32, prompt: &str) -> String {
    format!(
        "<schedule-fire scheduleId=\"{schedule_id}\" coalescedCount=\"{coalesced_count}\">\n{prompt}\n</schedule-fire>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400_000;

    fn schedule(timing: ScheduleTiming, action: ScheduleAction, created_at: i64) -> Schedule {
        Schedule {
            team: false,
            transferred_by: None,
            transferred_at: None,
            report_to: None,
            id: "sch_1".to_owned(),
            space_id: "sp".to_owned(),
            timing,
            action,
            status: ScheduleStatus::Active,
            created_by_user_id: "u".to_owned(),
            created_at,
            last_fired_at: None,
            policy: Default::default(),
            revision: 0,
            owner_session_id: None,
            fire_count: 0,
            cursor: created_at,
            last_outcome: None,
            last_scheduled_at: None,
        }
    }

    fn ticket_action() -> ScheduleAction {
        ScheduleAction::CreateTicket {
            objective: "audit".to_owned(),
            context_summary: None,
            required_tags: None,
            origin_session_id: None,
        }
    }

    fn wake_action() -> ScheduleAction {
        ScheduleAction::ResumeSession {
            session_id: "ses".to_owned(),
            prompt: "check".to_owned(),
        }
    }

    fn hourly() -> ScheduleTiming {
        ScheduleTiming::Cron {
            expression: "0 * * * *".to_owned(),
            timezone: Some("UTC".to_owned()),
        }
    }

    #[test]
    fn a_one_shot_fires_once_when_due_and_is_done() {
        let s = schedule(ScheduleTiming::At { at: 5_000 }, ticket_action(), 0);
        assert_eq!(due_fire(&s, 4_999), None);
        let fire = due_fire(&s, 9_000).unwrap();
        assert_eq!(
            (
                fire.coalesced_count,
                fire.scheduled_at,
                fire.status_after,
                fire.fired_at
            ),
            (1, 5000, ScheduleStatus::Done, 9_000)
        );
        assert_eq!(next_fire_at(&s), Some(5_000));
    }

    #[test]
    fn missed_cron_fires_collapse_into_one_with_their_count() {
        let s = schedule(hourly(), ticket_action(), 0);
        let fire = due_fire(&s, 5 * 3_600_000 + 1).unwrap();
        assert!(fire.coalesced_count >= 4 && fire.coalesced_count <= 5);
        assert_eq!(fire.status_after, ScheduleStatus::Active);
        assert_eq!(due_fire(&s, 1), None);
    }

    #[test]
    fn one_shot_limits_can_only_restate_the_single_remaining_fire() {
        let timing = ScheduleTiming::At { at: 1_000 };
        let policy = |n| SchedulePolicy {
            max_fires: Some(n),
            ..Default::default()
        };
        assert!(validate_policy(policy(1), &timing, 0, 0).is_ok());
        assert!(validate_policy(policy(2), &timing, 0, 0).is_err());
        assert!(validate_policy(policy(4), &timing, 3, 0).is_ok());
    }

    #[test]
    fn long_running_wakeups_follow_explicit_limits_only() {
        let mut s = schedule(hourly(), wake_action(), 0);
        assert_eq!(
            due_fire(&s, 16 * DAY).unwrap().status_after,
            ScheduleStatus::Active
        );
        s.policy.end_at = Some(16 * DAY);
        assert_eq!(
            due_fire(&s, 16 * DAY).unwrap().status_after,
            ScheduleStatus::Done
        );
        s.timing = ScheduleTiming::Interval { seconds: 90 };
        let f = due_fire(&s, 191_000).unwrap();
        assert_eq!((f.coalesced_count, f.cursor), (2, 180_000));
        s.policy.max_fires = Some(1);
        assert_eq!(
            due_fire(&s, 191_000).unwrap().status_after,
            ScheduleStatus::Done
        );
    }

    #[test]
    fn the_fire_remembers_the_cursor_it_was_computed_from() {
        let mut s = schedule(hourly(), ticket_action(), 0);
        s.last_fired_at = Some(3_600_000 * 3);
        let fire = due_fire(&s, 3_600_000 * 5 + 1).unwrap();
        assert_eq!(fire.expected_last_fired_at, Some(3_600_000 * 3));
    }

    #[test]
    fn an_inactive_schedule_neither_fires_nor_has_a_next_time() {
        let mut s = schedule(ScheduleTiming::At { at: 1 }, ticket_action(), 0);
        s.status = ScheduleStatus::Deleted;
        assert_eq!(due_fire(&s, 100), None);
        assert_eq!(next_fire_at(&s), None);
    }

    #[test]
    fn a_cron_timezone_defaults_to_the_spaces_and_is_checked() {
        let timing = ScheduleTiming::Cron {
            expression: " 0   9 * * * ".to_owned(),
            timezone: None,
        };
        assert_eq!(
            normalize_timing(timing, "Asia/Shanghai").unwrap(),
            ScheduleTiming::Cron {
                expression: "0 9 * * *".to_owned(),
                timezone: Some("Asia/Shanghai".to_owned()),
            }
        );
        let bad_zone = ScheduleTiming::Cron {
            expression: "0 9 * * *".to_owned(),
            timezone: Some("Mars/Base".to_owned()),
        };
        assert!(normalize_timing(bad_zone, "UTC").is_err());
        let bad_expr = ScheduleTiming::Cron {
            expression: "nope".to_owned(),
            timezone: None,
        };
        assert!(normalize_timing(bad_expr, "UTC").is_err());
    }

    #[test]
    fn blank_actions_are_rejected() {
        let blank = ScheduleAction::ResumeSession {
            session_id: "s".to_owned(),
            prompt: "  ".to_owned(),
        };
        assert!(normalize_action(blank).is_err());
        let blank = ScheduleAction::CreateTicket {
            objective: String::new(),
            context_summary: None,
            required_tags: None,
            origin_session_id: None,
        };
        assert!(normalize_action(blank).is_err());
    }

    #[test]
    fn the_wake_up_text_carries_its_provenance() {
        assert_eq!(
            schedule_fire_text("sch_1", 3, "check"),
            "<schedule-fire scheduleId=\"sch_1\" coalescedCount=\"3\">\ncheck\n</schedule-fire>"
        );
    }
}
