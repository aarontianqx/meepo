//! Each run owns a stable catalog. Only session reasoning defaults survive a reload.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use meepo_extensions::{Config, Error, Export};
use meepo_mcp::McpConfig;
use meepo_protocol::reasoning::ReasoningEffort;

/// What a reload replaces.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Settings {
    pub disable_fetch: bool,
    pub mcp: McpConfig,
    pub tool_discovery: bool,
    pub plugins: meepo_extensions::Plugins,
    pub thinking_level: Option<ReasoningEffort>,
}

impl Settings {
    // Remove authorizations independently of a candidate that may fail discovery.
    fn permits(&self, e: &Export) -> bool {
        let id = &e.installation;
        let Some((spaces, names, tickets, aliases)) = (match e.source {
            "mcp" => self
                .mcp
                .get(id)
                .map(|c| (&c.spaces, &c.exports, c.allow_tickets, &c.aliases)),
            _ => self
                .plugins
                .get(id)
                .map(|c| (&c.spaces, &c.exports, c.allow_tickets, &c.aliases)),
        }) else {
            return false;
        };
        (spaces.is_empty() || (!e.spaces.is_empty() && e.spaces.iter().all(|s| spaces.contains(s))))
            && (names.is_empty() || names.contains(&e.original))
            && (!e.tickets || tickets)
            && aliases
                .get(&e.original)
                .is_none_or(|alias| alias == &e.spec.name)
    }

    async fn load(
        &self,
        prior: &[Export],
    ) -> Result<(Vec<Export>, std::collections::BTreeMap<String, String>), Error> {
        let (tools, failures) = Config {
            plugins: self.plugins.clone(),
            mcp: self.mcp.clone(),
        }
        .worker_tools(std::path::Path::new("."), prior)
        .await?;
        let mut names = std::collections::HashSet::new();
        if tools.iter().any(|e| !names.insert(&e.spec.name)) {
            return Err(Error::Export);
        }
        Ok((tools, failures))
    }
}
/// One published version of the settings with the connections that belong to it.
pub struct Snapshot {
    pub settings: Settings,
    pub generation: Vec<Export>,
    pub failures: std::collections::BTreeMap<String, String>,
}

/// What a run sees of the live configuration: a snapshot of its tools and settings.
pub struct Lease {
    snapshot: Arc<Snapshot>,
}

impl Deref for Lease {
    type Target = Snapshot;

    fn deref(&self) -> &Snapshot {
        &self.snapshot
    }
}

struct Pin {
    thinking_level: Option<ReasoningEffort>,
    last_used: Instant,
}

/// The current snapshot and the ones sessions still hold.
pub struct LiveConfig {
    current: Mutex<Arc<Snapshot>>,
    pins: Mutex<HashMap<String, Pin>>,
    thinking_pin_ttl: Duration,
}

impl LiveConfig {
    /// A configuration without MCP servers and with no default thinking level.
    pub fn empty(thinking_pin_ttl: Duration) -> LiveConfig {
        LiveConfig::with(
            Snapshot {
                settings: Settings::default(),
                generation: Vec::new(),
                failures: Default::default(),
            },
            thinking_pin_ttl,
        )
    }

    /// Only required installation failures prevent startup.
    pub async fn connect(
        settings: Settings,
        thinking_pin_ttl: Duration,
    ) -> Result<LiveConfig, Error> {
        let (generation, failures) = settings.load(&[]).await?;
        Ok(LiveConfig::with(
            Snapshot {
                settings,
                generation,
                failures,
            },
            thinking_pin_ttl,
        ))
    }

    fn with(snapshot: Snapshot, thinking_pin_ttl: Duration) -> LiveConfig {
        LiveConfig {
            current: Mutex::new(Arc::new(snapshot)),
            pins: Mutex::new(HashMap::new()),
            thinking_pin_ttl,
        }
    }

    /// Refresh tools at the run boundary while retaining a warm session's effort.
    pub fn lease(&self, session_id: Option<&str>) -> Arc<Lease> {
        let now = Instant::now();
        if let Some(session_id) = session_id {
            let mut pins = lock(&self.pins);
            pins.retain(|_, pin| now.duration_since(pin.last_used) < self.thinking_pin_ttl);
            if let Some(pin) = pins.get_mut(session_id) {
                pin.last_used = now;
                let current = lock(&self.current).clone();
                let mut settings = current.settings.clone();
                settings.thinking_level = pin.thinking_level;
                return Arc::new(Lease {
                    snapshot: Arc::new(Snapshot {
                        settings,
                        generation: current.generation.clone(),
                        failures: current.failures.clone(),
                    }),
                });
            }
        }
        let lease = Arc::new(Lease {
            snapshot: lock(&self.current).clone(),
        });
        if let Some(session_id) = session_id {
            lock(&self.pins).insert(
                session_id.to_owned(),
                Pin {
                    thinking_level: lease.settings.thinking_level,
                    last_used: now,
                },
            );
        }
        lease
    }

    pub fn pinned_sessions(&self) -> Vec<String> {
        lock(&self.pins).keys().take(4096).cloned().collect()
    }

    /// Forgets what a closed session held.
    pub fn release(&self, session_id: &str) {
        lock(&self.pins).remove(session_id);
    }

    pub(crate) fn needs_reload(&self, wanted: &Settings) -> bool {
        let state = lock(&self.current);
        !state.failures.is_empty()
            || state.settings != *wanted
            || state.generation.iter().any(|e| e.revoke.is_cancelled())
    }

    pub fn failures(&self) -> std::collections::BTreeMap<String, String> {
        lock(&self.current).failures.clone()
    }

    /// The settings new leases get.
    pub fn settings(&self) -> Settings {
        lock(&self.current).settings.clone()
    }

    /// Makes `settings` the current ones. The MCP servers are reconnected only when they
    /// changed, and a failure leaves the current snapshot as it was.
    pub async fn apply(&self, settings: Settings) -> Result<(), Error> {
        let current = lock(&self.current).clone();
        for e in &current.generation {
            if !settings.permits(e) {
                e.revoke.cancel();
            }
        }
        let reuse =
            settings.plugins == current.settings.plugins && settings.mcp == current.settings.mcp;
        let (generation, failures) = settings
            .load(if reuse { &current.generation } else { &[] })
            .await?;
        *lock(&self.current) = Arc::new(Snapshot {
            settings,
            generation,
            failures,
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
        let partial = LiveConfig::connect(broken.clone(), Duration::from_secs(60))
            .await
            .unwrap();
        assert!(partial.failures().contains_key("gone"));
        assert!(partial.needs_reload(&broken));
        partial.apply(high()).await.unwrap();
        assert!(partial.failures().is_empty());
        broken.mcp.get_mut("gone").unwrap().required = true;
        assert!(live.apply(broken).await.is_err());
        assert_eq!(live.settings(), high());
    }
}
