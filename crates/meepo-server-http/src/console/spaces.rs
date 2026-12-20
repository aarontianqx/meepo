//! Spaces: settings, model choice, binding, usage and the channels that route to them.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use meepo_server_domain::{
    Channel, Identity, ModelChoice, NewSpace, SpaceUpdate, SpaceUsage, SpaceView,
};
use serde::Deserialize;

use crate::error::{ApiError, Body};
use crate::fallout::tell_workers;
use crate::state::AppState;

type Shared = State<Arc<AppState>>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/spaces", get(list).post(create))
        .route("/api/spaces/{id}", get(read).patch(update).delete(remove))
        .route("/api/spaces/{id}/model", put(set_model))
        .route("/api/spaces/{id}/binding", post(switch_binding))
        .route(
            "/api/spaces/{id}/extensions",
            get(extensions).put(bind_extension),
        )
        .route("/api/spaces/{id}/usage", get(usage))
        .route("/api/spaces/{id}/channels", get(channels))
        .route(
            "/api/spaces/{id}/channels/{channel_id}/chats",
            put(bind_chats),
        )
}

async fn list(
    State(state): Shared,
    Extension(who): Extension<Identity>,
) -> Result<Json<Vec<SpaceView>>, ApiError> {
    Ok(Json(state.console.list_spaces(&who).await?))
}

async fn create(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Body(input): Body<NewSpace>,
) -> Result<Json<SpaceView>, ApiError> {
    Ok(Json(state.console.create_space(&who, input).await?))
}

async fn read(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<SpaceView>, ApiError> {
    Ok(Json(state.console.get_space(&id, &who).await?))
}

async fn update(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(update): Body<SpaceUpdate>,
) -> Result<Json<SpaceView>, ApiError> {
    Ok(Json(state.console.update_space(&id, &who, update).await?))
}

async fn remove(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<super::response::DeleteResponse>, ApiError> {
    let fallout = state.console.delete_space(&id, &who).await?;
    tell_workers(&state, &fallout, "space_deleted");
    Ok(Json(super::response::DeleteResponse { deleted: true }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelBody {
    model: Option<ModelChoice>,
}

async fn set_model(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(body): Body<ModelBody>,
) -> Result<Json<SpaceView>, ApiError> {
    Ok(Json(
        state.console.set_space_model(&id, &who, body.model).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct BindingBody {
    worker_id: String,
}

async fn switch_binding(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(body): Body<BindingBody>,
) -> Result<Json<SpaceView>, ApiError> {
    let (space, fallout) = state
        .console
        .switch_binding(&id, &who, &body.worker_id)
        .await?;
    tell_workers(&state, &fallout, "space_rebound");
    Ok(Json(space))
}

async fn extensions(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<meepo_server_domain::extensions::ExtensionView>, ApiError> {
    state.console.require_manager(&id, &who).await?;
    let host = state
        .worker_api
        .extensions
        .as_ref()
        .ok_or_else(|| meepo_core::DomainError::NotFound("extensions".into()))?;
    Ok(Json(host.view(&id).await?))
}
async fn bind_extension(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(input): Body<meepo_server_domain::extensions::BindingInput>,
) -> Result<Json<meepo_server_domain::extensions::ExtensionView>, ApiError> {
    state.console.require_manager(&id, &who).await?;
    let host = state
        .worker_api
        .extensions
        .as_ref()
        .ok_or_else(|| meepo_core::DomainError::NotFound("extensions".into()))?;
    host.update(&id, &who.user_id, input).await?;
    Ok(Json(host.view(&id).await?))
}

async fn usage(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<SpaceUsage>, ApiError> {
    Ok(Json(state.console.space_usage(&id, &who).await?))
}

async fn channels(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<Vec<Channel>>, ApiError> {
    Ok(Json(state.console.space_channels(&id, &who).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ChatsBody {
    chat_ids: Vec<String>,
}

async fn bind_chats(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path((id, channel_id)): Path<(String, String)>,
    Body(body): Body<ChatsBody>,
) -> Result<Json<super::response::BindChatsResponse>, ApiError> {
    state
        .console
        .bind_chats(&id, &who, &channel_id, body.chat_ids)
        .await?;
    Ok(Json(super::response::BindChatsResponse { saved: true }))
}
