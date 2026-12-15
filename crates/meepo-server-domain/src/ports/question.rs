//! Structured questions of agents.

use async_trait::async_trait;
use meepo_core::{DomainError, Question, QuestionAnswer};

/// How an open question ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Answered(QuestionAnswer),
    Expired,
    Superseded,
    Cancelled,
}

/// A side effect a resolution owes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Tell the agent how the question ended.
    Wake,
    /// Rewrite the card, which still shows the question as open.
    Card,
}

/// A resolved question with work left to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionEffects {
    pub question: Question,
    pub wake: bool,
    pub card: bool,
}

/// Every state change commits together with the transcript event that records it, so the
/// console never disagrees with the question's status.
#[async_trait]
pub trait QuestionStore: Send + Sync {
    async fn question(&self, id: &str) -> Result<Option<Question>, DomainError>;
    async fn question_by_key(&self, key: &str) -> Result<Option<Question>, DomainError>;

    /// Stores a new open question and ends the session's previous open one as `superseded`.
    /// Returns the questions it superseded.
    async fn open_question(
        &self,
        question: Question,
        now: i64,
    ) -> Result<Vec<Question>, DomainError>;

    /// Ends an open question. `None` when it is no longer open, so of several simultaneous
    /// resolutions exactly one wins. An answer or an expiry owes the agent a wake-up.
    async fn resolve_question(
        &self,
        id: &str,
        resolution: Resolution,
        now: i64,
    ) -> Result<Option<Question>, DomainError>;

    /// Ends the session's open question as `superseded`; the question, if there was one.
    async fn supersede_open_question(
        &self,
        session_id: &str,
        now: i64,
    ) -> Result<Option<Question>, DomainError>;

    /// Open questions past their expiry.
    async fn expired_questions(&self, now: i64) -> Result<Vec<Question>, DomainError>;

    /// Open questions whose session was closed.
    async fn questions_of_closed_sessions(&self) -> Result<Vec<Question>, DomainError>;

    async fn pending_question_effects(&self) -> Result<Vec<QuestionEffects>, DomainError>;

    async fn mark_effect_done(&self, id: &str, effect: Effect) -> Result<(), DomainError>;
}
