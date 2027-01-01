//! Sessions, their transcript and the runs a turn causes.

use async_trait::async_trait;
use meepo_core::{DomainError, Run, Session, SessionEvent, StoredEvent, render_queued_chat};
use serde::Serialize;
use serde_json::{Value, json};

use meepo_protocol::dispatch::Attachment;

use super::space::Fallout;

/// What a person puts into a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn {
    /// A user message (`POST /api/sessions/:id/turns`).
    User {
        generation: Option<String>,
        text: String,
        author_id: String,
        author_name: String,
    },
    /// An attributed console note (`POST /api/sessions/:id/mailbox`).
    ConsoleNote {
        generation: Option<String>,
        sync_reply: bool,
        text: String,
        from: String,
        author_id: String,
    },
    /// A note the server writes to wake the session: a schedule fire or a ticket receipt.
    System { text: String },
    /// A message a person sent in an IM window.
    Chat(ChatTurn),
}

/// The fields of a chat message the transcript and the prompt keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatTurn {
    pub message_id: String,
    pub text: String,
    pub author_id: String,
    pub author_name: String,
    pub chat_label: Option<String>,
    pub sent_at: Option<i64>,
    pub attachments: Vec<Attachment>,
}

impl Turn {
    /// The canonical event and queue preview are derived from the same input.
    pub fn event_and_prompt(&self) -> (&'static str, Value, String) {
        match self {
            Turn::User {
                text,
                author_id,
                author_name,
                ..
            } => (
                "user_message",
                json!({
                    "role":"user", "content":text, "author":author_name, "authorOpenId":author_id
                }),
                text.clone(),
            ),
            Turn::System { text } => ("system_note", json!({"content":text}), text.clone()),
            Turn::ConsoleNote {
                text,
                from,
                sync_reply,
                ..
            } => {
                let note = format!("[Console message from {from}]\n{text}");
                let prompt = if *sync_reply {
                    format!(
                        "[Publish only the final answer to the original chat. Make it self-contained for that audience.]\n{note}"
                    )
                } else {
                    format!(
                        "[Reply in the Console. This conversation retains the exchange. Do not send it to IM unless explicitly requested.]\n{note}"
                    )
                };
                (
                    "system_note",
                    json!({"content":note,"syncReply":sync_reply}),
                    prompt,
                )
            }
            Turn::Chat(chat) => {
                let payload = json!({
                    "role": "user",
                    "content": chat.text,
                    "author": chat.author_name,
                    "authorOpenId": chat.author_id,
                    "chatLabel": chat.chat_label,
                    "externalMessageId": chat.message_id,
                    "sentAt": chat.sent_at,
                    "attachments": chat.attachments,
                });
                let preview = render_queued_chat(&payload);
                ("user_message", payload, preview)
            }
        }
    }

    /// The text that must pass the size check.
    pub fn text(&self) -> &str {
        match self {
            Turn::User { text, .. } | Turn::ConsoleNote { text, .. } | Turn::System { text } => {
                text
            }
            Turn::Chat(chat) => &chat.text,
        }
    }
}

/// A session with the labels derived from its opening message.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionItem {
    pub audience: String,
    pub window_id: String,
    pub revision: i64,
    pub queued: u32,
    pub held: u32,
    pub schedules: u32,
    #[serde(flatten)]
    pub session: Session,
    /// The opening message collapsed to one line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

#[derive(Debug, Default, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFilter {
    #[serde(default)]
    pub closed: bool,
    pub source: Option<String>,
    pub search: Option<String>,
    pub before: Option<i64>,
    pub after_id: Option<String>,
}

#[derive(schemars::JsonSchema, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPage {
    pub items: Vec<SessionItem>,
    pub open: u32,
    pub closed: u32,
    pub revision: i64,
    pub more: bool,
}

