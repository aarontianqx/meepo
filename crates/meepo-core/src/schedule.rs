//! Schedules: when work is produced.

use serde::{Deserialize, Serialize};

/// A recurring `resume_session` schedule fires one last time this long after its creation.
pub const SCHEDULE_STALE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// At most this many active `resume_session` schedules wake one session.
pub const MAX_SCHEDULES_PER_SESSION: usize = 50;

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTiming {
    /// Fires once, as soon as the clock reaches `at` (Unix milliseconds).
    At { at: i64 },
    /// Fires on a 5-field cron expression evaluated in `timezone`.
    Cron {
        expression: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
}

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ScheduleAction {
    /// Each fire creates a ticket.
    CreateTicket {
        objective: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        required_tags: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_session_id: Option<String>,
    },
    /// Each fire queues a turn in an existing session.
    ResumeSession { session_id: String, prompt: String },
}

#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleStatus {
    Active,
    /// A one-shot that fired, or a stale session wake-up.
    Done,
    Deleted,
}

impl ScheduleStatus {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            ScheduleStatus::Active => "active",
            ScheduleStatus::Done => "done",
            ScheduleStatus::Deleted => "deleted",
        }
    }

    pub fn parse(name: &str) -> Option<ScheduleStatus> {
        Some(match name {
            "active" => ScheduleStatus::Active,
            "done" => ScheduleStatus::Done,
            "deleted" => ScheduleStatus::Deleted,
            _ => return None,
        })
    }
}

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    pub id: String,
    pub space_id: String,
    pub timing: ScheduleTiming,
    pub action: ScheduleAction,
    pub status: ScheduleStatus,
    /// The creating user, or `agent` when a machine turn created it.
    pub created_by_user_id: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_at: Option<i64>,
}

/// A schedule with the instant it fires next, as the console lists it.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleItem {
    #[serde(flatten)]
    pub schedule: Schedule,
    /// Null once the schedule is not active.
    pub next_fire_at: Option<i64>,
}
