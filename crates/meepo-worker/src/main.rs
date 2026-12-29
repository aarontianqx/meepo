//! The `meepo-worker` binary: reads its configuration from the environment and the configuration
//! file, and runs until interrupted.

use std::sync::Arc;

use anyhow::{Context, Result};
use meepo_worker::{
    EchoModels, ModelProvider, POLL, ProviderModels, Worker, WorkerConfig, watch_config,
};
use tokio_util::sync::CancellationToken;

fn main() -> Result<()> {
    let mut args = std::env::args();
    let cli = args.next().is_some_and(|p| {
        std::path::Path::new(&p)
            .file_name()
            .is_some_and(|v| v == "meepo")
    });
    let words: Vec<_> = args.collect();
    if cli || !words.is_empty() {
        return meepo_worker::client(words).map_err(anyhow::Error::msg);
    }
    daemon()
}

#[tokio::main]
async fn daemon() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let mut config = WorkerConfig::load(&|name| std::env::var(name).ok())
        .await
        .context("reading the worker configuration")?;
    if let Some(name) = hostname() {
        config.hostname = name;
    }
    // `MEEPO_MODEL=echo` swaps the providers for a model-free smoke test.
    let models: Arc<dyn ModelProvider> = match std::env::var("MEEPO_MODEL").as_deref() {
        Ok("echo") => Arc::new(EchoModels),
        _ => Arc::new(ProviderModels),
    };
    let shutdown = CancellationToken::new();
    if let Some(path) = config.config_path.clone() {
        tokio::spawn(watch_config(
            config.live.clone(),
            path,
            config.thinking_pin,
            POLL,
            shutdown.clone(),
        ));
    }
    let worker = Worker::new(config, models).context("preparing the data directory")?;
    tracing::info!(worker = worker.worker_id(), "meepo-worker starting");

    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("registering SIGTERM")?;
    let stop = shutdown.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
        stop.cancel();
    });
    worker
        .run(shutdown)
        .await
        .context("running the Worker CLI broker")?;
    Ok(())
}

/// The machine's name: `$HOSTNAME` is not exported to non-interactive shells, so ask `hostname`.
fn hostname() -> Option<String> {
    let from_env = std::env::var("HOSTNAME").ok();
    let name = from_env.or_else(|| {
        let out = std::process::Command::new("hostname").output().ok()?;
        String::from_utf8(out.stdout).ok()
    })?;
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}
