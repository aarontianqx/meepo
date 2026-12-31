//! The `meepo-server` binary: reads its configuration from the environment and runs until
//! interrupted.

use std::time::Duration;

use anyhow::{Context, Result};
use meepo_server::{Config, SecretKey, start};

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args().skip(1).eq(["identity", "doctor"]) {
        return Ok(meepo_server::identity_doctor().await?);
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let config = Config {
        db_path: env("MEEPO_DB")
            .unwrap_or_else(|_| "meepo.db".to_owned())
            .into(),
        listen: env("MEEPO_LISTEN")
            .unwrap_or_else(|_| "127.0.0.1:8080".to_owned())
            .parse()
            .context("MEEPO_LISTEN must be host:port")?,
        extensions_config: std::env::var_os("MEEPO_EXTENSIONS_CONFIG").map(Into::into),
        admin_token: env("MEEPO_ADMIN_TOKEN").ok().filter(|t| !t.is_empty()),
        allow_header_identity: flag("MEEPO_ALLOW_INSECURE_HEADER_AUTH"),
        admin_user_ids: env("MEEPO_ADMIN_USER_IDS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect(),
        console_dist: env("MEEPO_CONSOLE_DIST").ok().map(Into::into),
        secret_key: SecretKey::parse(&env("MEEPO_SECRET_KEY").context(
            "MEEPO_SECRET_KEY is required (64 hex characters, e.g. `openssl rand -hex 32`)",
        )?)
        .context("MEEPO_SECRET_KEY")?,
        echo_tool: false,
        heartbeat_sec: 15,
        recovery_seconds: seconds("MEEPO_RECOVERY_SECONDS")?.unwrap_or(600),
        turn_timeout_seconds: seconds("MEEPO_TURN_TIMEOUT_SECONDS")?,
        ticket_timeout_seconds: seconds("MEEPO_TICKET_TIMEOUT_SECONDS")?.unwrap_or(7200),
        feishu_rescan: Duration::from_secs(10),
        feishu_base_url: env("MEEPO_FEISHU_BASE_URL")
            .ok()
            .filter(|url| !url.is_empty()),
    };
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("registering SIGTERM")?;
    let server = start(config).await?;
    tracing::info!(addr = %server.addr, "meepo-server listening");
    #[cfg(unix)]
    let signal = tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = terminate.recv() => Ok(()),
    };
    #[cfg(not(unix))]
    let signal = tokio::signal::ctrl_c().await;
    server.stop().await;
    signal.context("waiting for shutdown")
}

/// A boolean switch: `1` or `true`.
fn flag(name: &str) -> bool {
    matches!(env(name).as_deref(), Ok("1" | "true"))
}

fn seconds(name: &str) -> Result<Option<u32>> {
    std::env::var_os(name)
        .map(|v| {
            v.to_string_lossy()
                .parse::<std::num::NonZeroU32>()
                .map(u32::from)
                .with_context(|| format!("{name} must be a positive number of seconds"))
        })
        .transpose()
}

fn env(name: &str) -> Result<String, std::env::VarError> {
    std::env::var(name)
}
