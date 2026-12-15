//! The application error taxonomy of the worker channel.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Why a request failed, as a closed set the receiver can branch on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorReason {
    Unauthorized,
    NotFound,
    Validation,
    Conflict,
    /// The caller no longer owns the run: wrong worker, stale epoch, expired lease, or terminal.
    Fenced,
    /// `events.append` skipped a sequence number; resend from `ackedThrough + 1`.
    SequenceGap,
    RateLimited,
    PayloadTooLarge,
    Unavailable,
}

impl ErrorReason {
    /// The JSON-RPC error code for this reason, in the application range.
    pub fn code(self) -> i32 {
        match self {
            ErrorReason::Unauthorized => -32001,
            ErrorReason::NotFound => -32002,
            ErrorReason::Validation => -32003,
            ErrorReason::Conflict => -32004,
            ErrorReason::Fenced => -32005,
            ErrorReason::SequenceGap => -32006,
            ErrorReason::RateLimited => -32007,
            ErrorReason::PayloadTooLarge => -32008,
            ErrorReason::Unavailable => -32009,
        }
    }
}

/// The structured part of a JSON-RPC error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ErrorData {
    pub reason: ErrorReason,
    /// Whether repeating the same request later can succeed.
    pub retryable: bool,
    /// Domain-specific details, e.g. `{"ackedThrough": 7}` for `sequence_gap`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}
