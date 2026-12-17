//! The channel registry: IM bot credentials, each bound to one space.

use async_trait::async_trait;
use meepo_core::DomainError;
use serde::{Deserialize, Serialize};

#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Feishu,
}

impl ChannelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChannelKind::Feishu => "feishu",
        }
    }

    pub fn parse(name: &str) -> Option<ChannelKind> {
        match name {
            "feishu" => Some(ChannelKind::Feishu),
            _ => None,
        }
    }
}

/// A channel as every API shows it: never the secret.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: ChannelKind,
    pub name: String,
    pub app_id: String,
    pub space_id: String,
    pub allowed_open_ids: Vec<String>,
    pub bound_chat_ids: Vec<String>,
    pub updated_at: i64,
}

/// A channel with its decrypted app secret, for the adapter that connects it. Never serialized
/// and never logged.
#[derive(Clone, PartialEq, Eq)]
pub struct ChannelCredentials {
    pub channel: Channel,
    pub app_secret: String,
}

impl std::fmt::Debug for ChannelCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelCredentials")
            .field("channel", &self.channel)
            .field("app_secret", &"<redacted>")
            .finish()
    }
}

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ChannelInput {
    #[serde(rename = "type")]
    pub kind: ChannelKind,
    pub name: String,
    pub app_id: String,
    pub app_secret: Option<String>,
    pub space_id: String,
    #[serde(default)]
    pub allowed_open_ids: Vec<String>,
    #[serde(default)]
    pub bound_chat_ids: Vec<String>,
}

/// Partial changes; an empty or missing `app_secret` keeps the stored one.
#[derive(schemars::JsonSchema, Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ChannelPatch {
    pub name: Option<String>,
    pub app_id: Option<String>,
    pub app_secret: Option<String>,
    pub space_id: Option<String>,
    pub allowed_open_ids: Option<Vec<String>>,
    pub bound_chat_ids: Option<Vec<String>>,
    /// Accepted and ignored: the type cannot change.
    #[serde(rename = "type")]
    pub kind: Option<ChannelKind>,
}

#[async_trait]
pub trait ChannelStore: Send + Sync {
    async fn list_channels(&self) -> Result<Vec<Channel>, DomainError>;
    /// Every channel with its decrypted secret, for the adapters that connect them.
    async fn channel_credentials(&self) -> Result<Vec<ChannelCredentials>, DomainError>;
    /// `Conflict` for a taken `appId`, `Validation` for an unknown space or a missing secret.
    async fn create_channel(&self, input: ChannelInput, now: i64) -> Result<Channel, DomainError>;
    async fn update_channel(
        &self,
        channel_id: &str,
        patch: ChannelPatch,
        now: i64,
    ) -> Result<Channel, DomainError>;
    async fn delete_channel(&self, channel_id: &str) -> Result<(), DomainError>;
    /// Replaces the group chats routed through the channel, which must belong to `space_id`.
    async fn bind_chats(
        &self,
        space_id: &str,
        channel_id: &str,
        chat_ids: Vec<String>,
        now: i64,
    ) -> Result<(), DomainError>;
}
