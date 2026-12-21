//! Watching the configuration file: a changed `mcp` or `modelDefaults` becomes a new snapshot.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use meepo_protocol::reasoning::ReasoningEffort;
use tokio_util::sync::CancellationToken;

use crate::live::{LiveConfig, Settings};
use crate::worker_file::WorkerFile;

/// How often the file is looked at.
pub const POLL: Duration = Duration::from_secs(2);

/// How long a rejected file waits before the same content is tried again (a server that was
/// down may be up by then).
const RETRY_REJECTED: Duration = Duration::from_secs(30);

/// The settings `file` asks for; `thinking_pin` (from the environment) outranks the file.
pub fn settings_of(file: &WorkerFile, thinking_pin: Option<ReasoningEffort>) -> Settings {
    Settings {
        mcp: file.mcp.clone(),
        tool_discovery: file.tool_discovery,
        plugins: file.plugins.clone(),
        disable_fetch: file.web.fetch == Some(false),
        thinking_level: thinking_pin.or(file.model_defaults.thinking_level),
    }
}

/// Retry optional failures without taking healthy tools offline. Invalid settings
/// and failed required dependencies keep the last accepted snapshot.
pub async fn watch(
    live: Arc<LiveConfig>,
    path: PathBuf,
    thinking_pin: Option<ReasoningEffort>,
    poll: Duration,
    shutdown: CancellationToken,
) {
    let mut rejected: Option<(String, Instant)> = None;
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(poll) => {}
        }
        let Some(text) = read(&path).await else {
            continue;
        };
        if rejected
            .as_ref()
            .is_some_and(|(seen, at)| *seen == text && at.elapsed() < RETRY_REJECTED)
        {
            continue;
        }
        let file = match WorkerFile::parse_at(&text, &path) {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(%error, "worker configuration rejected; keeping the previous settings");
                rejected = Some((text, Instant::now()));
                continue;
            }
        };
        let wanted = settings_of(&file, thinking_pin);
        if !live.needs_reload(&wanted) {
            rejected = None;
            continue;
        }
        match live.apply(wanted).await {
            Ok(()) => {
                tracing::info!("worker configuration reloaded");
                rejected = (!live.failures().is_empty()).then(|| (text, Instant::now()));
            }
            Err(error) => {
                tracing::warn!(%error, "worker configuration rejected; keeping the previous settings");
                rejected = Some((text, Instant::now()));
            }
        }
    }
}

/// The file's text; a missing file reads as empty (an empty configuration). A file that cannot
/// be read right now (permissions, a half-finished save) is skipped, not taken for empty.
async fn read(path: &Path) -> Option<String> {
    match tokio::fs::read_to_string(path).await {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(String::new()),
        Err(error) => {
            tracing::warn!(%error, "worker configuration cannot be read");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const FAST: Duration = Duration::from_millis(20);

    async fn until(mut done: impl FnMut() -> bool) -> bool {
        for _ in 0..200 {
            if done() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    fn start(dir: &Path, text: &str) -> (Arc<LiveConfig>, PathBuf, CancellationToken) {
        let path = dir.join("worker.toml");
        std::fs::write(&path, text).unwrap();
        let live = Arc::new(LiveConfig::empty(Duration::from_secs(60)));
        let shutdown = CancellationToken::new();
        tokio::spawn(watch(
            live.clone(),
            path.clone(),
            None,
            FAST,
            shutdown.clone(),
        ));
        (live, path, shutdown)
    }

    #[tokio::test]
    async fn an_edited_model_default_reaches_the_next_lease() {
        let dir = tempfile::tempdir().unwrap();
        let (live, path, shutdown) = start(dir.path(), "");
        assert_eq!(live.lease(None).settings.thinking_level, None);
        std::fs::write(&path, "[modelDefaults]\nthinkingLevel = \"max\"\n").unwrap();
        assert!(until(|| live.settings().thinking_level == Some(ReasoningEffort::Max)).await);
        shutdown.cancel();
    }

    #[tokio::test]
    async fn a_file_that_does_not_parse_or_connect_keeps_the_previous_settings() {
        let dir = tempfile::tempdir().unwrap();
        let (live, path, shutdown) =
            start(dir.path(), "[modelDefaults]\nthinkingLevel = \"high\"\n");
        assert!(until(|| live.settings().thinking_level == Some(ReasoningEffort::High)).await);
        std::fs::write(&path, "this is = = not toml").unwrap();
        tokio::time::sleep(FAST * 5).await;
        assert_eq!(live.settings().thinking_level, Some(ReasoningEffort::High));
        // A server that cannot start rejects the whole file, including its other changes.
        std::fs::write(
            &path,
            "[modelDefaults]\nthinkingLevel = \"max\"\n[mcp.gone]\nrequired=true\ncommand = \"/nonexistent/meepo-test\"\n",
        )
        .unwrap();
        tokio::time::sleep(FAST * 5).await;
        assert_eq!(live.settings().thinking_level, Some(ReasoningEffort::High));
        shutdown.cancel();
    }

    #[tokio::test]
    async fn the_environment_pin_outranks_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker.toml");
        std::fs::write(&path, "[modelDefaults]\nthinkingLevel = \"low\"\n").unwrap();
        let live = Arc::new(LiveConfig::empty(Duration::from_secs(60)));
        let shutdown = CancellationToken::new();
        let pin = Some(ReasoningEffort::Max);
        tokio::spawn(watch(live.clone(), path, pin, FAST, shutdown.clone()));
        assert!(until(|| live.settings().thinking_level == Some(ReasoningEffort::Max)).await);
        shutdown.cancel();
    }
}
