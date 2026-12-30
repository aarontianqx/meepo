//! The worker WebSocket channel: upgrade, handshake and request handling.

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures::stream::SplitSink;
use futures::{SinkExt, StreamExt};
use meepo_protocol::delta::RunDelta;
use meepo_protocol::error::ErrorReason;
use meepo_protocol::handshake::{Empty, HelloParams, ReadyResult};
use meepo_protocol::jsonrpc::{Frame, RpcError, encode_failure, encode_success};
use meepo_protocol::limits::{FRAME_BYTES, SUBPROTOCOL, WORKER_CHANNEL_PATH};
use meepo_protocol::method::{
    Delta, EventsAppend, Heartbeat, Hello, Notification, PromptPrepare, Ready, Reconcile, Request,
    SessionCompaction, SessionSnapshot, ToolCall,
};
use meepo_server_domain::{LiveDelta, hash_token};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::to_rpc;
use crate::hub::Connection;
use crate::state::AppState;

const OUTBOUND_QUEUE: usize = 256;

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route(WORKER_CHANNEL_PATH, get(upgrade))
        .with_state(state)
}

/// Rejects a missing token before the upgrade; the token itself is verified at `worker.hello`.
async fn upgrade(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let token_hash = hash_token(token);
    ws.protocols([SUBPROTOCOL])
        .max_message_size(FRAME_BYTES)
        .on_upgrade(move |socket| serve_socket(state, socket, token_hash))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// What one socket carries besides the transport: the state its requests act on.
struct Socket {
    token_hash: String,
    out: mpsc::Sender<String>,
    closed: CancellationToken,
    /// Set by a successful `worker.hello`.
    connection: Option<Arc<Connection>>,
    reconciled: bool,
}

async fn serve_socket(state: Arc<AppState>, socket: WebSocket, token_hash: String) {
    let (sink, mut stream) = socket.split();
    let (out, outbound) = mpsc::channel::<String>(OUTBOUND_QUEUE);
    let closed = CancellationToken::new();
    let writer = tokio::spawn(write_frames(sink, outbound, closed.clone()));
    let mut socket = Socket {
        token_hash,
        out,
        closed: closed.clone(),
        connection: None,
        reconciled: false,
    };

    loop {
        let message = tokio::select! {
            () = closed.cancelled() => break,
            message = stream.next() => message,
        };
        let text = match message {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(_)) | Err(_)) | None => break,
            Some(Ok(_)) => continue,
        };
        if !handle_frame(&state, &mut socket, text.as_str()).await {
            break;
        }
    }

    if let Some(connection) = &socket.connection {
        state.hub.detach(connection);
    }
    closed.cancel();
    let _ = writer.await;
}

