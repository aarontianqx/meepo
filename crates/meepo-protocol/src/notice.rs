//! Run controls and session lifecycle messages.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Stop a run. Best effort; the server also fences the run, so a lost abort only delays it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RunAbortParams {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Check for mergeable steering without delivering or reserving a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct InputPendingParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
}

/// Idempotent pull before a model request or a final answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TakeInputParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub batch_id: String,
    pub finishing: bool,
}

/// Release transient session resources. Run cancellation is separately fenced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SessionCloseParams {
    pub session_id: String,
}
