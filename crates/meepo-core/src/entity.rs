//! The entities the control plane persists.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A sovereign workspace boundary.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Space {
    pub id: String,
    pub name: String,
    /// The model choice of the space; without one its runs use the registry default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<SpaceModel>,
    /// A summary shown to the agent in its identity prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// How the agent should work in this space, frozen into each session's identity prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// IANA timezone new sessions show times in; each session copies it at creation.
    pub timezone: String,
    pub prompt_preset: PromptPreset,
    /// A repository hint for the prompt; never cloned automatically.
    pub repo_url: String,
    pub default_branch: String,
    /// The worker that hosts the space's main sessions; set when the first enrolled worker
    /// connects, changed by an explicit rebind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_worker_id: Option<String>,
    /// Capability tags a worker must carry to take this space's work.
    pub required_tags: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Space {
    /// A new space with every optional setting at its default.
    pub fn new(id: String, name: String, created_at: i64) -> Space {
        Space {
            id,
            name,
            model: None,
            description: None,
            instructions: None,
            timezone: "UTC".to_owned(),
            prompt_preset: PromptPreset::General,
            repo_url: String::new(),
            default_branch: "main".to_owned(),
            bound_worker_id: None,
            required_tags: Vec::new(),
            created_at,
            updated_at: created_at,
        }
    }
}

/// What a space chose from the model registry. At least one part is set.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceModel {
    /// Absent: the registry default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// `low`, `high` or `max`; used only when the model supports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
}

/// Extra rules a space adds to its sessions' prompts.
#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptPreset {
    General,
    /// Work in isolated git worktrees.
    Coding,
}

impl PromptPreset {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            PromptPreset::General => "general",
            PromptPreset::Coding => "coding",
        }
    }

    pub fn parse(name: &str) -> Option<PromptPreset> {
        match name {
            "general" => Some(PromptPreset::General),
            "coding" => Some(PromptPreset::Coding),
            _ => None,
        }
    }
}

/// Where a run is in its life.
#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    /// Handed to a worker but not started; safe to hand out again.
    Dispatched,
    /// `run_started` is durable: the point of no return.
    Running,
    Completed,
    Failed,
    Merged,
    Dropped,
}

impl RunStatus {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Queued => "queued",
            RunStatus::Dispatched => "dispatched",
            RunStatus::Running => "running",
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::Merged => "merged",
            RunStatus::Dropped => "dropped",
        }
    }

    /// Parses a stored name.
    pub fn parse(name: &str) -> Option<RunStatus> {
        Some(match name {
            "queued" => RunStatus::Queued,
            "dispatched" => RunStatus::Dispatched,
            "running" => RunStatus::Running,
            "completed" => RunStatus::Completed,
            "failed" => RunStatus::Failed,
            "merged" => RunStatus::Merged,
            "dropped" => RunStatus::Dropped,
            _ => return None,
        })
    }

    /// Whether no further event or dispatch can follow.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            RunStatus::Completed | RunStatus::Failed | RunStatus::Merged | RunStatus::Dropped
        )
    }

    /// Whether a worker currently holds the run.
    pub fn is_held(self) -> bool {
        matches!(self, RunStatus::Dispatched | RunStatus::Running)
    }
}

/// One execution of a turn or of a ticket attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub id: String,
    pub space_id: String,
    /// The session a turn belongs to; absent on a ticket attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The ticket an attempt executes; absent on a turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_id: Option<String>,
    /// 1 for a turn; the ticket's attempt number for an attempt.
    pub attempt: u32,
    pub prompt: String,
    pub status: RunStatus,
    pub worker_id: Option<String>,
    /// Raised each time the run is handed out again before it started.
    pub dispatch_epoch: u32,
    /// Server-clock deadline; heartbeats from the owning worker extend it.
    pub lease_expires_at: i64,
    /// Highest event sequence that is durable.
    pub acked_seq: u64,
    pub error_code: Option<String>,
    /// The earlier queued turn that answers this one; set when the run ended `merged`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into_run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_error: Option<String>,
    /// Token usage reported by `run_completed`.
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub created_at: i64,
    /// Commit time of `run_started`.
    pub started_at: Option<i64>,
    /// Commit time of the terminal event.
    pub completed_at: Option<i64>,
    pub updated_at: i64,
}

/// A durable run event as stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredEvent {
    pub run_id: String,
    pub seq: u64,
    pub event: Value,
    pub created_at: i64,
}
