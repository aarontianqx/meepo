//! Tickets, schedules and the space webhook: console routes plus the token-authenticated ingress.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use meepo_core::{
    DomainError, Schedule, ScheduleAction, ScheduleItem, ScheduleTiming, Ticket, TicketStatus,
};
use meepo_server_domain::{
    Credentials, Identity, NewTicket, TicketAttempt, WEBHOOK_TOKEN_PREFIX, WebhookTicket,
};
use serde::Deserialize;

use super::credentials_of;
use crate::error::{ApiError, Body};
use crate::fallout::tell_workers;
use crate::state::AppState;

type Shared = State<Arc<AppState>>;

/// The largest webhook request body.
const WEBHOOK_BODY_BYTES: usize = 128 * 1024;

/// The routes behind the console identity.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/tickets", get(list_tickets).post(create_ticket))
        .route("/api/tickets/{id}", get(read_ticket))
        .route("/api/tickets/{id}/runs", get(ticket_runs))
        .route("/api/tickets/{id}/cancel", post(cancel_ticket))
        .route("/api/tickets/{id}/requeue", post(requeue_ticket))
        .route("/api/tickets/{id}/abandon", post(abandon_ticket))
        .route("/api/tickets/{id}/dispatch", post(dispatch_ticket))
        .route("/api/schedules", get(list_schedules).post(create_schedule))
        .route("/api/schedules/{id}", axum::routing::patch(change_schedule))
        .route("/api/schedules/{id}/transfer", post(transfer))
        .route("/api/schedules/{id}/cancel", post(cancel_schedule))
        .route(
            "/api/spaces/{id}/webhook-token",
            post(issue_token).delete(revoke_token),
        )
}

/// The webhook ingress: it authenticates itself, so it sits outside the console identity layer.
pub fn ingress() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/webhooks/{space_id}/tickets", post(webhook))
        .layer(DefaultBodyLimit::max(WEBHOOK_BODY_BYTES))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    space_id: Option<String>,
}

async fn list_tickets(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<Ticket>>, ApiError> {
    Ok(Json(
        state
            .console
            .list_tickets(&who, query.space_id.as_deref())
            .await?,
    ))
}

async fn create_ticket(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Body(input): Body<NewTicket>,
) -> Result<Json<Ticket>, ApiError> {
    let ticket = state.console.create_ticket(&who, input).await?;
    state.wake.notify_one();
    Ok(Json(ticket))
}

async fn read_ticket(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Ticket>, ApiError> {
    Ok(Json(state.console.get_ticket(&who, &id).await?))
}

async fn ticket_runs(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Vec<TicketAttempt>>, ApiError> {
    Ok(Json(state.console.ticket_attempts(&who, &id).await?))
}

async fn cancel_ticket(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Ticket>, ApiError> {
    let (ticket, fallout) = state.console.cancel_ticket(&who, &id).await?;
    tell_workers(&state, &fallout, "ticket_cancelled");
    Ok(Json(ticket))
}

async fn requeue_ticket(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Ticket>, ApiError> {
    let ticket = state.console.requeue_ticket(&who, &id).await?;
    state.wake.notify_one();
    Ok(Json(ticket))
}

async fn abandon_ticket(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Ticket>, ApiError> {
    Ok(Json(state.console.abandon_ticket(&who, &id).await?))
}

/// Workers pull tickets themselves; this nudges the dispatch loop and reports the ticket.
async fn dispatch_ticket(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Ticket>, ApiError> {
    let ticket = state.console.get_ticket(&who, &id).await?;
    if ticket.status != TicketStatus::Pending {
        return Err(
            DomainError::Conflict("only a pending ticket can be dispatched".to_owned()).into(),
        );
    }
    state.wake.notify_one();
    Ok(Json(ticket))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SchedulesQuery {
    space_id: String,
}

async fn list_schedules(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Query(query): Query<SchedulesQuery>,
) -> Result<Json<Vec<ScheduleItem>>, ApiError> {
    Ok(Json(
        state.console.list_schedules(&who, &query.space_id).await?,
    ))
}

#[derive(schemars::JsonSchema, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct ScheduleBody {
    space_id: String,
    timing: ScheduleTiming,
    action: ScheduleAction,
    policy: Option<meepo_core::SchedulePolicy>,
}

async fn create_schedule(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Body(body): Body<ScheduleBody>,
) -> Result<Json<Schedule>, ApiError> {
    Ok(Json(
        state
            .console
            .create_schedule(
                &who,
                &body.space_id,
                body.timing,
                body.action,
                body.policy.unwrap_or_default(),
            )
            .await?,
    ))
}

#[derive(schemars::JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScheduleChangeBody {
    revision: u32,
    change: meepo_core::ScheduleChange,
}

async fn change_schedule(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(body): Body<ScheduleChangeBody>,
) -> Result<Json<Schedule>, ApiError> {
    Ok(Json(
        state
            .console
            .change_schedule(&who, &id, body.revision, body.change)
            .await?,
    ))
}

async fn cancel_schedule(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Schedule>, ApiError> {
    Ok(Json(state.console.cancel_schedule(&who, &id).await?))
}

async fn issue_token(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<super::response::TokenResponse>, ApiError> {
    let token = state.console.issue_webhook_token(&who, &id).await?;
    Ok(Json(super::response::TokenResponse { token }))
}

async fn revoke_token(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<super::response::RevokeResponse>, ApiError> {
    state.console.revoke_webhook_token(&who, &id).await?;
    Ok(Json(super::response::RevokeResponse { revoked: true }))
}

/// `POST /api/webhooks/:spaceId/tickets`: the space's webhook token or a signed-in member.
async fn webhook(
    State(state): Shared,
    Path(space_id): Path<String>,
    headers: HeaderMap,
    Body(request): Body<WebhookTicket>,
) -> Result<Json<Ticket>, ApiError> {
    let key = match headers.get("idempotency-key") {
        Some(value) => Some(
            value
                .to_str()
                .map_err(|_| DomainError::Validation("invalid Idempotency-Key".to_owned()))?,
        ),
        None => None,
    };
    let credentials = credentials_of(&headers, state.authenticator.proof_header());
    let ticket = match webhook_token(&credentials) {
        Some(token) => {
            state
                .console
                .create_token_ticket(&space_id, token, request, key)
                .await?
        }
        None => {
            let who = state.authenticator.authenticate(&credentials).await?;
            state
                .console
                .create_webhook_ticket(&who, &space_id, request, key)
                .await?
        }
    };
    state.wake.notify_one();
    Ok(Json(ticket))
}

/// The bearer token when it is shaped like a webhook token; anything else is a console credential.
fn webhook_token(credentials: &Credentials) -> Option<String> {
    credentials
        .bearer
        .as_ref()
        .filter(|bearer| bearer.starts_with(WEBHOOK_TOKEN_PREFIX))
        .cloned()
}

async fn transfer(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(body): Body<meepo_server_domain::windows::Handover>,
) -> Result<Json<Schedule>, ApiError> {
    Ok(Json(
        state.console.transfer_schedule(&who, &id, body).await?,
    ))
}
