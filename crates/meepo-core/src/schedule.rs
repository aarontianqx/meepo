//! Schedules: when work is produced.

use serde::{Deserialize, Serialize};

/// Active and paused rules share one budget per managing session.
pub const MAX_SCHEDULES_PER_SESSION: usize = 50;

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTiming {
    /// Fires once, as soon as the clock reaches `at` (Unix milliseconds).
    At {
        at: i64,
    },
    Interval {
        seconds: u32,
    },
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
    /// Resolve the active conversation at fire time, across resets.
    ResumeWindow { window_id: String, prompt: String },
    /// Each fire queues a turn in an existing session.
    ResumeSession { session_id: String, prompt: String },
}

#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleStatus {
    Active,
    Paused,
    Done,
    Deleted,
}

impl ScheduleStatus {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            ScheduleStatus::Active => "active",
            ScheduleStatus::Paused => "paused",
            ScheduleStatus::Done => "done",
            ScheduleStatus::Deleted => "deleted",
        }
    }

    pub fn parse(name: &str) -> Option<ScheduleStatus> {
        Some(match name {
            "active" => ScheduleStatus::Active,
            "paused" => ScheduleStatus::Paused,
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
    pub policy: SchedulePolicy,
    pub team: bool,
    pub transferred_by: Option<String>,
    pub transferred_at: Option<i64>,
    pub report_to: Option<String>,
    pub owner_session_id: Option<String>,
    pub revision: u32,
    pub fire_count: u32,
    pub cursor: i64,
    pub last_scheduled_at: Option<i64>,
    pub last_outcome: Option<String>,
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

#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyPolicy {
    Wait,
    IfIdle,
    Coalesce,
}

#[derive(
    schemars::JsonSchema, Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Notification {
    #[default]
    Always,
    WhenNeeded,
}

#[derive(
    schemars::JsonSchema, Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct SchedulePolicy {
    pub busy_policy: Option<BusyPolicy>,
    pub notification: Notification,
    pub end_at: Option<i64>,
    pub max_fires: Option<u32>,
}

impl SchedulePolicy {
    pub fn busy(&self, timing: &ScheduleTiming) -> BusyPolicy {
        self.busy_policy
            .unwrap_or(if matches!(timing, ScheduleTiming::At { .. }) {
                BusyPolicy::Wait
            } else {
                BusyPolicy::Coalesce
            })
    }
}

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleChange {
    Pause,
    Resume,
    Update {
        timing: Option<ScheduleTiming>,
        instruction: Option<String>,
        policy: Option<SchedulePolicy>,
    },
}
