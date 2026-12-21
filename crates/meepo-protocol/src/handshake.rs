//! Connection setup and liveness: `worker.hello`, `run.reconcile`, `worker.ready`,
//! `worker.heartbeat`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Params of requests that take none.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

/// Protocol versions a worker can speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProtocolRange {
    pub min: u32,
    pub max: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WorkerOs {
    Darwin,
    Linux,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Capacity {
    pub max_slots: u32,
}

/// The worker's first request on a new connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HelloParams {
    pub protocol: ProtocolRange,
    /// Stable identifier the worker generated and persisted itself.
    pub worker_id: String,
    pub hostname: String,
    pub os: WorkerOs,
    pub arch: String,
    pub tags: Vec<String>,
    pub capacity: Capacity,
    pub version: String,
    /// Optional capabilities, e.g. model kinds the worker supports.
    pub features: Vec<String>,
}

/// Limits the server applies on this connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionLimits {
    pub frame_bytes: u32,
    pub events_batch_max: u32,
    pub events_batch_bytes: u32,
    pub max_unacked_events: u32,
    pub max_unacked_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HelloResult {
    /// The version both sides will speak.
    pub protocol: u32,
    /// Spaces the worker's enrollment token authorizes it to serve.
    pub space_ids: Vec<String>,
    pub heartbeat_sec: u32,
    pub limits: ConnectionLimits,
}

/// A run the worker is executing or still holds events for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ReconcileRun {
    pub run_id: String,
    pub dispatch_epoch: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ReconcileParams {
    #[serde(default)]
    pub local_sessions: Vec<String>,
    pub active: Vec<ReconcileRun>,
    pub recently_finished: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileResult {
    pub retired_sessions: Vec<String>,
    pub remaining_ms: BTreeMap<String, u64>,
    /// Runs the worker still owns and may keep executing.
    pub valid: Vec<String>,
    /// Runs the worker must abort: the server fenced or finished them.
    pub invalid: Vec<String>,
    /// Highest event sequence the server holds for each listed run.
    pub acked_through: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReadyResult {
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HeartbeatParams {
    #[serde(default)]
    pub cleanup_warnings: u32,
    pub extension_failures: std::collections::BTreeMap<String, String>,
    pub active_slots: u32,
    /// Every run this worker is executing; the server renews exactly these leases.
    pub active_run_ids: Vec<String>,
}
