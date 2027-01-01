//! Space membership and access management.

use async_trait::async_trait;
use meepo_core::{DomainError, SpaceMember, SpaceRole};

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImPerson {
    pub principal: Option<String>,
    pub id: String,
    pub channel: String,
    pub name: String,
    pub sender: String,
    pub member: Option<String>,
}
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetrievalSettings {
    pub suspended: Vec<String>,
    pub people: Vec<ImPerson>,
    pub webhook_enabled: Option<bool>,
}
#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[derive(Clone)]
pub enum RetrievalChange {
    Link {
        person: String,
        member: Option<String>,
    },
    Unlink {
        person: String,
    },
    Webhook {
        enabled: bool,
    },
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MembershipAction {
    Member,
    Operator,
    Remove,
    Suspend,
    Restore,
}
#[async_trait]
pub trait MemberStore: Send + Sync {
    async fn membership_generation(
        &self,
        space: &str,
        user: &str,
    ) -> Result<Option<String>, DomainError>;
    async fn verified_principal(&self, principal: &str, console: bool)
    -> Result<bool, DomainError>;
    async fn retrieval_settings(&self, space: &str) -> Result<RetrievalSettings, DomainError>;
    async fn change_retrieval(
        &self,
        space: &str,
        actor: &str,
        change: RetrievalChange,
        now: i64,
    ) -> Result<(), DomainError>;
    async fn role_of(
        &self,
        space_id: &str,
        user_id: &str,
    ) -> Result<Option<SpaceRole>, DomainError>;
    /// Every space `user_id` manages, with their role.
    async fn managed_memberships(&self, user_id: &str) -> Result<Vec<SpaceMember>, DomainError>;
    async fn list_members(&self, space_id: &str) -> Result<Vec<SpaceMember>, DomainError>;
    /// Adds `user_id` as an operator; a member already in the space is returned unchanged.
    async fn add_member(
        &self,
        space_id: &str,
        user_id: &str,
        now: i64,
    ) -> Result<SpaceMember, DomainError>;
    /// Fails with `Conflict` for the sole owner and `NotFound` for a non-member.
    async fn change_membership(
        &self,
        space: &str,
        owner: &str,
        person: &str,
        action: MembershipAction,
        now: i64,
    ) -> Result<super::Fallout, DomainError>;
    /// Makes the existing member `to` the owner and `from` an operator, atomically.
    async fn transfer_owner(&self, space_id: &str, from: &str, to: &str)
    -> Result<(), DomainError>;
}
