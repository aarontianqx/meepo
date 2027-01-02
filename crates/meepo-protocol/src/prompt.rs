//! Current server instructions and the session's stable identity.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Params of `prompt.prepare`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PrepareParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PrepareResult {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memories: Vec<MemoryReference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<ChatWindow>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub conditional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    pub base: String,
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// Session delivery metadata. An individual message carries its own reply target.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatWindow {
    pub chat_id: String,
    pub thread_id: Option<String>,
    pub anchor_message_id: Option<String>,
    pub chat_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemoryReference {
    pub path: String,
    pub task: bool,
    pub value: MemoryValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MemoryValue {
    Ready { revision: u64, content: String },
    TooLarge { revision: u64 },
    Missing,
    Unavailable,
    Omitted,
}
