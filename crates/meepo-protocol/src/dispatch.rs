//! `run.dispatch`: how the server hands one run to a worker.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::reasoning::ReasoningEffort;
use crate::tool::ServerToolSpec;

/// Where a unit of work originates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum DispatchSource {
    UserMessage {
        message_id: String,
    },
    Schedule {
        schedule_id: String,
        coalesced_count: u32,
        stale: bool,
    },
    Webhook {
        event: String,
    },
    System,
}

/// What the server wants done when the session is busy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    Urgent,
    Wait,
    IfIdle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    Main,
    Thread,
}

/// An image attached to a message, fetched over the media endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageReference {
    pub message_id: String,
    pub file_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

/// The request body of the media endpoint: one image of the turn a run carries, asked for by the
/// worker holding the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MediaParams {
    pub worker_id: String,
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub image: ImageReference,
}

/// The unit of work a run executes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum DispatchTarget {
    /// A turn inside a session's conversation.
    Turn {
        session_id: String,
        session_kind: SessionKind,
        prompt: String,
        /// The session last ran elsewhere: drop local context and rebuild it from the transcript.
        reset_context: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        merged_source_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageReference>,
    },
    /// An isolated task in a fresh directory.
    Ticket {
        ticket_id: String,
        attempt: u32,
        objective: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_summary: Option<String>,
    },
}

/// Wire protocol family of a model endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    Openai,
    OpenaiResp,
    Anthropic,
    Gemini,
}

/// Model credentials and capabilities, injected per dispatch and never stored by the worker.
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelConfig {
    pub kind: ModelKind,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub context_window: u32,
    pub max_tokens: u32,
    pub reasoning_efforts: Vec<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<ReasoningEffort>,
    pub image_input: bool,
}

impl fmt::Debug for ModelConfig {
    // The key must never reach a log line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelConfig")
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RunDispatchParams {
    pub run_id: String,
    /// 1 for the first dispatch; raised when the server redispatches before `run_started`.
    pub dispatch_epoch: u32,
    pub space_id: String,
    pub target: DispatchTarget,
    pub source: DispatchSource,
    pub delivery: DeliveryMode,
    /// Server wall clock in milliseconds, for prompts that mention the time.
    pub current_time: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_contribution: Option<String>,
    pub model: ModelConfig,
    /// Server-hosted tools this run may call through `tool.call`.
    pub server_tools: Vec<ServerToolSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u32>,
}

/// Why a worker refused a dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    /// The worker is shutting down; the run goes back to the queue.
    Draining,
    /// The worker cannot run this model kind or feature.
    Unsupported,
    /// The payload failed validation.
    Invalid,
}

/// The worker's immediate answer: queued (possibly waiting for a slot) or refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DispatchResult {
    Accepted,
    Rejected {
        reason: RejectReason,
        message: String,
    },
}