/// Sends queued frames until the socket closes, then a close frame.
async fn write_frames(
    mut sink: SplitSink<WebSocket, Message>,
    mut outbound: mpsc::Receiver<String>,
    closed: CancellationToken,
) {
    loop {
        let text = tokio::select! {
            () = closed.cancelled() => break,
            text = outbound.recv() => text,
        };
        let Some(text) = text else { break };
        if sink.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
    let frame = CloseFrame {
        code: 1000,
        reason: "closed".into(),
    };
    let _ = sink.send(Message::Close(Some(frame))).await;
}

/// Handles one text frame; false when the socket should close.
async fn handle_frame(state: &Arc<AppState>, socket: &mut Socket, text: &str) -> bool {
    match Frame::parse(text) {
        Err(error) => socket.out.send(encode_failure(None, &error)).await.is_ok(),
        Ok(Frame::Request { id, method, params }) => {
            let frame = match handle_request(state, socket, &method, params).await {
                Ok(result) => encode_success(&id, &result),
                Err(error) => encode_failure(Some(&id), &error),
            };
            let sent = socket.out.send(frame).await.is_ok();
            let superseded = socket
                .connection
                .as_ref()
                .is_some_and(|c| !state.hub.is_current(c));
            sent && !superseded
        }
        Ok(Frame::Notification { method, params }) => {
            if method == Delta::METHOD {
                forward_delta(state, socket, params);
            }
            true
        }
        Ok(Frame::Response { id: None, .. }) => true,
        Ok(Frame::Response {
            id: Some(id),
            outcome,
        }) => {
            if let Some(connection) = &socket.connection {
                connection.peer.resolve(&id, outcome);
            }
            true
        }
    }
}

/// Card delivery matches this authenticated worker to the run before applying a delta.
fn forward_delta(state: &AppState, socket: &Socket, params: Value) {
    let Some(connection) = &socket.connection else {
        return;
    };
    let Ok(delta) = Frame::decode_params::<RunDelta>(params) else {
        return;
    };
    state.live.publish(LiveDelta {
        worker_id: connection.worker_id.clone(),
        run_id: delta.run_id,
        channel: delta.channel,
    });
}

async fn handle_request(
    state: &Arc<AppState>,
    socket: &mut Socket,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    if method == Hello::METHOD {
        return handle_hello(state, socket, params).await;
    }
    let Some(conn) = socket.connection.clone() else {
        return Err(RpcError::new(
            ErrorReason::Unauthorized,
            "send worker.hello first",
        ));
    };
    authorize(state, &socket.token_hash, &conn).await?;
    // A socket must apply the ownership verdict before it can renew or dispatch.
    if !socket.reconciled && method != Reconcile::METHOD
        || socket.reconciled && method == Reconcile::METHOD
        || socket.reconciled && !conn.is_ready() && method != Ready::METHOD
        || conn.is_ready() && method == Ready::METHOD
    {
        return Err(RpcError::new(
            ErrorReason::Conflict,
            "expected hello, reconcile, ready, then run traffic",
        ));
    }
    let result = handle_authenticated(state, &conn, method, params).await?;
    if method == Reconcile::METHOD {
        socket.reconciled = true;
    }
    Ok(result)
}

/// Authenticates the token, checks the build and registers the socket, replacing any
/// older socket of the same worker.
async fn handle_hello(
    state: &Arc<AppState>,
    socket: &mut Socket,
    params: Value,
) -> Result<Value, RpcError> {
    if socket.connection.is_some() {
        return Err(RpcError::new(ErrorReason::Conflict, "already greeted"));
    }
    let hello: HelloParams = Frame::decode_params(params)?;
    let worker_id = hello.worker_id.clone();
    let result = state
        .worker_api
        .hello(&socket.token_hash, hello)
        .await
        .map_err(|e| to_rpc(&e))?;
    socket.connection = Some(state.hub.attach(
        &worker_id,
        socket.out.clone(),
        socket.closed.clone(),
    ));
    encode(&result)
}

/// A request is accepted only from the worker's current socket with a still-valid token.
async fn authorize(state: &AppState, token_hash: &str, conn: &Connection) -> Result<(), RpcError> {
    if !state.hub.is_current(conn) {
        return Err(RpcError::new(
            ErrorReason::Unauthorized,
            "superseded by a newer connection",
        ));
    }
    let valid = state
        .worker_api
        .token_is_valid(token_hash, &conn.worker_id)
        .await
        .map_err(|e| to_rpc(&e))?;
    if !valid {
        conn.peer.closed.cancel();
        return Err(RpcError::new(ErrorReason::Unauthorized, "token revoked"));
    }
    Ok(())
}

async fn handle_authenticated(
    state: &Arc<AppState>,
    conn: &Connection,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    let worker_id = conn.worker_id.as_str();
    let api = &state.worker_api;
    match method {
        meepo_protocol::method::AccessResolve::METHOD => encode(
            &state
                .access
                .resolve(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),
        meepo_protocol::method::AccessCheck::METHOD => encode(
            &state
                .access
                .check(worker_id.into(), decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),
        Reconcile::METHOD => encode(
            &api.reconcile(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),
        Ready::METHOD => {
            decode::<Empty>(params)?;
            conn.mark_ready();
            state.wake.notify_one();
            encode(&ReadyResult { accepted: true })
        }
        meepo_protocol::method::ProcessSync::METHOD => {
            let result = api
                .sync_processes(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?;
            if !result.acknowledged.is_empty() {
                state.wake.notify_one();
            }
            encode(&result)
        }
        Heartbeat::METHOD => encode(
            &api.heartbeat(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),
        meepo_protocol::method::InputPending::METHOD => encode(
            &api.input_pending(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),

        meepo_protocol::method::TakeInput::METHOD => encode(
            &api.take_input(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),
        EventsAppend::METHOD => encode(
            &api.append(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),
        meepo_protocol::method::HistoryResolve::METHOD => encode(
            &api.history_target(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),
        ToolCall::METHOD => encode(
            &api.tool_call(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),
        PromptPrepare::METHOD => encode(
            &api.prepare_prompt(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),
        SessionSnapshot::METHOD => encode(
            &api.session_snapshot(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?,
        ),
        SessionCompaction::METHOD => {
            api.record_compaction(worker_id, decode(params)?)
                .await
                .map_err(|e| to_rpc(&e))?;
            encode(&Empty {})
        }
        other => Err(RpcError::method_not_found(other)),
    }
}

fn decode<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    Frame::decode_params(params)
}

fn encode<T: Serialize>(value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|e| RpcError::internal(e.to_string()))
}
