//! Server-to-worker notifications that carry no response.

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

/// Adds a user message to the run's turn at its next safe point: after the tool results of the
/// step in progress, before the next model request. Dropped when the run no longer holds the
/// epoch or its turn has ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RunSteerParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub text: String,
}

/// Abort the session's work and delete its local state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SessionCloseParams {
    pub session_id: String,
}
