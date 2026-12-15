//! Global settings the administrators own.

use async_trait::async_trait;
use meepo_core::DomainError;

#[async_trait]
pub trait SettingsStore: Send + Sync {
    /// The instructions every new session receives; empty when unset.
    async fn global_instructions(&self) -> Result<String, DomainError>;
    /// Replaces them; blank clears.
    async fn set_global_instructions(&self, text: &str) -> Result<String, DomainError>;
}
