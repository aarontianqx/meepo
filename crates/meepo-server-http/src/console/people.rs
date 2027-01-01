//! Members, workers and enrollment tokens.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use meepo_core::{EnrollmentRecord, SpaceMember, WorkerNode};
use meepo_server_domain::{Identity, IssuedEnrollment};
use serde::Deserialize;

use crate::error::{ApiError, Body};
use crate::state::AppState;

type Shared = State<Arc<AppState>>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/spaces/{id}/retrieval",
            get(retrieval).post(change_retrieval),
        )
        .route(
            "/api/spaces/{id}/members",
            get(list_members).post(add_member),
        )
        .route(
            "/api/spaces/{id}/members/{user_id}",
            delete(remove_member).post(membership),
        )
        .route("/api/spaces/{id}/owner", post(transfer_owner))
        .route("/api/workers", get(list_workers))
        .route("/api/workers/{id}", get(get_worker))
        .route("/api/workers/{id}/maintenance", post(maintain_worker))
        .route(
            "/api/workers/{id}/processes/{process}/stop",
            post(stop_process),
        )
        .route(
            "/api/enrollments",
            get(list_enrollments).post(issue_enrollment),
        )
        .route("/api/enrollments/{id}/spaces", post(add_enrollment_space))
        .route("/api/enrollments/{id}/revoke", post(revoke_enrollment))
}

