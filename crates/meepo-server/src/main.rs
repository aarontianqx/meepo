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
    let database_url = env("MEEPO_DATABASE_URL").context("MEEPO_DATABASE_URL is required")?;
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if !args.is_empty() {
        if args == ["db", "init"] {
            meepo_server_store::schema::init(&database_url).await?;
        } else if args != ["db", "check"] {
            anyhow::bail!("usage: meepo-server [db init | db check | identity doctor]");
        }
        meepo_server_store::schema::verify(&database_url).await?;
        println!("PostgreSQL schema ready");
        return Ok(());
    }
    let config = Config {
        database_url,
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
        recovery_seconds: positive("MEEPO_RECOVERY_SECONDS")?.unwrap_or(600),
        memory_limit: positive("MEEPO_MEMORY_MAX_ENTRIES")?,
        turn_timeout_seconds: positive("MEEPO_TURN_TIMEOUT_SECONDS")?,
        ticket_timeout_seconds: positive("MEEPO_TICKET_TIMEOUT_SECONDS")?.unwrap_or(7200),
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

fn positive(name: &str) -> Result<Option<u32>> {
    std::env::var_os(name)
        .map(|v| {
            v.to_string_lossy()
                .parse::<std::num::NonZeroU32>()
                .map(u32::from)
                .with_context(|| format!("{name} must be a positive integer"))
        })
        .transpose()
}

fn env(name: &str) -> Result<String, std::env::VarError> {
    std::env::var(name)
}
