//! The space's webhook token.

use async_trait::async_trait;
use meepo_core::DomainError;

#[async_trait]
pub trait WebhookStore: Send + Sync {
    /// Stores the hash as the space's only webhook token, replacing any earlier one.
    async fn set_webhook_token(
        &self,
        space_id: &str,
        token_hash: &str,
        now: i64,
    ) -> Result<(), DomainError>;

    /// Removes the space's webhook token; true when there was one.
    async fn delete_webhook_token(&self, space_id: &str) -> Result<bool, DomainError>;

    /// The stored hash of the space's token.
    async fn webhook_token_hash(&self, space_id: &str) -> Result<Option<String>, DomainError>;
}
