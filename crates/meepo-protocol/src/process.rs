//! Scoped process metadata. Command lines, output and OS identifiers stay local.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "ProcessStatus")]
pub enum Status {
    Running,
    Stopping,
    Completed,
    Failed,
    TimedOut,
    Stopped,
}
impl Status {
    pub fn live(self) -> bool {
        matches!(self, Self::Running | Self::Stopping)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Process {
    pub process_id: String,
    pub run_id: String,
    pub space_id: String,
    pub session_id: Option<String>,
    pub workspace_epoch: u64,
    pub description: String,
    pub started_at: i64,
    pub deadline: i64,
    pub ended_at: Option<i64>,
    pub status: Status,
    pub exit_code: Option<i32>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "ProcessReport")]
pub struct Report {
    pub processes: Vec<Process>,
    pub notify: Vec<String>,
}
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "ProcessVerdict")]
pub struct Verdict {
    pub retire: Vec<String>,
    pub acknowledged: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "ProcessStop")]
pub struct Stop {
    pub process_id: String,
    pub run_id: String,
}
