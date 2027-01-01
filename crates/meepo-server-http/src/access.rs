//! Personal sessions are separate from console credentials. No identity is read from JSON.
use crate::{error::ApiError, state::AppState};
use axum::{
    Extension, Json, Router,
    extract::{FromRequest, Path, Request, State},
    http::HeaderMap,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use meepo_server_domain::{Identity, access::*};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
type Shared = State<Arc<AppState>>;
type Reply = std::result::Result<Json<Value>, ApiError>;
// Reverse proxies may consume Authorization and authenticate via cookies.
// Neither is evidence of an IM login, even on a trusted proxy.
fn personal_session(h: &HeaderMap) -> Result<String> {
    let mut values = h.get_all("x-meepo-personal-session").iter();
    let value = values
        .next()
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .ok_or_else(denied)?;
    if values.next().is_some() {
        return Err(denied());
    }
    Ok(value.to_owned())
}

// Generic JSON errors can quote rejected input. Never reflect any part of
// a credential-bearing request in the response.
struct Body<T>(T);
impl<S: Send + Sync, T: serde::de::DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = ApiError;
    async fn from_request(req: Request, state: &S) -> std::result::Result<Self, Self::Rejection> {
        let Json(body) = Json::<T>::from_request(req, state)
            .await
            .map_err(|_| ApiError(invalid()))?;
        Ok(Self(body))
    }
}

async fn private_response(request: Request, next: Next) -> std::result::Result<Response, ApiError> {
    if request.uri().query().is_some() {
        return Err(ApiError(invalid()));
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

pub fn public(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/personal-api/start", post(start))
        .route("/personal-api/poll", post(poll))
        .route("/personal-api/end", post(end))
        .route("/personal-api/accounts", get(mine).post(update))
        .route("/personal-api/oauth", post(complete))
        .layer(axum::extract::DefaultBodyLimit::max(16384))
        .layer(middleware::from_fn(private_response))
        .with_state(state)
}
pub fn admin() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/me/association", get(association).post(associate))
        .route("/api/spaces/{id}/identity", get(dashboard).post(configure))
        .layer(axum::extract::DefaultBodyLimit::max(16384))
        .layer(middleware::from_fn(private_response))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    link: String,
}
async fn start(State(s): Shared, Body(b): Body<Link>) -> Reply {
    let (id, code, proof) = s.access.challenge(&b.link).await?;
    Ok(Json(json!({"id":id,"code":code,"proof":proof})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    id: String,
    proof: String,
}
async fn poll(State(s): Shared, Body(b): Body<Proof>) -> Reply {
    Ok(Json(
        json!({"session":s.access.poll(&b.id,&b.proof).await?}),
    ))
}
async fn end(State(s): Shared, h: HeaderMap) -> Reply {
    s.access.logout(&personal_session(&h)?).await;
    Ok(Json(json!({})))
}
async fn mine(State(s): Shared, h: HeaderMap) -> std::result::Result<Json<Dashboard>, ApiError> {
    let actor = s.access.user(&personal_session(&h)?).await?;
    Ok(Json(s.access.dashboard(actor).await?))
}
async fn update(State(s): Shared, h: HeaderMap, Body(c): Body<Change>) -> Reply {
    let key = personal_session(&h)?;
    let actor = s.access.user(&key).await?;
    let url = s.access.change(actor, c, &key).await?;
    Ok(Json(json!({"url":url})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Callback {
    code: String,
    state: String,
}
async fn complete(State(s): Shared, h: HeaderMap, Body(b): Body<Callback>) -> Reply {
    let key = personal_session(&h)?;
    let actor = s.access.user(&key).await?;
    s.access.complete(actor, &key, &b.state, &b.code).await?;
    Ok(Json(json!({})))
}
fn login(who: Identity) -> Result<VerifiedIdentity> {
    Ok(VerifiedIdentity {
        principal: who.user_id,
        generation: who.generation.ok_or_else(denied)?,
    })
}
async fn association(State(s): Shared, h: HeaderMap, Extension(who): Extension<Identity>) -> Reply {
    let actor = s.access.user(&personal_session(&h)?).await?;
    let display_name = who.display_name.clone();
    let login = login(who)?;
    Ok(Json(
        json!({"linked":actor.owner==login.principal,"principal":login.principal,"displayName":display_name}),
    ))
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Association {
    Start { unlink: bool, principal: String },
    Finish { id: String, proof: String },
}
async fn associate(
    State(s): Shared,
    h: HeaderMap,
    Extension(who): Extension<Identity>,
    Body(request): Body<Association>,
) -> Reply {
    let session = personal_session(&h)?;
    let actor = s.access.user(&session).await?;
    let login = login(who)?;
    if s.console.is_admin(&actor.owner) && actor.owner != login.principal {
        return Err(denied().into());
    }
    let reply = match request {
        Association::Start { unlink, principal } => {
            if principal != login.principal {
                return Err(denied().into());
            }
            let (id, code, proof) = s.access.associate_start(&session, login, unlink).await?;
            json!({"id":id,"code":code,"proof":proof})
        }
        Association::Finish { id, proof } => {
            json!({"done":s.access.associate_finish(&session,login,&id,&proof).await?})
        }
    };
    Ok(Json(reply))
}
async fn dashboard(
    State(s): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
) -> std::result::Result<Json<Dashboard>, ApiError> {
    s.console.require_owner(&id, &who).await?;
    Ok(Json(
        s.access.dashboard(Actor::manager(id, who.user_id)).await?,
    ))
}
async fn configure(
    State(s): Shared,
    Extension(who): Extension<Identity>,
    Path(id): Path<String>,
    Body(c): Body<Change>,
) -> Reply {
    s.console.require_owner(&id, &who).await?;
    if matches!(c, Change::OAuth { .. } | Change::Cancel) {
        return Err(ApiError(denied()));
    }
    s.access
        .change(Actor::manager(id, who.user_id), c, "")
        .await?;
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gateway_credentials_are_separate_from_personal_login() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            axum::http::HeaderValue::from_static("Bearer gateway"),
        );
        assert!(personal_session(&headers).is_err());
        headers.insert(
            "x-meepo-personal-session",
            axum::http::HeaderValue::from_static("personal"),
        );
        assert_eq!(personal_session(&headers).as_deref().ok(), Some("personal"));
        headers.append(
            "x-meepo-personal-session",
            axum::http::HeaderValue::from_static("second"),
        );
        assert!(personal_session(&headers).is_err());
    }
}
