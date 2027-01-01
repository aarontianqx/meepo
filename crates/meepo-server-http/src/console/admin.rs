//! Administrator registries: providers, models, global instructions and channels. The model
//! options list is open to every signed-in user.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch};
use axum::{Extension, Json, Router};
use meepo_server_domain::{
    Channel, ChannelInput, ChannelPatch, Identity, ModelInput, ModelOption, ProviderInput,
    ProviderKeyInput, ProviderView,
};
use serde::{Deserialize, Serialize};

use crate::error::{ApiError, Body};
use crate::state::AppState;

type Shared = State<Arc<AppState>>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/providers", get(list_providers).put(save_provider))
        .route("/api/spaces/{space}/providers", get(space_providers))
        .route(
            "/api/spaces/{space}/providers/{id}/key",
            axum::routing::put(save_key).delete(remove_key),
        )
        .route("/api/providers/{id}", delete(delete_provider))
        .route("/api/models", get(list_models).put(save_model))
        .route("/api/models/{id}", delete(delete_model))
        .route("/api/model-options", get(model_options))
        .route(
            "/api/settings/instructions",
            get(get_instructions).put(set_instructions),
        )
        .route("/api/channels", get(list_channels).post(create_channel))
        .route(
            "/api/channels/{id}",
            patch(update_channel).delete(delete_channel),
        )
}

async fn list_providers(
    State(state): Shared,
    Extension(who): Extension<Identity>,
) -> Result<Json<Vec<ProviderView>>, ApiError> {
    Ok(Json(state.console.list_providers(&who).await?))
}

async fn space_providers(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(space): Path<String>,
) -> Result<Json<Vec<ProviderView>>, ApiError> {
    Ok(Json(state.console.space_providers(&who, &space).await?))
}

async fn save_key(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path((space, id)): Path<(String, String)>,
    Body(input): Body<ProviderKeyInput>,
) -> Result<Json<bool>, ApiError> {
    state
        .console
        .set_provider_key(&who, &space, &id, Some(input))
        .await?;
    Ok(Json(true))
}

async fn remove_key(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path((space, id)): Path<(String, String)>,
) -> Result<Json<bool>, ApiError> {
    state
        .console
        .set_provider_key(&who, &space, &id, None)
        .await?;
    Ok(Json(true))
}

async fn save_provider(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Body(input): Body<ProviderInput>,
) -> Result<Json<ProviderView>, ApiError> {
    Ok(Json(state.console.upsert_provider(&who, input).await?))
}

async fn delete_provider(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<super::response::DeleteResponse>, ApiError> {
    state.console.delete_provider(&who, &id).await?;
    Ok(Json(super::response::DeleteResponse { deleted: true }))
}

async fn list_models(
    State(state): Shared,
    Extension(who): Extension<Identity>,
) -> Result<Json<Vec<ModelOption>>, ApiError> {
    state.console.require_admin(&who)?;
    Ok(Json(state.console.list_models().await?))
}

async fn model_options(State(state): Shared) -> Result<Json<Vec<ModelOption>>, ApiError> {
    Ok(Json(state.console.list_models().await?))
}

async fn save_model(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Body(input): Body<ModelInput>,
) -> Result<Json<ModelOption>, ApiError> {
    Ok(Json(state.console.upsert_model(&who, input).await?))
}

async fn delete_model(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<super::response::DeleteResponse>, ApiError> {
    state.console.delete_model(&who, &id).await?;
    Ok(Json(super::response::DeleteResponse { deleted: true }))
}

#[derive(schemars::JsonSchema, Serialize, Deserialize)]
pub(super) struct Instructions {
    instructions: String,
}

async fn get_instructions(
    State(state): Shared,
    Extension(who): Extension<Identity>,
) -> Result<Json<Instructions>, ApiError> {
    let instructions = state.console.global_instructions(&who).await?;
    Ok(Json(Instructions { instructions }))
}

async fn set_instructions(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Body(body): Body<Instructions>,
) -> Result<Json<Instructions>, ApiError> {
    let instructions = state
        .console
        .set_global_instructions(&who, &body.instructions)
        .await?;
    Ok(Json(Instructions { instructions }))
}

async fn list_channels(
    State(state): Shared,
    Extension(who): Extension<Identity>,
) -> Result<Json<Vec<Channel>>, ApiError> {
    Ok(Json(state.console.list_channels(&who).await?))
}

async fn create_channel(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Body(input): Body<ChannelInput>,
) -> Result<(StatusCode, Json<Channel>), ApiError> {
    let channel = state.console.create_channel(&who, input).await?;
    Ok((StatusCode::CREATED, Json(channel)))
}

async fn update_channel(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(patch): Body<ChannelPatch>,
) -> Result<Json<Channel>, ApiError> {
    Ok(Json(state.console.update_channel(&who, &id, patch).await?))
}

async fn delete_channel(
    State(state): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<super::response::DeleteResponse>, ApiError> {
    state.console.delete_channel(&who, &id).await?;
    Ok(Json(super::response::DeleteResponse { deleted: true }))
}
