//! Sessions, their transcript and the runs a turn causes.

use async_trait::async_trait;
use meepo_core::{
    DomainError, Run, Session, SessionEvent, Speaker, StoredEvent, format_user_message,
};
use serde::Serialize;
use serde_json::{Value, json};

use meepo_protocol::dispatch::Attachment;

use super::space::Fallout;

/// What a person puts into a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn {
    /// A user message (`POST /api/sessions/:id/turns`).
    User {
        text: String,
        author_id: String,
        author_name: String,
    },
    /// An attributed console note (`POST /api/sessions/:id/mailbox`).
    ConsoleNote {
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
    /// The text the run's prompt starts from.
    pub fn prompt(&self) -> String {
        match self {
            Turn::User { text, .. } => text.clone(),
            Turn::ConsoleNote { text, from, .. } => {
                format!("[Console message from {from}]\n{text}")
            }
            Turn::System { text } => text.clone(),
            Turn::Chat(chat) => format_user_message(
                &chat.text,
                &Speaker {
                    name: Some(chat.author_name.clone()),
                    open_id: Some(chat.author_id.clone()),
                    time: None,
                    chat_label: chat.chat_label.clone(),
                },
            ),
        }
    }

    /// The transcript entry the turn appends: its type and payload.
    pub fn event(&self) -> (&'static str, Value) {
        match self {
            Turn::User {
                text,
                author_id,
                author_name,
            } => (
                "user_message",
                json!({
                    "role": "user",
                    "content": text,
                    "author": author_name,
                    "authorOpenId": author_id,
                }),
            ),
            Turn::ConsoleNote { .. } | Turn::System { .. } => {
                ("system_note", json!({ "content": self.prompt() }))
            }
            Turn::Chat(chat) => (
                "user_message",
                json!({
                    "role": "user",
                    "content": chat.text,
                    "author": chat.author_name,
                    "authorOpenId": chat.author_id,
                    "chatLabel": chat.chat_label,
                    "externalMessageId": chat.message_id,
                    "sentAt": chat.sent_at,
                    "attachments": chat.attachments,
                }),
            ),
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
    /// Opens a console `main` session for `user_id` in the space.
    async fn create_session(
        &self,
        space_id: &str,
        user_id: &str,
        now: i64,
    ) -> Result<Session, DomainError>;
    /// The space's sessions, newest activity first, each with its derived labels.
    async fn list_sessions(&self, space_id: &str) -> Result<Vec<SessionItem>, DomainError>;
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
