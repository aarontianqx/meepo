//! Runs every Feishu channel the console configures: connects it, follows edits and removals.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use meepo_core::Clock;
use meepo_server_domain::{
    Channel, ChannelCredentials, ChatPlatform, ImService, LiveBus, Platforms, QuestionService,
    Store,
};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{interval, sleep};
use tokio_util::sync::CancellationToken;

use crate::api::{FEISHU_BASE_URL, FeishuApi, FeishuConfig};
use crate::gateway::Gateway;
use crate::platform::FeishuPlatform;
use crate::streamer::Streamer;
use crate::ws;

const BOT_LOOKUP_RETRY: Duration = Duration::from_secs(15);
const PROCESSED_KEPT_MS: i64 = 7 * 24 * 3600 * 1000;
const FORGET_EVERY_SCANS: u32 = 360;

/// What the runtime needs from the server.
pub struct RuntimeDeps {
    pub store: Arc<dyn Store>,
    pub im: Arc<ImService>,
    pub questions: Arc<QuestionService>,
    /// Where each online channel registers the calls the domain makes through it.
    pub platforms: Arc<Platforms>,
    pub clock: Arc<dyn Clock>,
    pub live: LiveBus,
    /// The OpenAPI host; `None` for the real one.
    pub base_url: Option<String>,
    /// How often the console's channels are read again.
    pub rescan_every: Duration,
}

/// Starts the supervisor; it ends with `shutdown`.
pub fn spawn(deps: RuntimeDeps, shutdown: CancellationToken) -> JoinHandle<()> {
    tokio::spawn(supervise(deps, shutdown))
}

struct Running {
    app_id: String,
    app_secret: String,
    stop: CancellationToken,
    routing: watch::Sender<Channel>,
}

async fn supervise(deps: RuntimeDeps, shutdown: CancellationToken) {
    let mut running: HashMap<String, Running> = HashMap::new();
    let mut scans = interval(deps.rescan_every);
    let mut count = 0u32;
    loop {
        tokio::select! {
            () = shutdown.cancelled() => break,
            _ = scans.tick() => {}
        }
        match deps.store.channel_credentials().await {
            Ok(credentials) => reconcile(&deps, &shutdown, &mut running, credentials),
            Err(error) => tracing::warn!(%error, "cannot read the channels"),
        }
        if count.is_multiple_of(FORGET_EVERY_SCANS) {
            let before = deps.clock.now_ms() - PROCESSED_KEPT_MS;
            if let Err(error) = deps.store.forget_processed_before(before).await {
                tracing::warn!(%error, "cannot prune processed messages");
            }
        }
        count = count.wrapping_add(1);
    }
    for channel in running.values() {
        channel.stop.cancel();
    }
}

/// Starts new channels, restarts those whose credentials changed, stops removed ones and hands
/// routing edits to the running ones.
fn reconcile(
    deps: &RuntimeDeps,
    shutdown: &CancellationToken,
    running: &mut HashMap<String, Running>,
    credentials: Vec<ChannelCredentials>,
) {
    running.retain(|id, channel| {
        let kept = credentials.iter().any(|item| &item.channel.id == id);
        if !kept {
            channel.stop.cancel();
        }
        kept
    });
    for item in credentials {
        let id = item.channel.id.clone();
        if let Some(current) = running.get(&id) {
            if current.app_id == item.channel.app_id && current.app_secret == item.app_secret {
                current.routing.send_if_modified(|held| {
                    let changed = *held != item.channel;
                    if changed {
                        *held = item.channel.clone();
                    }
                    changed
                });
                continue;
            }
            current.stop.cancel();
        }
        let stop = shutdown.child_token();
        let (routing, receiver) = watch::channel(item.channel.clone());
        tokio::spawn(run_channel(
            ChannelDeps {
                store: deps.store.clone(),
                im: deps.im.clone(),
                questions: deps.questions.clone(),
                platforms: deps.platforms.clone(),
                clock: deps.clock.clone(),
                live: deps.live.clone(),
            },
            FeishuConfig {
                app_id: item.channel.app_id.clone(),
                app_secret: item.app_secret.clone(),
                base_url: deps
                    .base_url
                    .clone()
                    .unwrap_or_else(|| FEISHU_BASE_URL.to_owned()),
            },
            receiver,
            stop.clone(),
        ));
        running.insert(
            id,
            Running {
                app_id: item.channel.app_id,
                app_secret: item.app_secret,
                stop,
                routing,
            },
        );
    }
}

/// What one channel's tasks share with the rest of the server.
struct ChannelDeps {
    store: Arc<dyn Store>,
    im: Arc<ImService>,
    questions: Arc<QuestionService>,
    platforms: Arc<Platforms>,
    clock: Arc<dyn Clock>,
    live: LiveBus,
}

async fn run_channel(
    deps: ChannelDeps,
    config: FeishuConfig,
    routing: watch::Receiver<Channel>,
    stop: CancellationToken,
) {
    let app_id = config.app_id.clone();
    let api = match FeishuApi::new(config.clone()) {
        Ok(api) => Arc::new(api),
        Err(error) => {
            tracing::error!(%error, %app_id, "cannot build the feishu client");
            return;
        }
    };
    let bot_open_id = loop {
        match api.bot_open_id().await {
            Ok(id) => break id,
            Err(error) => {
                tracing::warn!(%error, %app_id, "cannot read the bot identity; retrying");
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = sleep(BOT_LOOKUP_RETRY) => {}
                }
            }
        }
    };
    let ChannelDeps {
        store,
        im,
        questions,
        platforms,
        clock,
        live,
    } = deps;
    let channel_id = routing.borrow().id.clone();
    let platform: Arc<dyn ChatPlatform> = Arc::new(FeishuPlatform { api: api.clone() });
    platforms.register(&channel_id, platform.clone());
    let (gateway, inbox) = Gateway::new(
        routing.clone(),
        bot_open_id,
        api.clone(),
        store.clone(),
        im,
        questions,
        clock.clone(),
    );
    let inbox_task = tokio::spawn(gateway.clone().process_inbox(inbox));
    let backfill_task = tokio::spawn({
        let gateway = gateway.clone();
        async move {
            // What a previous run accepted comes before what it missed while down.
            gateway.replay().await;
            gateway.backfill().await
        }
    });
    let streamer = Streamer {
        channel: routing,
        api,
        store,
        clock,
        live,
    };
    let streamer_task = tokio::spawn(streamer.run(stop.clone()));
    ws::run(config, gateway, stop.clone()).await;
    stop.cancel();
    platforms.unregister(&channel_id, &platform);
    let _ = streamer_task.await;
    backfill_task.abort();
    inbox_task.abort();
}
