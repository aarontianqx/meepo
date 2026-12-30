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

/// Incremental accounting stays on the Run even if the caller stops it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Model,
    Summary,
    SummaryRequest,
    /// A context check or prefix refresh without summarization.
    Context,
    Rebuild,
    Retry,
    Repeating,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PromptStats {
    pub system_bytes: u64,
    pub worker_bytes: u64,
    pub skill_count: u64,
    pub truncated: bool,
    pub reason: String,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Measurement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<PromptStats>,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub estimated: Option<u64>,
    pub window: Option<u64>,
    pub after: Option<u64>,
    pub degraded: bool,
    pub elapsed_ms: u64,
}

/// A child's explicit assessment is distinct from successful execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChildOutcome {
    Done,
    Partial,
    Blocked,
    #[default]
    Unknown,
}

/// Correlation and accounting only. Child contents stay on the Worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChildActivity {
    pub agent_id: String,
    pub execution_id: String,
    pub profile: String,
    pub instruction_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ChildOutcome>,
    pub state: String,
    pub queue_ms: u64,
    pub elapsed_ms: u64,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub args_digest: Option<String>,
    pub activity: Option<Activity>,
    pub measurement: Option<Measurement>,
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
    Subagent {
        progress: ChildActivity,
    },
    RunMetric {
        activity: Activity,
        measurement: Measurement,
    },
    ContextNote {
        content: String,
    },
    RunMerged {
        merged_into_run_id: String,
    },
    RunDropped {},
    RunCompleted {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        silent: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_ms: Option<u64>,
    /// Highest sequence now durable for the run; duplicates of lower ones are skipped silently.
    pub acked_through: u64,
}
