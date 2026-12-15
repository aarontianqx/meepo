//! Structured questions an agent puts to the people in its chat window.

use serde::{Deserialize, Serialize};

/// How a question stands. `Open` is the only state that can change; it ends in exactly one of
/// the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStatus {
    Open,
    Answered,
    Expired,
    /// A newer question, or a person's message in the window, made it moot.
    Superseded,
    /// Its session ended.
    Cancelled,
}

impl QuestionStatus {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            QuestionStatus::Open => "open",
            QuestionStatus::Answered => "answered",
            QuestionStatus::Expired => "expired",
            QuestionStatus::Superseded => "superseded",
            QuestionStatus::Cancelled => "cancelled",
        }
    }

    pub fn parse(name: &str) -> Option<QuestionStatus> {
        Some(match name {
            "open" => QuestionStatus::Open,
            "answered" => QuestionStatus::Answered,
            "expired" => QuestionStatus::Expired,
            "superseded" => QuestionStatus::Superseded,
            "cancelled" => QuestionStatus::Cancelled,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// What a person chose, and who they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionAnswer {
    /// The labels of the chosen options.
    pub selected: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<String>,
    pub answered_by_open_id: String,
    pub answered_by: String,
    pub answered_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: String,
    pub session_id: String,
    pub run_id: String,
    pub idempotency_key: String,
    pub prompt: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
    pub allow_other: bool,
    pub status: QuestionStatus,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<QuestionAnswer>,
    /// The card entity and the message that carries it.
    pub card_id: String,
    pub card_message_id: String,
}
