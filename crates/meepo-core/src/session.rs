//! Sessions and the canonical transcript the console reads.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::StoredEvent;

/// `main` sessions follow the space's bound worker; `thread` sessions stay on the worker they
/// started on.
#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Main,
    Thread,
}

impl SessionKind {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            SessionKind::Main => "main",
            SessionKind::Thread => "thread",
        }
    }

    pub fn parse(name: &str) -> Option<SessionKind> {
        match name {
            "main" => Some(SessionKind::Main),
            "thread" => Some(SessionKind::Thread),
            _ => None,
        }
    }
}

/// Derived from the session's runs and whether it was closed; never stored.
#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    /// A run is queued or executing.
    Active,
    Idle,
    Closed,
}

impl SessionStatus {
    pub fn parse(name: &str) -> Option<SessionStatus> {
        match name {
            "active" => Some(SessionStatus::Active),
            "idle" => Some(SessionStatus::Idle),
            "closed" => Some(SessionStatus::Closed),
            _ => None,
        }
    }
}

/// A conversation. Its runs execute one at a time, all on the same worker.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub space_id: String,
    pub kind: SessionKind,
    /// The IM channel that owns the window; absent for console sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    /// The IM chat, or `console:<userId>` for a session opened through the API.
    pub chat_id: String,
    pub thread_id: String,
    /// The message replies attach to: the thread's root message, or the message that opened the
    /// window. Absent for console sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_message_id: Option<String>,
    /// The "processing" card that spawned a thread, until the first run streams into it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prewarm_card_id: Option<String>,
    /// Set when the first run is dispatched; every later run goes to the same worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_worker_id: Option<String>,
    pub status: SessionStatus,
    pub created_at: i64,
    pub last_active_at: i64,
}

/// One entry of a session's transcript: what users and operators see.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEvent {
    /// Strictly increasing from 1 within the session.
    pub seq: u64,
    #[serde(rename = "type")]
    pub kind: String,
    pub payload: Value,
    pub timestamp: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

impl SessionEvent {
    /// A stored run event in the transcript's shape: its `type` apart, the rest as the payload.
    pub fn from_run_event(stored: StoredEvent) -> SessionEvent {
        let mut payload = stored.event;
        let kind = match payload.as_object_mut().and_then(|map| map.remove("type")) {
            Some(Value::String(kind)) => kind,
            _ => String::new(),
        };
        SessionEvent {
            seq: stored.seq,
            kind,
            payload,
            timestamp: stored.created_at,
            run_id: Some(stored.run_id),
        }
    }
}
