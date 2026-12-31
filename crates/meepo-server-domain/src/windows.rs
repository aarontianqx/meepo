//! Stable conversation addresses. Links are navigation hints only.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    pub id: String,
    pub title: String,
    pub description: String,
    pub internal: bool,
    pub archived: bool,
    pub revision: i64,
    pub session_id: Option<String>,
    pub links: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowChange {
    Edit {
        title: String,
        description: String,
        links: Vec<String>,
    },
    Archive,
    Restore,
    Open,
    ResumeMail,
}

#[derive(Debug, Clone)]
pub struct Letter {
    pub target: String,
    pub message: String,
    pub delivery: Delivery,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    #[default]
    Steer,
    Wait,
    IfIdle,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Handover {
    pub revision: u32,
    pub summary: Option<String>,
    pub report_to: Option<String>,
}