#[derive(schemars::JsonSchema, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceOverview {
    pub open: u32,
    pub active: u32,
    pub recent: Vec<SessionItem>,
    pub model_ready: bool,
    pub first_success: bool,
    pub channels: u32,
    pub connected: u32,
    pub pending_inbox: u32,
    pub failed_inbox: u32,
    pub last_failure: Option<String>,
    pub next_retry: Option<i64>,
    pub pending_delivery: u32,
    pub failed_delivery: u32,
    pub main_sessions: u32,
    pub main_held: u32,
    pub main_queued: u32,
}

/// What aborting a run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbortOutcome {
    /// False when the run had already ended.
    pub interrupted: bool,
    /// The worker that held the run, to be told to stop it.
    pub worker_id: Option<String>,
}

#[async_trait]
pub trait SessionStore: Send + Sync {
    /// A manager may update one address and receive the resulting directory and interruptions.
    async fn windows(
        &self,
        viewer: String,
        space: &str,
        change: Option<(String, i64, crate::windows::WindowChange)>,
        now: i64,
    ) -> Result<(Vec<crate::windows::WindowInfo>, Fallout), DomainError>;
    async fn send_letter(
        &self,
        ctx: &super::RunContext,
        letter: crate::windows::Letter,
        now: i64,
    ) -> Result<Value, DomainError>;
    async fn destinations(
        &self,
        ctx: &super::RunContext,
        query: String,
    ) -> Result<Value, DomainError>;
    async fn im_destination(
        &self,
        ctx: &super::RunContext,
        id: &str,
    ) -> Result<Session, DomainError>;
    async fn owns_private(&self, viewer: &str, window: &str) -> Result<bool, DomainError>;
    async fn can_manage_rule(&self, viewer: &str, id: &str) -> Result<bool, DomainError>;
    async fn visible(&self, viewer: &str, window: &str) -> Result<bool, DomainError>;
    async fn create_private(
        &self,
        space: &str,
        user: &str,
        now: i64,
    ) -> Result<Session, DomainError>;
    async fn create_session(
        &self,
        space_id: &str,
        user_id: &str,
        now: i64,
    ) -> Result<Session, DomainError>;
    /// The space's sessions, newest activity first, each with its derived labels.
    async fn list_sessions(
        &self,
        viewer: String,
        space_id: &str,
        filter: SessionFilter,
    ) -> Result<SessionPage, DomainError>;
    async fn session_changes(
        &self,
        viewer: String,
        space_id: &str,
        after: i64,
    ) -> Result<Vec<SessionItem>, DomainError>;
    async fn session_item(&self, id: &str) -> Result<SessionItem, DomainError>;
    async fn overview(&self, viewer: String, space_id: &str) -> Result<SpaceOverview, DomainError>;
    async fn channel_connected(&self, id: &str, connected: bool) -> Result<(), DomainError>;
    async fn get_session(&self, session_id: &str) -> Result<Session, DomainError>;
    /// Closes the session and ends its queued and running runs.
    async fn close_session(
        &self,
        session_id: &str,
        now: i64,
    ) -> Result<(Session, Fallout), DomainError>;
    /// Up to `limit` transcript entries with `seq > after_seq`.
    async fn session_events(
        &self,
        session_id: &str,
        after_seq: u64,
        limit: u32,
    ) -> Result<Vec<SessionEvent>, DomainError>;
    async fn session_runs(&self, session_id: &str) -> Result<Vec<Run>, DomainError>;
    /// Appends the turn to the transcript and queues a run for it.
    async fn post_turn(
        &self,
        session_id: &str,
        turn: Turn,
        now: i64,
    ) -> Result<(SessionEvent, Run), DomainError>;
    async fn get_run(&self, run_id: &str) -> Result<Run, DomainError>;
    async fn run_events(&self, run_id: &str) -> Result<Vec<StoredEvent>, DomainError>;
    /// Ends a queued or running run of the session; fails with `Validation` for a run of another
    /// session.
    async fn abort_run(
        &self,
        session_id: &str,
        run_id: &str,
        now: i64,
    ) -> Result<AbortOutcome, DomainError>;
}
