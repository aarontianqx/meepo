//! `session.snapshot` and `session.compaction`: a session's transcript for a worker without the
//! session's journal, and the summaries it leaves behind so the next such worker reads less.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Params of `session.snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SnapshotParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
    /// Only entries after this sequence number; 0 starts at the beginning.
    #[serde(default)]
    pub after_seq: u64,
    /// At most this many entries; the server clamps it to `1..=SNAPSHOT_PAGE_MAX`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// One transcript entry, as the console's transcript reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotEntry {
    pub seq: u64,
    #[serde(rename = "type")]
    pub kind: String,
    pub payload: Value,
    /// Epoch ms at which the entry was recorded.
    pub timestamp: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

/// Result of `session.snapshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotResult {
    /// Oldest first.
    pub entries: Vec<SnapshotEntry>,
    /// More entries follow the last one returned.
    pub has_more: bool,
    /// On the first page: the latest usable summary of the transcript's beginning. The entries
    /// start after the sequence number it covers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<Compaction>,
}

/// A summary of every transcript entry up to and including `covers_through_seq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Compaction {
    pub covers_through_seq: u64,
    pub summary: String,
    /// The lines that introduced project instruction files in what the summary stands for, so the
    /// worker can carry those instructions over.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instruction_markers: Vec<String>,
}

/// Params of `session.compaction`: keeps a summary the worker made while rebuilding. The server
/// refuses a summary that reaches the run's own input or the history its prompt carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CompactionParams {
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub covers_through_seq: u64,
    pub summary: String,
    /// The summary is an excerpt, because summarizing failed or built on such an excerpt.
    pub degraded: bool,
    /// The instruction markers of everything the summary stands for, at most `MARKERS_MAX`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instruction_markers: Vec<String>,
}
