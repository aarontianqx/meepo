//! Thinking strength a reasoning model can be asked to use.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Thinking strength levels a reasoning model can be asked to use, weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    Low,
    High,
    Max,
}

/// Every [`ReasoningEffort`], weakest first.
pub const REASONING_EFFORTS: [ReasoningEffort; 3] = [
    ReasoningEffort::Low,
    ReasoningEffort::High,
    ReasoningEffort::Max,
];
