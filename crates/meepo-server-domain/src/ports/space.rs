//! Spaces: creation, settings, rebinding, deletion and usage.

use async_trait::async_trait;
use meepo_core::{DomainError, PromptPreset, Space};
use serde::{Deserialize, Serialize};

/// The settings of a new space; `None` takes the default.
#[derive(schemars::JsonSchema, Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct NewSpace {
    pub name: String,
    pub description: Option<String>,
    pub instructions: Option<String>,
    pub repo_url: Option<String>,
    pub default_branch: Option<String>,
    pub required_tags: Option<Vec<String>>,
    pub timezone: Option<String>,
    pub prompt_preset: Option<PromptPreset>,
}

/// Changes to a space's settings; `None` leaves a setting as it is. An empty `description`,
/// `instructions` or `repo_url` clears it.
#[derive(schemars::JsonSchema, Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SpaceUpdate {
    pub name: Option<String>,
    pub description: Option<String>,
    pub instructions: Option<String>,
    pub timezone: Option<String>,
    pub prompt_preset: Option<PromptPreset>,
    pub repo_url: Option<String>,
    pub default_branch: Option<String>,
    pub required_tags: Option<Vec<String>>,
}

/// A run the server ended by itself; its worker is told to stop it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interrupted {
    pub run_id: String,
    pub worker_id: String,
}

/// A session whose worker may hold local state to drop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRef {
    pub session_id: String,
    pub worker_id: Option<String>,
}

/// What a closing, deleting or rebinding operation leaves for the transport to tell workers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fallout {
    pub interrupted: Vec<Interrupted>,
    pub closed_sessions: Vec<SessionRef>,
}

/// Run counts and token totals of a space.
#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceUsage {
    pub run_count: u64,
    /// Runs that reported token usage.
    pub reported_run_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub cost_reported_run_count: u64,
}

#[async_trait]
pub trait SpaceStore: Send + Sync {
    /// Creates the space and makes `owner` its owner in the same transaction.
    async fn create_space(
        &self,
        owner: &str,
        input: NewSpace,
        now: i64,
    ) -> Result<Space, DomainError>;
    /// The spaces `user_id` belongs to, oldest first.
    async fn list_spaces(&self, user_id: &str) -> Result<Vec<Space>, DomainError>;
    async fn get_space(&self, space_id: &str) -> Result<Space, DomainError>;
    async fn update_space(
        &self,
        space_id: &str,
        update: SpaceUpdate,
        now: i64,
    ) -> Result<Space, DomainError>;
    /// Removes the space with its sessions, runs, memberships and channels, and ends what its
    /// workers still hold.
    async fn delete_space(&self, space_id: &str) -> Result<Fallout, DomainError>;
    /// Makes `worker_id` (enrolled for the space) host the space's main sessions, interrupting
    /// what the previous worker was running for them.
    async fn switch_binding(
        &self,
        space_id: &str,
        worker_id: &str,
        now: i64,
    ) -> Result<(Space, Fallout), DomainError>;
    async fn space_usage(&self, space_id: &str) -> Result<SpaceUsage, DomainError>;
}
