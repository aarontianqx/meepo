//! The worker's connection to the server: connect, handshake, serve, reconnect.

use std::convert::Infallible;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use meepo_protocol::dispatch::{DispatchResult, RejectReason, RunDispatchParams};
use meepo_protocol::handshake::{
    Capacity, Empty, HeartbeatParams, HelloParams, ReconcileParams, WorkerOs,
};
use meepo_protocol::jsonrpc::{Frame, RpcError, encode_failure, encode_success};
use meepo_protocol::limits::{BUILD_ID, FRAME_BYTES, SUBPROTOCOL, WORKER_CHANNEL_PATH};
use meepo_protocol::method::{
    Heartbeat, Hello, Notification, Ready, Reconcile, Request, RunAbort, RunDispatch, SessionClose,
};
use meepo_protocol::notice::{RunAbortParams, SessionCloseParams};
use meepo_rpc::{CallError, Peer};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};
use tokio_util::sync::CancellationToken;

use crate::config::WorkerConfig;
use crate::identity::load_or_create_worker_id;
use crate::link::Link;
use crate::media::MediaClient;
use crate::models::ModelProvider;
use crate::registry::Registry;
use crate::run::RunEnv;

const OUTBOUND_QUEUE: usize = 256;

/// How long a shutdown waits for runs to report before closing the connection.
const DRAIN: Duration = Duration::from_secs(5);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Why one connection ended abnormally.
#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    #[error("server build {0} differs from worker {BUILD_ID}, deploy matching builds")]
    Mismatch(String),
    #[error("cannot connect: {0}")]
    Connect(#[from] tungstenite::Error),
    #[error("a request failed: {0}")]
    Call(#[from] CallError),
}

/// A worker: keeps itself connected to the server and runs what it is dispatched.
pub struct Worker {
    config: WorkerConfig,
    worker_id: String,
    link: Arc<Link>,
    registry: Arc<Registry>,
}

impl Worker {
    /// Loads or creates the worker identity under the data directory.
    pub fn new(config: WorkerConfig, models: Arc<dyn ModelProvider>) -> std::io::Result<Worker> {
        let worker_id = load_or_create_worker_id(&config.data_dir)?;
        let link = Arc::new(Link::new());
        let env = RunEnv {
            cli: Arc::new(crate::cli::Broker::new(&config.data_dir)?),
            processes: meepo_tools::processes::Manager::new(config.processes.clone()),
            subagent_tools: config.subagent_tools.clone(),
            child_pool: (config.max_subagents > 0)
                .then(|| meepo_agent::Pool::new(config.max_subagents as usize, 256)),
            model_pool: meepo_agent::Pool::new(
                config.max_model_requests.unwrap_or(config.max_slots) as usize,
                2048,
            ),
            worker_id: worker_id.clone(),
            link: link.clone(),
            models,
            live: config.live.clone(),
            media: Arc::new(
                MediaClient::new(&config.server_url, config.token.clone(), worker_id.clone())
                    .map_err(std::io::Error::other)?,
            ),
            data_dir: config.data_dir.clone(),
            instruction_limits: config.instruction_limits,
            sources: config.sources.clone(),
        };
        let registry = Registry::new(env, config.max_slots);
        Ok(Worker {
            config,
            worker_id,
            link,
            registry,
        })
    }

    pub fn worker_id(&self) -> &str {
        &self.worker_id
    }

    /// Whether the handshake with the server is complete and runs may use the connection.
    pub fn is_connected(&self) -> bool {
        self.link.peer().is_some()
    }

    /// How many runs the worker holds, including those waiting to report their last event.
    pub fn active_run_count(&self) -> usize {
        self.registry.run_ids().len()
    }

    /// Serves until `shutdown` is cancelled, then lets the runs report and closes.
    pub async fn run(&self, shutdown: CancellationToken) -> std::io::Result<()> {
        self.registry.cli().prepare().await?;
        let mut cli = pin!(self.registry.cli().start()?);
        let mut connections = pin!(self.connect_forever());
        tokio::select! {
            never = &mut cli => match never {},
            never = &mut connections => match never {},
            () = shutdown.cancelled() => {}
        }
        self.registry.begin_drain();
        // The connection stays up meanwhile so the runs can report.
        let _ = tokio::time::timeout(DRAIN, async {
            tokio::select! {
                never = &mut connections => match never {},
                () = self.registry.wait_idle() => {}
            }
        })
        .await;
        Ok(())
    }

    async fn connect_forever(&self) -> Infallible {
        let mut delay = self.config.reconnect_initial;
        loop {
            if let Err(error) = self.connection(&mut delay).await {
                tracing::warn!(%error, "connection to the server ended");
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(self.config.reconnect_max);
        }
    }

    /// One connection from upgrade to close; `delay` is reset once the handshake succeeded.
    async fn connection(&self, delay: &mut Duration) -> Result<(), ConnectionError> {
        let socket = self.open_socket().await?;
        let (sink, stream) = socket.split();
        let (out, outbound) = mpsc::channel::<String>(OUTBOUND_QUEUE);
        let closed = CancellationToken::new();
        let peer = Arc::new(Peer::new(out, closed.clone()));
        let writer = tokio::spawn(write_frames(sink, outbound, closed.clone()));
        let reader = tokio::spawn(read_frames(self.registry.clone(), peer.clone(), stream));

        let outcome = self.serve(&peer, delay).await;

        closed.cancel();
        self.link.disconnect();
        reader.abort();
        writer.abort();
        let _ = reader.await;
        let _ = writer.await;
        outcome
    }

    async fn open_socket(&self) -> Result<Socket, tungstenite::Error> {
        let url = format!("{}{WORKER_CHANNEL_PATH}", self.config.server_url);
        let mut request = url.into_client_request()?;
        let headers = request.headers_mut();
        let bearer = format!("Bearer {}", self.config.token);
        headers.insert(
            "Authorization",
            HeaderValue::from_str(&bearer)
                .map_err(|error| tungstenite::Error::HttpFormat(error.into()))?,
        );
        headers.insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static(SUBPROTOCOL),
        );
        let socket_config = WebSocketConfig::default().max_message_size(Some(FRAME_BYTES));
        let (socket, _) = connect_async_with_config(request, Some(socket_config), false).await?;
        Ok(socket)
    }

    /// The handshake, then heartbeats until the connection closes.
    async fn serve(&self, peer: &Arc<Peer>, delay: &mut Duration) -> Result<(), ConnectionError> {
        let hello = peer.request::<Hello>(&self.hello_params()).await?;
        if hello.version != BUILD_ID {
            return Err(ConnectionError::Mismatch(hello.version));
        }
        let local_sessions = self.registry.local_sessions();
        let reconcile = ReconcileParams {
            local_sessions,
            active: self.registry.active(),
            recently_finished: self.registry.recently_finished(),
        };
        let sent = tokio::time::Instant::now();
        let verdict = peer.request::<Reconcile>(&reconcile).await?;
        self.registry.abort_runs(&verdict.invalid);
        for id in verdict.retired_sessions {
            self.registry.close_session(&id);
        }
        self.registry.tighten(sent, verdict.remaining_ms);
        self.registry.renew(sent, verdict.leases_ms);
        peer.request::<Ready>(&Empty {}).await?;
        self.link.connect(peer.clone());
        *delay = self.config.reconnect_initial;

        tokio::select! {
            r=self.sync_processes(peer)=>r,
            r=self.heartbeats(peer,hello.heartbeat_sec)=>r,
        }
    }

    async fn sync_processes(&self, peer: &Peer) -> Result<(), ConnectionError> {
        let manager = self.registry.processes();
        let mut adapters = Some(self.registry.cli().inventory());
        let mut last_check = tokio::time::Instant::now();
        let mut previous = Vec::new();
        let mut recheck = false;
        let mut last = tokio::time::Instant::now();
        loop {
            if adapters.is_some() || last_check.elapsed() >= Duration::from_secs(3) {
                let grants = manager.reconcile_grants(&[]);
                if adapters.is_some() || !grants.is_empty() {
                    let request = meepo_protocol::tool::AccessCheck {
                        grants,
                        adapters: adapters
                            .take()
                            .unwrap_or_else(|| self.registry.cli().inventory()),
                    };
                    let revoked = peer
                        .request::<meepo_protocol::method::AccessCheck>(&request)
                        .await?;
                    manager.reconcile_grants(&revoked);
                }
                last_check = tokio::time::Instant::now();
            }
            let report = self.registry.report();
            if previous != report.processes
                || (recheck && !report.processes.is_empty())
                || !report.notify.is_empty()
                || (report.processes.iter().any(|p| p.status.live())
                    && last.elapsed() >= Duration::from_secs(15))
            {
                let result = peer
                    .request::<meepo_protocol::method::ProcessSync>(&report)
                    .await?;
                manager.apply(result);
                previous = report.processes;
                last = tokio::time::Instant::now();
            }
            recheck = tokio::select! {
                ()=manager.recheck.notified()=>true,
                ()=tokio::time::sleep(Duration::from_secs(1))=>false,
            };
        }
    }
    async fn heartbeats(&self, peer: &Peer, heartbeat_sec: u32) -> Result<(), ConnectionError> {
        let mut ticker =
            tokio::time::interval(Duration::from_secs(u64::from(heartbeat_sec.max(1))));
        loop {
            tokio::select! {
                () = peer.closed.cancelled() => return Ok(()),
                _ = ticker.tick() => {}
            }
            let params = HeartbeatParams {
                active_processes: self.registry.processes().active(),
                active_slots: self.registry.active_slots(),
                cleanup_warnings: self.registry.warnings(),
                extension_failures: self.config.live.failures(),
                active_run_ids: self.registry.run_ids(),
            };
            let sent = tokio::time::Instant::now();
            let renewed = peer.request::<Heartbeat>(&params).await?;
            if params
                .active_run_ids
                .iter()
                .any(|id| !renewed.contains_key(id) && self.registry.is_executing(id))
            {
                // Only a new handshake can recover an expired lease or fence a lost abort.
                return Ok(());
            }
            self.registry.renew(sent, renewed);
        }
    }

    fn hello_params(&self) -> HelloParams {
        HelloParams {
            worker_id: self.worker_id.clone(),
            hostname: self.config.hostname.clone(),
            os: if cfg!(target_os = "macos") {
                WorkerOs::Darwin
            } else {
                WorkerOs::Linux
            },
            arch: std::env::consts::ARCH.to_owned(),
            tags: self.config.tags.clone(),
            capacity: Capacity {
                max_slots: self.config.max_slots,
            },
            version: BUILD_ID.to_owned(),
            features: vec![],
        }
    }
}

/// Sends queued frames until the socket closes, then a close frame.
async fn write_frames(
    mut sink: SplitSink<Socket, Message>,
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
    let _ = sink.close().await;
}

/// Routes incoming frames until the socket closes, then closes the peer.
async fn read_frames(registry: Arc<Registry>, peer: Arc<Peer>, mut stream: SplitStream<Socket>) {
    loop {
        let message = tokio::select! {
            () = peer.closed.cancelled() => break,
            message = stream.next() => message,
        };
        let text = match message {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(_)) | Err(_)) | None => break,
            Some(Ok(_)) => continue,
        };
        match Frame::parse(text.as_str()) {
            Ok(Frame::Response {
                id: Some(id),
                outcome,
            }) => peer.resolve(&id, outcome),
            Ok(Frame::Request { id, method, params }) => {
                let frame = match answer(&registry, &method, params) {
                    Ok(result) => encode_success(&id, &result),
                    Err(error) => encode_failure(Some(&id), &error),
                };
                let _ = peer.send_text(frame).await;
            }
            Ok(Frame::Notification { method, params }) => notice(&registry, &method, params),
            Ok(Frame::Response { id: None, .. }) | Err(_) => {}
        }
    }
    peer.closed.cancel();
}

