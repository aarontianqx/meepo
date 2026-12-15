//! The settings a worker can change while it runs (`mcp` and `modelDefaults`) and who sees which
//! version of them.
//!
//! A reload publishes a new [`Snapshot`]. Tickets and sessions that start cold take the latest;
//! a session that already ran keeps the snapshot it started with until it has been idle past the
//! session TTL or is closed, so its tools and prompt prefix do not change under it. The skill
//! index is read when a lease starts and follows the same rule.

use std::collections::HashMap;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use meepo_mcp::{Generation, McpConfig, McpError};
use meepo_protocol::reasoning::ReasoningEffort;

use crate::skills;

/// What a reload replaces.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Settings {
    pub mcp: McpConfig,
    pub thinking_level: Option<ReasoningEffort>,
}

/// One published version of the settings with the connections that belong to it.
pub struct Snapshot {
    pub settings: Settings,
    pub generation: Generation,
}

/// What a run sees of the live configuration: a snapshot and the skill index of its start.
pub struct Lease {
    snapshot: Arc<Snapshot>,
    /// The prompt section listing the host's skills; none when it has no skills directory.
    pub skills: Option<String>,
}

impl Deref for Lease {
    type Target = Snapshot;

    fn deref(&self) -> &Snapshot {
        &self.snapshot
    }
}

struct Pin {
    lease: Arc<Lease>,
    last_used: Instant,
}

/// The current snapshot and the ones sessions still hold.
pub struct LiveConfig {
    current: Mutex<Arc<Snapshot>>,
    pins: Mutex<HashMap<String, Pin>>,
    session_ttl: Duration,
    skills_dir: Option<PathBuf>,
}

impl LiveConfig {
    /// A configuration without MCP servers and with no default thinking level.
    pub fn empty(session_ttl: Duration) -> LiveConfig {
        LiveConfig::with(
            Snapshot {
                settings: Settings::default(),
                generation: Generation::empty(),
            },
            session_ttl,
        )
    }

    /// Connects the servers of `settings`; fails if any of them does.
    pub async fn connect(
        settings: Settings,
        session_ttl: Duration,
    ) -> Result<LiveConfig, McpError> {
        let generation = Generation::connect(&settings.mcp).await?;
        Ok(LiveConfig::with(
            Snapshot {
                settings,
                generation,
            },
            session_ttl,
        ))
    }

    fn with(snapshot: Snapshot, session_ttl: Duration) -> LiveConfig {
        LiveConfig {
            current: Mutex::new(Arc::new(snapshot)),
            pins: Mutex::new(HashMap::new()),
            session_ttl,
            skills_dir: None,
        }
    }

    /// Offers the skills under `dir` to the runs that lease from now on.
    pub fn with_skills_dir(mut self, dir: PathBuf) -> LiveConfig {
        self.skills_dir = Some(dir);
        self
    }

    /// The lease a run uses. A session keeps the one it started with while it stays active; a
    /// ticket, or a session starting cold, gets the latest settings and a fresh skill index.
    pub fn lease(&self, session_id: Option<&str>) -> Arc<Lease> {
        let now = Instant::now();
        if let Some(session_id) = session_id {
            let mut pins = lock(&self.pins);
            pins.retain(|_, pin| now.duration_since(pin.last_used) < self.session_ttl);
            if let Some(pin) = pins.get_mut(session_id) {
                pin.last_used = now;
                return pin.lease.clone();
            }
        }
        let lease = Arc::new(Lease {
            snapshot: lock(&self.current).clone(),
            skills: self.skills_dir.as_deref().and_then(skills::index),
        });
        if let Some(session_id) = session_id {
            lock(&self.pins).insert(
                session_id.to_owned(),
                Pin {
                    lease: lease.clone(),
                    last_used: now,
                },
            );
        }
        lease
    }

    /// Forgets what a closed session held.
    pub fn release(&self, session_id: &str) {
        lock(&self.pins).remove(session_id);
    }

    /// The settings new leases get.
    pub fn settings(&self) -> Settings {
        lock(&self.current).settings.clone()
    }

    /// Makes `settings` the current ones. The MCP servers are reconnected only when they
    /// changed, and a failure leaves the current snapshot as it was.
    pub async fn apply(&self, settings: Settings) -> Result<(), McpError> {
        let current = lock(&self.current).clone();
        let generation = if settings.mcp == current.settings.mcp {
            current.generation.clone()
        } else {
            Generation::connect(&settings.mcp).await?
        };
        *lock(&self.current) = Arc::new(Snapshot {
            settings,
            generation,
        });
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn high() -> Settings {
        Settings {
            thinking_level: Some(ReasoningEffort::High),
            ..Settings::default()
        }
    }

    #[tokio::test]
    async fn a_session_keeps_its_snapshot_while_tickets_and_new_sessions_see_the_latest() {
        let live = LiveConfig::empty(Duration::from_secs(60));
        assert_eq!(live.lease(Some("s1")).settings.thinking_level, None);
        live.apply(high()).await.unwrap();
        assert_eq!(live.lease(Some("s1")).settings.thinking_level, None);
        assert_eq!(
            live.lease(Some("s2")).settings.thinking_level,
            Some(ReasoningEffort::High)
        );
        assert_eq!(
            live.lease(None).settings.thinking_level,
            Some(ReasoningEffort::High)
        );
    }

    #[test]
    fn a_session_keeps_its_skill_index_while_tickets_and_new_sessions_read_the_directory_again() {
        let dir = tempfile::tempdir().unwrap();
        let live =
            LiveConfig::empty(Duration::from_secs(60)).with_skills_dir(dir.path().to_owned());
        assert_eq!(live.lease(Some("s1")).skills, None);
        let skill = dir.path().join("deploy");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\ndescription: Ships\n---\n").unwrap();
        assert_eq!(live.lease(Some("s1")).skills, None);
        assert!(live.lease(Some("s2")).skills.is_some());
        assert!(live.lease(None).skills.is_some());
    }

    #[tokio::test]
    async fn a_closed_session_starts_cold_on_its_next_turn() {
        let live = LiveConfig::empty(Duration::from_secs(60));
        let before = live.lease(Some("s1"));
        live.apply(high()).await.unwrap();
        live.release("s1");
        assert_ne!(live.lease(Some("s1")).settings, before.settings);
    }

    #[tokio::test]
    async fn an_idle_session_loses_its_snapshot_after_the_ttl() {
        let live = LiveConfig::empty(Duration::from_millis(40));
        live.lease(Some("s1"));
        live.apply(high()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            live.lease(Some("s1")).settings.thinking_level,
            Some(ReasoningEffort::High)
        );
    }

    #[tokio::test]
    async fn a_failed_reconnect_changes_nothing() {
        let live = LiveConfig::empty(Duration::from_secs(60));
        live.apply(high()).await.unwrap();
        let mut broken = high();
        broken.mcp.insert(
            "gone".to_owned(),
            meepo_mcp::ServerConfig {
                command: Some("/nonexistent/meepo-test".to_owned()),
                ..meepo_mcp::ServerConfig::default()
            },
        );
        assert!(live.apply(broken).await.is_err());
        assert_eq!(live.settings(), high());
    }
}
