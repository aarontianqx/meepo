//! Pure rules of schedules: validation, the next fire and what is due now.

use meepo_core::{
    DomainError, SCHEDULE_STALE_MS, Schedule, ScheduleAction, ScheduleStatus, ScheduleTiming,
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
        ScheduleAction::ResumeSession { session_id, prompt } => {
            check("prompt", &prompt)?;
            Ok(ScheduleAction::ResumeSession { session_id, prompt })
        }
    }
}

/// When an active schedule fires next, jitter included; `None` when it is not active.
pub fn next_fire_at(schedule: &Schedule) -> Option<i64> {
    if schedule.status != ScheduleStatus::Active {
        return None;
    }
    match &schedule.timing {
        ScheduleTiming::At { at } => Some(*at),
        ScheduleTiming::Cron {
            expression,
            timezone,
        } => CronExpr::parse(expression).ok()?.next_fire(
            &schedule.id,
            schedule.last_fired_at.unwrap_or(schedule.created_at),
            timezone.as_deref().unwrap_or("UTC"),
        ),
    }
}

/// The fire the schedule owes at `now`, if any. Fires missed during an outage collapse into one.
pub fn due_fire(schedule: &Schedule, now: i64) -> Option<Fire> {
    if schedule.status != ScheduleStatus::Active {
        return None;
    }
    let fire = |coalesced_count, stale| Fire {
        schedule_id: schedule.id.clone(),
        expected_last_fired_at: schedule.last_fired_at,
        fired_at: now,
        coalesced_count,
        stale,
        status_after: if stale {
            ScheduleStatus::Done
        } else {
            ScheduleStatus::Active
        },
    };
    match &schedule.timing {
        ScheduleTiming::At { at } => (now >= *at).then(|| Fire {
            status_after: ScheduleStatus::Done,
            ..fire(1, false)
        }),
        ScheduleTiming::Cron {
            expression,
            timezone,
        } => {
            let missed = CronExpr::parse(expression).ok()?.missed_fires(
                &schedule.id,
                schedule.last_fired_at.unwrap_or(schedule.created_at),
                timezone.as_deref().unwrap_or("UTC"),
                now,
            );
            if missed == 0 {
                return None;
            }
            let stale = matches!(schedule.action, ScheduleAction::ResumeSession { .. })
                && now - schedule.created_at > SCHEDULE_STALE_MS;
            Some(fire(missed, stale))
        }
    }
}

/// The turn a `resume_session` fire queues.
pub fn schedule_fire_text(
    schedule_id: &str,
    coalesced_count: u32,
    stale: bool,
    prompt: &str,
) -> String {
    format!(
        "<schedule-fire scheduleId=\"{schedule_id}\" coalescedCount=\"{coalesced_count}\" \
         stale=\"{stale}\">\n{prompt}\n</schedule-fire>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400_000;

    fn schedule(timing: ScheduleTiming, action: ScheduleAction, created_at: i64) -> Schedule {
        Schedule {
            id: "sch_1".to_owned(),
            space_id: "sp".to_owned(),
            timing,
            action,
            status: ScheduleStatus::Active,
            created_by_user_id: "u".to_owned(),
            created_at,
            last_fired_at: None,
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
                fire.stale,
                fire.status_after,
                fire.fired_at
            ),
            (1, false, ScheduleStatus::Done, 9_000)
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
    fn a_recurring_wake_up_past_seven_days_fires_a_last_stale_time() {
        let s = schedule(hourly(), wake_action(), 0);
        let fire = due_fire(&s, 7 * DAY + 3_600_000 * 2).unwrap();
        assert!(fire.stale);
        assert_eq!(fire.status_after, ScheduleStatus::Done);
        // A recurring ticket schedule never goes stale.
        let ticket = schedule(hourly(), ticket_action(), 0);
        let fire = due_fire(&ticket, 8 * DAY).unwrap();
        assert!(!fire.stale);
        assert_eq!(fire.status_after, ScheduleStatus::Active);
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
            schedule_fire_text("sch_1", 3, false, "check"),
            "<schedule-fire scheduleId=\"sch_1\" coalescedCount=\"3\" stale=\"false\">\ncheck\n</schedule-fire>"
        );
    }
}
