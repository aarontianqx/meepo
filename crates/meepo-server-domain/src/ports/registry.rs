//! The global model registry and each space's choice from it.

use async_trait::async_trait;
use meepo_core::{DomainError, Space};

use crate::registry::{
    ModelChoice, ModelInput, ModelOption, ProviderInput, ProviderKeyInput, ProviderView,
};

/// The global model registry and each space's choice from it. Credentials are encrypted at rest
/// and appear only in the `ModelConfig` of a dispatch.
#[async_trait]
pub trait RegistryStore: Send + Sync {
    async fn list_providers(&self) -> Result<Vec<ProviderView>, DomainError>;
    async fn space_providers(&self, space: &str) -> Result<Vec<ProviderView>, DomainError>;
    async fn set_provider_key(
        &self,
        space: &str,
        provider: &str,
        owner: &str,
        input: Option<ProviderKeyInput>,
    ) -> Result<(), DomainError>;
    async fn upsert_provider(
        &self,
        input: ProviderInput,
        now: i64,
    ) -> Result<ProviderView, DomainError>;
    /// Fails with `Conflict` while a model entry still uses the provider.
    async fn delete_provider(&self, provider_id: &str) -> Result<(), DomainError>;
    async fn list_models(&self) -> Result<Vec<ModelOption>, DomainError>;
    async fn upsert_model(&self, input: ModelInput, now: i64) -> Result<ModelOption, DomainError>;
    /// Fails with `Conflict` for the default model while others exist, or a model a space selects.
    async fn delete_model(&self, model_id: &str) -> Result<(), DomainError>;
    /// Sets the model choice of a space, or clears it with `None`.
    async fn set_space_model(
        &self,
        space_id: &str,
        choice: Option<ModelChoice>,
    ) -> Result<Space, DomainError>;
}
