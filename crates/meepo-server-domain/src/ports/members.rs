//! Space membership: the only authorization data Meepo owns.

use async_trait::async_trait;
use meepo_core::{DomainError, SpaceMember, SpaceRole};

#[async_trait]
pub trait MemberStore: Send + Sync {
    async fn role_of(
        &self,
        space_id: &str,
        user_id: &str,
    ) -> Result<Option<SpaceRole>, DomainError>;
    /// Every space `user_id` belongs to, with their role.
    async fn memberships(&self, user_id: &str) -> Result<Vec<SpaceMember>, DomainError>;
    async fn list_members(&self, space_id: &str) -> Result<Vec<SpaceMember>, DomainError>;
    /// Adds `user_id` as an operator; a member already in the space is returned unchanged.
    async fn add_member(
        &self,
        space_id: &str,
        user_id: &str,
        now: i64,
    ) -> Result<SpaceMember, DomainError>;
    /// Fails with `Conflict` for the sole owner and `NotFound` for a non-member.
    async fn remove_member(&self, space_id: &str, user_id: &str) -> Result<(), DomainError>;
    /// Makes the existing member `to` the owner and `from` an operator, atomically.
    async fn transfer_owner(&self, space_id: &str, from: &str, to: &str)
    -> Result<(), DomainError>;
}
