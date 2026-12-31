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
    UserMessage { message_id: String },
    System,
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    Main,
    Thread,
}

/// The platform resource type, also used to choose native image or file delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    File,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::File => "file",
        }
    }
}

/// A resource of one specific message. Its bytes never travel over the worker socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub message_id: String,
    pub file_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    pub kind: MediaKind,
}

impl Attachment {
    /// Stable within a session. The ID is a locator, never proof of access.
    pub fn reference(&self) -> String {
        use sha2::{Digest, Sha256};
        format!(
            "{:x}",
            Sha256::digest(format!(
                "{}\0{}\0{}",
                self.message_id,
                self.kind.as_str(),
                self.file_key
            ))
        )[..24]
            .to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MediaParams {
    pub worker_id: String,
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub attachment_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaListParams {
    pub worker_id: String,
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub message_id: Option<String>,
    pub offset: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentEntry {
    pub id: String,
    pub message_id: String,
    pub kind: MediaKind,
    pub file_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentPage {
    pub items: Vec<AttachmentEntry>,
    pub next_offset: Option<u32>,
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
        /// Changes on every binding switch, including a round trip without an intervening turn.
        workspace_epoch: u64,
        #[serde(default)]
        more_queued: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        merged_source_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_share: Option<PrivateShare>,
    pub run_id: String,
    /// 1 for the first dispatch; raised when the server redispatches before `run_started`.
    pub dispatch_epoch: u32,
    pub space_id: String,
    pub target: DispatchTarget,
    pub source: DispatchSource,
    /// Server wall clock in milliseconds, for prompts that mention the time.
    pub current_time: i64,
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

/// Query parameters for a binary im_send call. Only the basename is sent as file metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct UploadParams {
    pub worker_id: String,
    pub run_id: String,
    pub dispatch_epoch: u32,
    pub idempotency_key: String,
    pub kind: MediaKind,
    pub file_name: String,
    pub target_chat_id: Option<String>,
}

/// A single isolated publication. No private evidence travels in the dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PrivateShare {
    Offer,
    Answer { request: String },
}
