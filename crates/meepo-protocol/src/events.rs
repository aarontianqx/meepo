//! Canonical run events and their durable submission through `events.append`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Token usage of one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// A durable record of what happened in a run. Streaming deltas are not events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum CanonicalEvent {
    /// The point of no return: before it a dispatch can be replayed safely.
    RunStarted {
        worker_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ticket_id: Option<String>,
    },
    AssistantText {
        content: String,
    },
    ToolCall {
        tool_call_id: String,
        tool_name: String,
        args: Value,
    },
    ToolResult {
        tool_call_id: String,
        result: Value,
        is_error: bool,
    },
    ContextNote {
        content: String,
    },
    RunMerged {
        merged_into_run_id: String,
    },
    RunDropped {},
    RunCompleted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result_summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
    },
    RunFailed {
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
}

impl CanonicalEvent {
    /// Whether no further event may follow this one.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            CanonicalEvent::RunCompleted { .. }
                | CanonicalEvent::RunFailed { .. }
                | CanonicalEvent::RunMerged { .. }
                | CanonicalEvent::RunDropped {}
        )
    }
}

/// An event with its per-run sequence number, starting at 1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SequencedEvent {
    pub seq: u64,
    pub event: CanonicalEvent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AppendParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub events: Vec<SequencedEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AppendResult {
    /// Highest sequence now durable for the run; duplicates of lower ones are skipped silently.
    pub acked_through: u64,
}
