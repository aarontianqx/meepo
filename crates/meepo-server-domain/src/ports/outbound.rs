//! Messages the bot posted on an agent's initiative.

use async_trait::async_trait;
use meepo_core::DomainError;

/// A post the platform accepted, recorded for retries and for the window it landed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotPost {
    /// The caller's retry key: one post per key.
    pub idempotency_key: String,
    pub channel_id: String,
    pub chat_id: String,
    /// The session's `thread_id`: a thread id, `_group` for a group's main stream, or a user's
    /// open id.
    pub sub_id: String,
    /// The platform's id of the message.
    pub external_message_id: String,
    /// The speaker name the target session's agent sees.
    pub author: String,
    pub text: String,
    pub created_at: i64,
}

#[async_trait]
pub trait OutboundStore: Send + Sync {
    async fn bot_post(&self, idempotency_key: &str) -> Result<Option<BotPost>, DomainError>;

    /// Stores the post; with `deliver_to`, also adds it to that session's transcript in the same
    /// transaction, where the model reads it with its next turn.
    async fn record_bot_post(
        &self,
        post: BotPost,
        deliver_to: Option<&str>,
    ) -> Result<(), DomainError>;

    /// Adds every post made into the window (any of `sub_ids`) while it had no session to the
    /// new session's transcript, once, oldest first. Returns how many were added.
    async fn deliver_bot_posts(
        &self,
        channel_id: &str,
        chat_id: &str,
        sub_ids: &[String],
        session_id: &str,
        now: i64,
    ) -> Result<usize, DomainError>;
}