/// Answers a request of the server; dispatch or stop a specific managed process.
fn answer(
    registry: &Arc<Registry>,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, RpcError> {
    if method == meepo_protocol::method::ProcessStop::METHOD {
        let stop = Frame::decode_params::<meepo_protocol::process::Stop>(params)?;
        return Ok(serde_json::Value::Bool(
            registry.processes().stop(&stop.process_id, &stop.run_id),
        ));
    }
    if method != RunDispatch::METHOD {
        return Err(RpcError::method_not_found(method));
    }
    let result = match Frame::decode_params::<RunDispatchParams>(params) {
        Ok(dispatch) => registry.dispatch(dispatch),
        Err(error) => DispatchResult::Rejected {
            reason: RejectReason::Invalid,
            message: error.message,
        },
    };
    serde_json::to_value(result).map_err(|error| RpcError::internal(error.to_string()))
}

/// Applies a notification of the server; unknown or malformed ones are ignored.
fn notice(registry: &Registry, method: &str, params: serde_json::Value) {
    if method == RunAbort::METHOD {
        if let Ok(abort) = Frame::decode_params::<RunAbortParams>(params) {
            registry.abort_runs(&[abort.run_id]);
        }
    } else if method == SessionClose::METHOD
        && let Ok(close) = Frame::decode_params::<SessionCloseParams>(params)
    {
        registry.close_session(&close.session_id);
    }
}
