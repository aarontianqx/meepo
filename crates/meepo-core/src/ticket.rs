//! Tickets: independent background tasks, each attempt a run in a fresh directory.

use serde::{Deserialize, Serialize};

/// A ticket is executed at most this many times.
pub const MAX_TICKET_ATTEMPTS: u32 = 3;

/// A pending ticket nobody claimed for this long fails as `unclaimed`.
pub const TICKET_UNCLAIMED_MS: i64 = 24 * 60 * 60 * 1000;

/// Where a ticket is in its life; the transitions are in `specs/features/ticket-pipeline.md`.
#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketStatus {
    Pending,
    /// Handed to a worker that has not started it.
    Claimed,
    Running,
    Completed,
    Failed,
    Cancelled,
    /// A lost attempt that may have had effects; an operator retries or abandons it.
    ManualReview,
}

impl TicketStatus {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            TicketStatus::Pending => "pending",
            TicketStatus::Claimed => "claimed",
            TicketStatus::Running => "running",
            TicketStatus::Completed => "completed",
            TicketStatus::Failed => "failed",
            TicketStatus::Cancelled => "cancelled",
            TicketStatus::ManualReview => "manual_review",
        }
    }

    pub fn parse(name: &str) -> Option<TicketStatus> {
        Some(match name {
            "pending" => TicketStatus::Pending,
            "claimed" => TicketStatus::Claimed,
            "running" => TicketStatus::Running,
            "completed" => TicketStatus::Completed,
            "failed" => TicketStatus::Failed,
            "cancelled" => TicketStatus::Cancelled,
            "manual_review" => TicketStatus::ManualReview,
            _ => return None,
        })
    }

    /// Whether no transition can follow.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TicketStatus::Completed | TicketStatus::Failed | TicketStatus::Cancelled
        )
    }
}

/// What a finished ticket reports.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketResult {
    pub summary: String,
}

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ticket {
    pub id: String,
    pub space_id: String,
    pub title: String,
    pub objective: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_summary: Option<String>,
    /// Tags a worker must carry; a space's own tags when the ticket sets none.
    pub required_tags: Vec<String>,
    /// The session the outcome is reported to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_session_id: Option<String>,
    /// Whether a lost attempt may be repeated without review.
    pub idempotent: bool,
    pub status: TicketStatus,
    /// Attempts handed out so far; `0` until the first claim.
    pub attempt: u32,
    /// Why the ticket ended: `cancelled`, `abandoned`, `unclaimed`, `max_attempts` or `error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<TicketResult>,
    /// Start of the latest pending interval; only a return to `pending` moves it.
    pub pending_since: i64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
}
