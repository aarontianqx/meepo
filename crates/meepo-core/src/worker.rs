//! Workers and the enrollment tokens that admit them.

use serde::{Deserialize, Serialize};

#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStatus {
    Online,
    /// Online with every slot taken.
    Busy,
    Offline,
}

/// A worker as the console shows it.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerNode {
    pub id: String,
    /// The spaces its live enrollment covers.
    pub space_ids: Vec<String>,
    pub hostname: String,
    pub tags: Vec<String>,
    pub max_slots: u32,
    pub active_slots: u32,
    pub cleanup_warnings: u32,
    pub extension_failures: std::collections::BTreeMap<String, String>,
    pub status: WorkerStatus,
    pub last_heartbeat_at: i64,
    pub version: String,
    pub server_version: String,
    pub maintenance: Maintenance,
}

/// An enrollment token without its secret; the plaintext is shown once, at issue time.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollmentRecord {
    pub id: String,
    pub space_ids: Vec<String>,
    pub issued_by_user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
}

/// Operational metadata only. Never include prompts or tool data here.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerTask {
    pub run_id: String,
    pub space_id: String,
    pub ticket: bool,
    pub since: i64,
    pub phase: WorkerPhase,
}

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerPhase {
    Dispatched,
    Running,
    Recovering,
}

#[derive(schemars::JsonSchema, Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Maintenance {
    pub processes: Vec<WorkerProcess>,
    pub owner: bool,
    pub admin: bool,
    pub owner_paused: bool,
    pub admin_paused: bool,
    pub paused_spaces: Vec<String>,
    pub idle_confirmed: bool,
    pub tasks: Vec<WorkerTask>,
}

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerProcess {
    pub process_id: String,
    pub run_id: String,
    pub space_id: String,
    pub session_id: Option<String>,
    pub description: Option<String>,
    pub started_at: i64,
    pub deadline: i64,
    pub ended_at: Option<i64>,
    pub status: String,
    pub exit_code: Option<i32>,
}