async fn retrieval(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<meepo_server_domain::RetrievalSettings>, ApiError> {
    Ok(Json(state.console.retrieval_settings(&id, &who).await?))
}
async fn change_retrieval(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(body): Body<meepo_server_domain::RetrievalChange>,
) -> Result<Json<meepo_server_domain::RetrievalSettings>, ApiError> {
    Ok(Json(state.console.change_retrieval(&id, &who, body).await?))
}

async fn list_members(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Vec<SpaceMember>>, ApiError> {
    Ok(Json(state.console.list_members(&id, &who).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct UserBody {
    user_id: String,
}

async fn add_member(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(body): Body<UserBody>,
) -> Result<Json<SpaceMember>, ApiError> {
    Ok(Json(
        state.console.add_member(&id, &who, &body.user_id).await?,
    ))
}

async fn remove_member(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path((id, user_id)): Path<(String, String)>,
) -> Result<Json<super::response::RemoveMemberResponse>, ApiError> {
    let fallout = state
        .console
        .change_membership(
            &id,
            &who,
            &user_id,
            meepo_server_domain::MembershipAction::Remove,
        )
        .await?;
    crate::fallout::tell_workers(&state, &fallout, "membership_changed");
    Ok(Json(super::response::RemoveMemberResponse {
        removed: true,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeMembership {
    action: meepo_server_domain::MembershipAction,
}
async fn membership(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path((id, user)): Path<(String, String)>,
    Body(body): Body<ChangeMembership>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let fallout = state
        .console
        .change_membership(&id, &who, &user, body.action)
        .await?;
    if matches!(body.action, meepo_server_domain::MembershipAction::Suspend) {
        state.access.invalidate(&id, &user).await;
    }
    crate::fallout::tell_workers(&state, &fallout, "membership_changed");
    Ok(Json(serde_json::json!({"updated":true})))
}
async fn transfer_owner(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(body): Body<UserBody>,
) -> Result<Json<super::response::TransferOwnerResponse>, ApiError> {
    state
        .console
        .transfer_owner(&id, &who, &body.user_id)
        .await?;
    Ok(Json(super::response::TransferOwnerResponse {
        transferred: true,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpaceQuery {
    space_id: Option<String>,
}

async fn list_workers(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Query(query): Query<SpaceQuery>,
) -> Result<Json<Vec<WorkerNode>>, ApiError> {
    let mut workers = state
        .console
        .list_workers(&who, query.space_id.as_deref())
        .await?;
    for node in &mut workers {
        check_connection(&state, node);
        if let Some(space) = &query.space_id {
            node.maintenance.processes.retain(|p| p.space_id == *space);
        }
    }
    Ok(Json(workers))
}

fn check_connection(state: &AppState, node: &mut WorkerNode) {
    if node.version != node.server_version
        || !state
            .hub
            .get(&node.id)
            .is_some_and(|c| c.is_ready() && !c.peer.closed.is_cancelled())
    {
        node.status = meepo_core::WorkerStatus::Offline;
    }
    node.maintenance.idle_confirmed &= node.status != meepo_core::WorkerStatus::Offline;
}

async fn get_worker(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<WorkerNode>, ApiError> {
    let mut node = state.console.get_worker(&who, &id).await?;
    check_connection(&state, &mut node);
    Ok(Json(node))
}

async fn maintain_worker(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(change): Body<meepo_server_domain::MaintenanceChange>,
) -> Result<Json<WorkerNode>, ApiError> {
    let fallout = state.console.maintain_worker(&who, &id, change).await?;
    crate::fallout::tell_workers(&state, &fallout, "aborted");
    get_worker(State(state), Extension(who), Path(id)).await
}

async fn list_enrollments(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Query(query): Query<SpaceQuery>,
) -> Result<Json<Vec<EnrollmentRecord>>, ApiError> {
    Ok(Json(
        state
            .console
            .list_enrollments(&who, query.space_id.as_deref())
            .await?,
    ))
}

#[derive(schemars::JsonSchema, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct IssueBody {
    space_ids: Vec<String>,
    label: Option<String>,
    expires_at: Option<i64>,
}

async fn issue_enrollment(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Body(body): Body<IssueBody>,
) -> Result<Json<IssuedEnrollment>, ApiError> {
    let issued = state
        .console
        .issue_enrollment(&who, body.space_ids, body.label, body.expires_at)
        .await?;
    Ok(Json(issued))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SpaceBody {
    space_id: String,
}

async fn add_enrollment_space(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(body): Body<SpaceBody>,
) -> Result<Json<EnrollmentRecord>, ApiError> {
    Ok(Json(
        state
            .console
            .add_enrollment_space(&who, &id, &body.space_id)
            .await?,
    ))
}

async fn revoke_enrollment(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<super::response::RevokeResponse>, ApiError> {
    let fallout = state.console.revoke_enrollment(&who, &id).await?;
    crate::fallout::tell_workers(&state, &fallout, "revoked");
    Ok(Json(super::response::RevokeResponse { revoked: true }))
}

async fn stop_process(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path((id, process)): Path<(String, String)>,
    Query(scope): Query<SpaceQuery>,
) -> Result<Json<WorkerNode>, ApiError> {
    use meepo_core::DomainError;
    let node = state.console.get_worker(&who, &id).await?;
    let item = node
        .maintenance
        .processes
        .iter()
        .find(|p| p.process_id == process)
        .ok_or_else(|| DomainError::NotFound("process".into()))?;
    if let Some(space) = scope.space_id {
        if space != item.space_id {
            return Err(DomainError::Validation("Conflicting space".into()).into());
        }
        state.console.require_manager(&space, &who).await?;
    } else if !node.maintenance.admin && !node.maintenance.owner {
        state.console.require_manager(&item.space_id, &who).await?;
    }
    let unavailable =
        || DomainError::Conflict("Worker or process unavailable. Refresh the worker list.".into());
    let conn = state
        .hub
        .get(&id)
        .filter(|c| c.is_ready())
        .ok_or_else(unavailable)?;
    let stopped = conn
        .peer
        .request::<meepo_protocol::method::ProcessStop>(&meepo_protocol::process::Stop {
            process_id: process,
            run_id: item.run_id.clone(),
        })
        .await
        .map_err(|_| unavailable())?;
    if !stopped {
        return Err(unavailable().into());
    }
    get_worker(State(state), Extension(who), Path(id)).await
}
