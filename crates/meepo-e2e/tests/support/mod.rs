//! A real server and workers on loopback sockets, a console client and fault-injection tools.
#![allow(dead_code)] // each test file uses a different subset
#![allow(clippy::unwrap_used, clippy::expect_used)] // test support, not a #[test] item

pub mod chat;
pub mod feishu;
pub mod models;
#[path = "../../../meepo-server-store/tests/support/mod.rs"]
mod postgres;
pub mod proxy;
pub mod raw;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use meepo_core::Clock;
use meepo_server::{Config, RunningServer, SecretKey, start_with_clock};
use meepo_worker::{ModelProvider, Worker, WorkerConfig};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub const ADMIN_TOKEN: &str = "admin-test-token";
pub const SECRET_KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

/// A clock the test advances by hand, so leases expire exactly when the test says.
pub struct ManualClock(AtomicI64);

impl ManualClock {
    pub fn advance(&self, by: Duration) {
        self.0.fetch_add(by.as_millis() as i64, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Polls `condition` until it holds; panics with `what` after the deadline.
pub async fn eventually<F, Fut>(what: &str, mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition().await {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Server plus console client; the unit every test starts from.
pub struct Stack {
    pub server: RunningServer,
    pub clock: Arc<ManualClock>,
    pub console: Console,
    /// The console build and the Feishu endpoint the server was started with.
    settings: (Option<std::path::PathBuf>, Option<String>),
    dir: tempfile::TempDir,
    pub db: postgres::TestDb,
}

impl Stack {
    pub async fn start() -> Stack {
        Stack::start_with(None, None).await
    }

    /// Like [`Stack::start`], with the Feishu OpenAPI at `base_url`.
    pub async fn start_with_feishu(base_url: String) -> Stack {
        Stack::start_with(None, Some(base_url)).await
    }

    /// Like [`Stack::start`], serving the built console from `dist`.
    pub async fn start_with_console(dist: std::path::PathBuf) -> Stack {
        Stack::start_with(Some(dist), None).await
    }

    async fn start_with(
        console_dist: Option<std::path::PathBuf>,
        feishu_base_url: Option<String>,
    ) -> Stack {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock(AtomicI64::new(1_000_000)));
        Stack::launch(
            dir,
            postgres::TestDb::new().await,
            clock,
            console_dist,
            feishu_base_url,
        )
        .await
    }

    /// Edit durable state with the server stopped to simulate crash recovery.
    pub async fn restart_after(
        self,
        edit: impl AsyncFnOnce(&sqlx::PgPool, &std::path::Path),
    ) -> Stack {
        let Stack {
            server,
            clock,
            settings,
            dir,
            db,
            ..
        } = self;
        server.stop().await;
        edit(&db.pool, dir.path()).await;
        Stack::launch(dir, db, clock, settings.0, settings.1).await
    }

    async fn launch(
        dir: tempfile::TempDir,
        db: postgres::TestDb,
        clock: Arc<ManualClock>,
        console_dist: Option<std::path::PathBuf>,
        feishu_base_url: Option<String>,
    ) -> Stack {
        let settings = (console_dist.clone(), feishu_base_url.clone());
        let config = Config {
            database_url: db.url.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
            extensions_config: Some(dir.path().join("extensions.toml"))
                .filter(|path| path.exists()),
            admin_token: Some(ADMIN_TOKEN.to_owned()),
            allow_header_identity: true,
            admin_user_ids: vec![],
            console_dist,
            secret_key: SecretKey::parse(SECRET_KEY).unwrap(),
            echo_tool: true,
            heartbeat_sec: 1,
            recovery_seconds: 600,
            memory_limit: None,
            turn_timeout_seconds: None,
            ticket_timeout_seconds: 7200,
            feishu_base_url,
            feishu_rescan: Duration::from_millis(200),
        };
        let server = start_with_clock(config, clock.clone()).await.unwrap();
        let console = Console {
            base: format!("http://{}", server.addr),
            http: reqwest::Client::new(),
            user: None,
        };
        Stack {
            server,
            clock,
            console,
            db,
            settings,
            dir,
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.server.addr
    }

    /// A space with a model, one session and a worker token.
    pub async fn space(&self) -> Space {
        self.space_at("http://model.example").await
    }

    /// Like [`Stack::space`], with the model reachable at `model_url`.
    pub async fn space_at(&self, model_url: &str) -> Space {
        self.space_with(model_url, 100_000, false).await
    }

    /// Like [`Stack::space`], with a model whose context window is `context_window` tokens.
    pub async fn space_with_window(&self, context_window: u32) -> Space {
        self.space_with("http://model.example", context_window, false)
            .await
    }

    /// Like [`Stack::space`], with a model that accepts image input.
    pub async fn space_with_image_input(&self) -> Space {
        self.space_with("http://model.example", 100_000, true).await
    }

    async fn space_with(&self, model_url: &str, context_window: u32, image_input: bool) -> Space {
        let space = self
            .console
            .post("/api/spaces", json!({"name": "test"}))
            .await;
        let space_id = space["id"].as_str().unwrap().to_owned();
        // Each space gets its own provider and model so tests can differ in capabilities.
        let provider_id = format!("prov-{space_id}");
        self.console
            .put(
                "/api/providers",
                json!({"id": provider_id, "name": provider_id, "kind": "openai",
                    "baseUrl": model_url}),
            )
            .await;
        self.console
            .put(
                &format!("/api/spaces/{space_id}/providers/{provider_id}/key"),
                json!({"kind":"openai","baseUrl":model_url,"apiKey":"k"}),
            )
            .await;
        let model_id = format!("model-{space_id}");
        self.console
            .put(
                "/api/models",
                json!({"id": model_id, "providerId": provider_id, "model": "m",
                    "contextWindow": context_window, "maxTokens": 1000,
                    "reasoningEfforts": [], "imageInput": image_input}),
            )
            .await;
        self.console
            .put(
                &format!("/api/spaces/{space_id}/model"),
                json!({"model": {"modelId": model_id}}),
            )
            .await;
        let session = self.console.open_session(&space_id).await;
        let token = self.worker_token(&space_id).await;
        Space {
            id: space_id,
            session_id: session["id"].as_str().unwrap().to_owned(),
            token,
        }
    }

    /// A new enrollment token; each one belongs to the first worker that uses it.
    pub async fn worker_token(&self, space_id: &str) -> String {
        let token = self
            .console
            .post("/api/enrollments", json!({"spaceIds": [space_id]}))
            .await;
        token["token"].as_str().unwrap().to_owned()
    }
}

pub struct Space {
    pub id: String,
    pub session_id: String,
    pub token: String,
}

/// The console REST API as a client: the admin by default, or a header identity.
pub struct Console {
    base: String,
    http: reqwest::Client,
    user: Option<String>,
}

impl Console {
    /// The same server, called as `user` through the identity header.
    pub fn as_user(&self, user: &str) -> Console {
        Console {
            base: self.base.clone(),
            http: self.http.clone(),
            user: Some(user.to_owned()),
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let request = self.http.request(method, format!("{}{path}", self.base));
        match &self.user {
            Some(user) => request.header("x-meepo-user-id", user),
            None => request.bearer_auth(ADMIN_TOKEN),
        }
    }

    async fn ok(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Value {
        let mut request = self.request(method.clone(), path);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{method} {path}: {status} {text}");
        serde_json::from_str(&text).unwrap()
    }

    pub async fn post(&self, path: &str, body: Value) -> Value {
        self.ok(reqwest::Method::POST, path, Some(body)).await
    }

    pub async fn put(&self, path: &str, body: Value) -> Value {
        self.ok(reqwest::Method::PUT, path, Some(body)).await
    }

    pub async fn patch(&self, path: &str, body: Value) -> Value {
        self.ok(reqwest::Method::PATCH, path, Some(body)).await
    }

    pub async fn get(&self, path: &str) -> Value {
        self.ok(reqwest::Method::GET, path, None).await
    }

    /// Sends a request that may fail; returns the HTTP status and the JSON body.
    pub async fn attempt(&self, method: reqwest::Method, path: &str, body: Value) -> (u16, Value) {
        let response = self.request(method, path).json(&body).send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    /// Opens a console session in the space.
    pub async fn open_session(&self, space_id: &str) -> Value {
        self.post("/api/sessions", json!({"spaceId": space_id}))
            .await
    }

    /// Posts a user message and returns the id of the run it queued.
    pub async fn send(&self, session_id: &str, text: &str) -> String {
        let posted = self
            .post(
                &format!("/api/sessions/{session_id}/turns"),
                json!({"prompt": text}),
            )
            .await;
        posted["run"]["id"].as_str().unwrap().to_owned()
    }

    pub async fn run(&self, run_id: &str) -> Value {
        self.get(&format!("/api/runs/{run_id}")).await
    }

    pub async fn status(&self, run_id: &str) -> String {
        self.run(run_id).await["status"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub async fn wait_for_status(&self, run_id: &str, status: &str) {
        eventually(&format!("run {run_id} to be {status}"), || async {
            self.status(run_id).await == status
        })
        .await;
    }

    /// The `type` of every stored event, in order.
    pub async fn event_types(&self, run_id: &str) -> Vec<String> {
        self.events(run_id)
            .await
            .iter()
            .map(|event| event["event"]["type"].as_str().unwrap().to_owned())
            .collect()
    }

    pub async fn events(&self, run_id: &str) -> Vec<Value> {
        let events = self.get(&format!("/api/runs/{run_id}/events")).await;
        events.as_array().unwrap().clone()
    }

    /// The session transcript: user messages, notes and the content events of its runs.
    pub async fn transcript(&self, session_id: &str) -> Vec<Value> {
        let events = self
            .get(&format!("/api/sessions/{session_id}/events"))
            .await;
        events.as_array().unwrap().clone()
    }
}

/// A worker running in the background; dropping the handle does not stop it.
pub struct TestWorker {
    pub worker: Arc<Worker>,
    shutdown: CancellationToken,
    task: JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl TestWorker {
    /// Starts a worker that connects to `server_url` with fast reconnects.
    pub fn start(server_url: String, token: &str, models: Arc<dyn ModelProvider>) -> TestWorker {
        TestWorker::start_configured(server_url, token, models, |_| {})
    }

    /// Like [`TestWorker::start`], after `configure` adjusted the worker's configuration.
    pub fn start_configured(
        server_url: String,
        token: &str,
        models: Arc<dyn ModelProvider>,
        configure: impl FnOnce(&mut WorkerConfig),
    ) -> TestWorker {
        let dir = tempfile::tempdir().unwrap();
        let mut config = WorkerConfig::new(
            server_url,
            token.to_owned(),
            dir.path().to_owned(),
            vec![dir.path().join("skills")],
        );
        config.reconnect_initial = Duration::from_millis(100);
        config.reconnect_max = Duration::from_millis(400);
        configure(&mut config);
        let worker = Arc::new(Worker::new(config, models).unwrap());
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let (worker, shutdown) = (worker.clone(), shutdown.clone());
            async move { worker.run(shutdown).await.unwrap() }
        });
        TestWorker {
            worker,
            shutdown,
            task,
            _dir: dir,
        }
    }

    /// The directory holding the worker's journals and session directories.
    pub fn data_dir(&self) -> &std::path::Path {
        self._dir.path()
    }

    pub async fn connected(&self) {
        eventually("the worker to finish its handshake", || async {
            self.worker.is_connected()
        })
        .await;
    }

    pub async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
    }
}
