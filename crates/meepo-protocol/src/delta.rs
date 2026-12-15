//! Lossy streaming deltas.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One streamed fragment. Never acknowledged, never replayed; the canonical event that follows is
/// the truth, so losing a delta only affects the live view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunDelta {
    pub run_id: String,
    #[serde(flatten)]
    pub channel: DeltaChannel,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "channel",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum DeltaChannel {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    Tool {
        tool_call_id: String,
        partial: Value,
    },
}
