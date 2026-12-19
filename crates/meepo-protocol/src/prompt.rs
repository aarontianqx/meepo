//! The two-stage system prompt: `prompt.prepare` (the server's half, frozen per session) and
//! `prompt.record` (the worker reports what it rendered).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Params of `prompt.prepare`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PrepareParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
}

/// The directory of a space's memory entries as it stood when a session cold-started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct MemoryMap {
    /// Rendered directory lines.
    pub text: String,
    /// A digest of `text`, so an unchanged map renders identically on every cold start.
    pub version: String,
}

/// What the server contributes to a system prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PrepareResult {
    /// The identity and rules block, frozen for the life of the session.
    pub base: String,
    /// IANA timezone the session shows times in, frozen with `base`.
    pub timezone: String,
    /// Absent while the space has no memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_map: Option<MemoryMap>,
}

/// One tool of the catalog a prompt was rendered with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ToolSummary {
    pub name: String,
    pub description: String,
}

/// The prompt a worker rendered, kept for audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PromptSnapshot {
    pub base: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_map: Option<MemoryMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_memory_version: Option<String>,
    pub system_prompt: String,
    pub tools: Vec<ToolSummary>,
}

/// Params of `prompt.record`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RecordParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub snapshot: PromptSnapshot,
}
