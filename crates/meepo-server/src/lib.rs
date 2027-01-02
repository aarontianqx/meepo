//! Wires the store, the domain services and the transports into a running server.

mod authentication;
mod events;
mod extensions;
mod identity;
pub use identity::doctor as identity_doctor;
use std::net::SocketAddr;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use meepo_core::{Clock, SystemClock};
use meepo_server_domain::{
    AskUserQuestion, ConsoleApi, Housekeeping, ImSend, ImService, MediaService, MemoryService,
    Orchestration, Platforms, QuestionService, ScheduleService, ServerTools, WebhookService,
    WorkerApi,
};
use meepo_server_http::{
    ADMIN_USER, AppState, HeaderAuthenticator, Services, router, serve, spawn_background,
};
pub use meepo_server_store::SecretKey;
use meepo_server_store::{OpenError, PgStore};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const QUESTION_SWEEP_EVERY: Duration = Duration::from_secs(5);

/// What the server needs to start.
pub struct Config {
    pub database_url: String,
    pub listen: SocketAddr,
    /// Deployment-owned extension manifest, watched for atomic replacements.
    pub extensions_config: Option<PathBuf>,
    /// A bearer token that signs in as the `admin` user.
    pub admin_token: Option<String>,
    /// Trusts `x-meepo-user-id` / `x-meepo-user-name` as the caller's identity. For a trusted
    /// proxy or local development only: anyone who can reach the server can claim any user.
    pub allow_header_identity: bool,
    /// Users with global administrator rights (providers, models, channels, instructions).
    pub admin_user_ids: Vec<String>,
    /// The built console SPA (`apps/meepo-console/dist`) to serve at `/`.
    pub console_dist: Option<PathBuf>,
    /// Encrypts the credentials stored in the database (`MEEPO_SECRET_KEY`).
    pub secret_key: SecretKey,
    /// Offers the `echo` tool, which exercises idempotent tool calls in tests.
    pub echo_tool: bool,
    /// Seconds between worker heartbeats; a run lease lasts three of them.
    pub recovery_seconds: u32,
    pub heartbeat_sec: u32,
    pub memory_limit: Option<u32>,
    pub turn_timeout_seconds: Option<u32>,
    pub ticket_timeout_seconds: u32,
    /// Where the Feishu OpenAPI lives; the real one when absent. Tests point it at a fake.
    pub feishu_base_url: Option<String>,
    /// How often the console's channels are read again; edits take effect within it.
    pub feishu_rescan: Duration,
}

