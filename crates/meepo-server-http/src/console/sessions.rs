//! Sessions, their transcript, turns and run control.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use meepo_core::{RunView, Session, SessionEvent, StoredEvent};
use meepo_server_domain::{
    Identity, PostedTurn, SessionFilter, SessionItem, SessionPage, SpaceOverview,
};
use serde::Deserialize;

use crate::error::{ApiError, Body};
use crate::fallout::{abort_on_worker, tell_workers};
use crate::state::AppState;

type Shared = State<Arc<AppState>>;

/// The page size of the transcript; the console pages until a short page.
pub const EVENTS_PAGE: u32 = 500;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/spaces/{space}/windows", get(windows))
        .route(
            "/api/spaces/{space}/windows/{id}/{revision}",
            post(change_window),
        )
        .route("/api/sessions", get(list).post(open))
        .route("/api/spaces/{id}/overview", get(overview))
        .route("/api/spaces/{id}/session-stream-token", post(list_token))
        .route("/api/sessions/{id}", get(read))
        .route("/api/sessions/{id}/events", get(events))
        .route("/api/sessions/{id}/runs", get(runs))
        .route("/api/sessions/{id}/turns", post(post_turn))
        .route("/api/sessions/{id}/mailbox", post(post_note))
        .route("/api/sessions/{id}/runs/{run_id}/abort", post(abort))
        .route("/api/sessions/{id}/close", post(close))
        .route("/api/sessions/{id}/stream-token", post(stream_token))
        .route("/api/runs/{id}", get(read_run))
        .route("/api/runs/{id}/events", get(run_events))
        .route("/api/runs/{id}/activity", get(activity))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    space_id: String,
    closed: Option<bool>,
    source: Option<String>,
    search: Option<String>,
    before: Option<i64>,
    after_id: Option<String>,
}

async fn list(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Query(query): Query<ListQuery>,
) -> Result<Json<SessionPage>, ApiError> {
    Ok(Json(
        state
            .console
            .list_sessions(
                &who,
                &query.space_id,
                SessionFilter {
                    closed: query.closed.unwrap_or(false),
                    source: query.source,
                    search: query.search,
                    before: query.before,
                    after_id: query.after_id,
                },
            )
            .await?,
    ))
}

async fn overview(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<SpaceOverview>, ApiError> {
    Ok(Json(state.console.overview(&who, &id).await?))
}

async fn list_token(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<super::response::TokenResponse>, ApiError> {
    let generation = state.console.stream_generation(&id, &who).await?;
    let token = state
        .grants
        .issue(&id, None, who, generation, state.clock.now_ms());
    Ok(Json(super::response::TokenResponse { token }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct OpenBody {
    #[serde(default)]
    private: bool,
    space_id: String,
}

async fn open(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Body(body): Body<OpenBody>,
) -> Result<Json<Session>, ApiError> {
    Ok(Json(
        state
            .console
            .open_session(&who, &body.space_id, body.private)
            .await?,
    ))
}

async fn read(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<SessionItem>, ApiError> {
    Ok(Json(state.console.session_item(&who, &id).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventsQuery {
    after_seq: Option<u64>,
}

async fn events(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Query(query): Query<EventsQuery>,
) -> Result<Json<Vec<SessionEvent>>, ApiError> {
    let after = query.after_seq.unwrap_or(0);
    Ok(Json(
        state
            .console
            .session_events(&who, &id, after, EVENTS_PAGE)
            .await?,
    ))
}

async fn runs(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Vec<RunView>>, ApiError> {
    let runs = state.console.session_runs(&who, &id).await?;
    Ok(Json(runs.into_iter().map(RunView::from).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnBody {
    prompt: String,
}

async fn post_turn(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(body): Body<TurnBody>,
) -> Result<Json<PostedTurn>, ApiError> {
    let posted = state.console.post_user_turn(&who, &id, body.prompt).await?;
    state.wake.notify_one();
    Ok(Json(posted))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteBody {
    content: String,
    #[serde(default, rename = "syncReply")]
    sync_reply: bool,
}

async fn post_note(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(body): Body<NoteBody>,
) -> Result<Json<PostedTurn>, ApiError> {
    let posted = state
        .console
        .post_console_note(&who, &id, body.content, body.sync_reply)
        .await?;
    state.wake.notify_one();
    Ok(Json(posted))
}

async fn abort(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path((id, run_id)): Path<(String, String)>,
) -> Result<Json<super::response::AbortResponse>, ApiError> {
    let outcome = state.console.abort_run(&who, &id, &run_id).await?;
    if let Some(worker_id) = &outcome.worker_id {
        abort_on_worker(&state, worker_id, &run_id, "aborted");
    }
    state.wake.notify_one();
    Ok(Json(super::response::AbortResponse {
        interrupted: outcome.interrupted,
    }))
}

async fn close(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Session>, ApiError> {
    let (session, fallout) = state.console.close_session(&who, &id).await?;
    tell_workers(&state, &fallout, "session_closed");
    Ok(Json(session))
}

async fn stream_token(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<super::response::TokenResponse>, ApiError> {
    let space = state.console.session_for(&who, &id).await?.space_id;
    let generation = state.console.stream_generation(&space, &who).await?;
    let token = state
        .grants
        .issue(&space, Some(id), who, generation, state.clock.now_ms());
    Ok(Json(super::response::TokenResponse { token }))
}

async fn read_run(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<RunView>, ApiError> {
    Ok(Json(state.console.run_for(&who, &id).await?.into()))
}

async fn run_events(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Vec<StoredEvent>>, ApiError> {
    Ok(Json(state.console.run_events(&who, &id).await?))
}

/// Only bounded diagnostics may cross this projection.
#[derive(serde::Serialize, schemars::JsonSchema, serde::Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RunActivity {
    Subagent {
        progress: meepo_protocol::events::ChildActivity,
    },
    RunMetric {
        activity: meepo_protocol::events::Activity,
        measurement: meepo_protocol::events::Measurement,
    },
}

async fn activity(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Vec<RunActivity>>, ApiError> {
    let events = state.console.run_events(&who, &id).await?;
    Ok(Json(
        events
            .into_iter()
            .filter_map(|e| serde_json::from_value(e.event).ok())
            .collect(),
    ))
}

use meepo_server_domain::windows::{WindowChange, WindowInfo};
async fn windows(
    State(s): Shared,
    Extension(who): Extension<Identity>,
    Path(space): Path<String>,
) -> Result<Json<Vec<WindowInfo>>, ApiError> {
    Ok(Json(s.console.windows(&who, &space, None).await?.0))
}
async fn change_window(
    State(s): Shared,
    Extension(who): Extension<Identity>,
    Path((space, id, revision)): Path<(String, String, i64)>,
    Body(change): Body<WindowChange>,
) -> Result<Json<Vec<WindowInfo>>, ApiError> {
    let (items, fallout) = s
        .console
        .windows(&who, &space, Some((id, revision, change)))
        .await?;
    tell_workers(&s, &fallout, "window_archived");
    Ok(Json(items))
}
