//! Worker enrollment tokens and the worker directory.

use async_trait::async_trait;
use meepo_core::{DomainError, EnrollmentRecord, WorkerNode};

/// What `POST /api/enrollments` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueEnrollment {
    pub space_ids: Vec<String>,
    pub issued_by: String,
    pub label: Option<String>,
    pub expires_at: Option<i64>,
}

#[async_trait]
pub trait EnrollmentStore: Send + Sync {
    async fn maintain_worker(
        &self,
        worker_id: &str,
        viewer: WorkerViewer,
        change: MaintenanceChange,
        now: i64,
    ) -> Result<super::Fallout, DomainError>;
    /// Stores a token (by hash) for the spaces; the issuer must belong to every one.
    async fn issue_enrollment(
        &self,
        input: IssueEnrollment,
        token_hash: &str,
        now: i64,
    ) -> Result<EnrollmentRecord, DomainError>;
    async fn list_enrollments(&self, space_id: &str) -> Result<Vec<EnrollmentRecord>, DomainError>;
    async fn list_enrollments_issued_by(
        &self,
        user_id: &str,
    ) -> Result<Vec<EnrollmentRecord>, DomainError>;
    /// Lets the issuer extend a live token to one more space they belong to; idempotent.
    async fn add_enrollment_space(
        &self,
        enrollment_id: &str,
        space_id: &str,
        user_id: &str,
        now: i64,
    ) -> Result<EnrollmentRecord, DomainError>;
    /// Revokes the token; `user_id` must belong to at least one space it covers.
    async fn revoke_enrollment(
        &self,
        enrollment_id: &str,
        user_id: &str,
        now: i64,
    ) -> Result<crate::Fallout, DomainError>;
    /// Workers serving `space_id` (or any space), `offline_after_ms` after their last sign of life
    /// counted as offline.
    async fn list_workers(
        &self,
        space_id: Option<&str>,
        now: i64,
        offline_after_ms: i64,
        viewer: WorkerViewer,
    ) -> Result<Vec<WorkerNode>, DomainError>;
    async fn get_worker(
        &self,
        worker_id: &str,
        now: i64,
        offline_after_ms: i64,
        viewer: WorkerViewer,
    ) -> Result<WorkerNode, DomainError>;
}

/// Derived from authenticated identity and server configuration.
#[derive(Clone)]
pub struct WorkerViewer {
    pub user_id: String,
    pub admin: bool,
}

#[derive(schemars::JsonSchema, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
#[derive(Clone)]
pub struct MaintenanceChange {
    pub scope: PauseScope,
    pub action: MaintenanceAction,
    pub space_id: Option<String>,
    pub run_id: Option<String>,
}

#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseScope {
    Owner,
    Admin,
    Space,
}

#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceAction {
    Pause,
    Resume,
    Cancel,
    CancelAll,
}