/// Why the server could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Extensions(#[from] meepo_extensions::Error),
    #[error("cannot open the database: {0}")]
    Database(#[from] OpenError),
    #[error("cannot listen: {0}")]
    Listen(#[from] std::io::Error),
    #[error("{0}")]
    Config(&'static str),
}

/// A started server; dropping it does not stop it, call [`RunningServer::stop`].
pub struct RunningServer {
    pub addr: SocketAddr,
    shutdown: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
}

impl RunningServer {
    /// Stops accepting connections and ends the background loops.
    pub async fn stop(self) {
        self.shutdown.cancel();
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// Starts the server on the wall clock.
pub async fn start(config: Config) -> Result<RunningServer, StartError> {
    start_with_clock(config, Arc::new(SystemClock)).await
}

/// Starts the server with an injected clock, so lease behaviour can be driven deterministically.
pub async fn start_with_clock(
    config: Config,
    clock: Arc<dyn Clock>,
) -> Result<RunningServer, StartError> {
    let login = std::env::var_os("MEEPO_AUTHENTICATOR");
    if login.is_some() && (config.admin_token.is_some() || config.allow_header_identity) {
        return Err(StartError::Config("choose one authentication mode"));
    }
    if login.is_none() && config.admin_token.is_none() && !config.allow_header_identity {
        return Err(StartError::Config(
            "no way to sign in: configure an authenticator, admin token or development header identity",
        ));
    }

    let store = Arc::new(
        PgStore::open(&config.database_url, config.secret_key)
            .await?
            .with_recovery(config.recovery_seconds)
            .with_memory_limit(config.memory_limit)
            .with_timeouts(config.turn_timeout_seconds, config.ticket_timeout_seconds),
    );
    let memory = Arc::new(MemoryService::new(store.clone(), clock.clone()));
    let schedules = Arc::new(ScheduleService::new(store.clone(), clock.clone()));
    let webhooks = Arc::new(WebhookService::new(store.clone(), clock.clone()));
    let orchestration = Arc::new(Orchestration::new(
        store.clone(),
        schedules.clone(),
        clock.clone(),
    ));
    let wake = Arc::new(Notify::new());
    let platforms = Arc::new(Platforms::default());
    let questions = Arc::new(QuestionService::new(
        store.clone(),
        platforms.clone(),
        wake.clone(),
        clock.clone(),
    ));
    let mut tools = ServerTools::standard(memory.clone(), orchestration);
    tools.register(Arc::new(ImSend::new(
        store.clone(),
        platforms.clone(),
        clock.clone(),
    )));
    tools.register(Arc::new(AskUserQuestion(questions.clone())));
    if config.echo_tool {
        tools = tools.with_echo();
    }
    let host =
        extensions::Host::new(config.extensions_config, store.clone(), clock.clone()).await?;
    let mut worker_api = WorkerApi::new(store.clone(), clock.clone(), tools, config.heartbeat_sec);
    worker_api.extensions = Some(host.clone());
    let event_host = if let Some(path) = std::env::var_os("MEEPO_EVENT_CONFIG") {
        let e =
            events::Host::load(std::path::Path::new(&path), store.clone(), clock.clone()).await?;
        worker_api.events = Some(e.clone());
        Some(e)
    } else {
        None
    };
    let worker_api = Arc::new(worker_api);
    let mut admins = config.admin_user_ids;
    if config.admin_token.is_some() {
        admins.push(ADMIN_USER.to_owned());
    }
    // A worker silent for three heartbeats has lost its lease; the console shows it offline.
    let offline_after_ms = i64::from(config.heartbeat_sec) * 3 * 1000;
    let console = Arc::new(ConsoleApi::new(
        store.clone(),
        memory,
        schedules.clone(),
        webhooks,
        clock.clone(),
        admins,
        offline_after_ms,
    ));
    let housekeeping = Arc::new(Housekeeping::new(store.clone(), clock.clone()));
    let authenticator: Arc<dyn meepo_server_domain::Authenticator> = match login {
        Some(path) => Arc::new(
            authentication::Verifier::load(
                std::path::Path::new(&path),
                store.clone(),
                clock.clone(),
            )
            .await
            .map_err(|_| StartError::Config("invalid authenticator"))?,
        ),
        None => Arc::new(HeaderAuthenticator::new(
            config.admin_token.as_deref(),
            config.allow_header_identity,
        )),
    };
    let media = Arc::new(MediaService::new(
        store.clone(),
        platforms.clone(),
        clock.clone(),
    ));
    let providers = identity::Registry::load()
        .await
        .map_err(|_| StartError::Config("Invalid identity configuration"))?;
    let access = Arc::new(meepo_server_domain::access::Access::new(
        store.clone(),
        Arc::new(providers),
        clock.clone(),
        platforms.clone(),
    ));
    let state = AppState::new(
        Services {
            access: access.clone(),
            console,
            worker_api,
            media,
            schedules,
            housekeeping,
            authenticator,
            readiness: store.clone(),
        },
        wake,
        clock,
        config.console_dist,
    );

    let shutdown = CancellationToken::new();
    let mut im = ImService::new(store.clone(), state.link(), state.clock.clone());
    im.access = Some(access.clone());
    let im = Arc::new(im);
    let feishu = meepo_feishu::spawn(
        meepo_feishu::RuntimeDeps {
            store: store.clone(),
            im,
            questions: questions.clone(),
            platforms,
            clock: state.clock.clone(),
            live: state.live.clone(),
            base_url: config.feishu_base_url,
            rescan_every: config.feishu_rescan,
        },
        shutdown.clone(),
    );
    let listener = TcpListener::bind(config.listen).await?;
    let addr = listener.local_addr()?;
    let mut tasks = spawn_background(state.clone(), shutdown.clone());
    tasks.push(feishu);
    if let Some(events) = event_host {
        tasks.push(tokio::spawn(events.watch(store.clone(), shutdown.clone())));
    }
    let stop_access = shutdown.clone();
    tasks.push(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop_access.cancelled() => break,
                () = tokio::time::sleep(Duration::from_secs(2)) => {
                    if access.sweep().await.is_err() {
                        tracing::warn!("identity maintenance failed");
                    }
                }
            }
        }
    }));
    tasks.push(tokio::spawn(host.watch(shutdown.clone())));
    tasks.push(tokio::spawn(sweep_questions(questions, shutdown.clone())));
    let graceful = shutdown.clone();
    tasks.push(tokio::spawn(async move {
        let served = serve(listener, router(state), graceful).await;
        if let Err(error) = served {
            tracing::error!(%error, "the http server stopped");
        }
    }));
    Ok(RunningServer {
        addr,
        shutdown,
        tasks,
    })
}

/// Ends expired questions and performs the effects still owed, until `shutdown`.
async fn sweep_questions(questions: Arc<QuestionService>, shutdown: CancellationToken) {
    let mut ticks = tokio::time::interval(QUESTION_SWEEP_EVERY);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => break,
            _ = ticks.tick() => {}
        }
        if let Err(error) = questions.sweep().await {
            tracing::warn!(%error, "question sweep failed");
        }
    }
}
