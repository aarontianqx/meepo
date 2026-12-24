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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    pub base: String,
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}
