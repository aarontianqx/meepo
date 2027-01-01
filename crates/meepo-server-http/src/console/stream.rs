//! The live transcript: one-time grants and the console WebSocket that follows a session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::response::Response;
use axum::routing::get;
use meepo_server_domain::{Identity, generate_token};
use serde::Deserialize;

use crate::console::sessions::EVENTS_PAGE;
use crate::state::AppState;

/// How long a stream grant stays valid.
const GRANT_TTL_MS: i64 = 30_000;
const POLL: Duration = Duration::from_millis(250);
/// The WebSocket close code for a policy violation.
const POLICY: u16 = 1008;

struct Grant {
    space: String,
    session: Option<String>,
    generation: String,
    who: Identity,
    expires_at: i64,
}

/// One-time grants that let a browser open the stream without an identity header, which a
/// WebSocket cannot carry.
#[derive(Default)]
pub struct StreamGrants {
    grants: Mutex<HashMap<String, Grant>>,
}

impl StreamGrants {
    pub fn issue(
        &self,
        space: &str,
        session: Option<String>,
        who: Identity,
        generation: String,
        now: i64,
    ) -> String {
        let token = generate_token();
        let mut grants = self.lock();
        grants.retain(|_, grant| grant.expires_at > now);
        grants.insert(
            token.clone(),
            Grant {
                space: space.to_owned(),
                session,
                generation,
                who,
                expires_at: now + GRANT_TTL_MS,
            },
        );
        token
    }

    /// Consumes the token; `None` when unknown, used or expired.
    fn take(&self, token: &str, now: i64) -> Option<Grant> {
        self.lock()
            .remove(token)
            .filter(|grant| grant.expires_at > now)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Grant>> {
        self.grants.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/ws/console/{token}", get(upgrade))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamQuery {
    after_seq: Option<String>,
}

async fn upgrade(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    Query(query): Query<StreamQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| follow(state, socket, token, query.after_seq))
}

async fn follow(state: Arc<AppState>, mut socket: WebSocket, token: String, after: Option<String>) {
    let Some(grant) = state.grants.take(&token, state.clock.now_ms()) else {
        close(&mut socket, "expired stream grant").await;
        return;
    };
    let Ok(mut seq) = after.as_deref().unwrap_or("0").parse::<u64>() else {
        close(&mut socket, "invalid sequence").await;
        return;
    };
    let mut ticker = tokio::time::interval(POLL);
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if !state.authenticator.current(&grant.who).await {
                    close(&mut socket,"login ended").await;
                    return;
                }
                let membership = state.console.stream_generation(&grant.space, &grant.who).await;
                if !matches!(membership, Ok(generation) if generation == grant.generation) {
                    close(&mut socket,"membership changed").await;
                    return;
                }
                let events = match &grant.session {
                    Some(id) => state.console
                        .session_events(&grant.who, id, seq, EVENTS_PAGE).await
                        .map(|list| list.into_iter().map(|e| (e.seq, serde_json::json!(e))).collect::<Vec<_>>()),
                    None => state.console
                        .session_changes(&grant.who, &grant.space, seq as i64).await
                        .map(|list| list.into_iter().map(|e| (e.revision as u64, serde_json::json!(e))).collect()),
                };
                let Ok(events) = events else {
                    close(&mut socket, "session access ended").await;
                    return;
                };
                for (next, event) in events {
                    seq = next;
                    if socket.send(Message::Text(event.to_string().into())).await.is_err() {
                        return;
                    }
                }
            }
            incoming = socket.recv() => match incoming {
                None | Some(Err(_) | Ok(Message::Close(_))) => return,
                Some(Ok(_)) => {}
            },
        }
    }
}

async fn close(socket: &mut WebSocket, reason: &'static str) {
    let frame = CloseFrame {
        code: POLICY,
        reason: reason.into(),
    };
    let _ = socket.send(Message::Close(Some(frame))).await;
}
