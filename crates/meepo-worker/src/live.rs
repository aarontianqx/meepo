//! Each run owns a stable catalog. Only session skills and reasoning defaults survive a reload.

use std::collections::HashMap;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use meepo_extensions::{Config, Error, Export};
use meepo_mcp::McpConfig;
use meepo_protocol::reasoning::ReasoningEffort;

use crate::skills;
use meepo_protocol::prompt::MemoryMap;

#[derive(Default)]
pub struct Directory {
    snapshot: Option<Option<MemoryMap>>,
    seen: Option<String>,
}

impl Directory {
    pub fn prepare(&mut self, map: &mut Option<MemoryMap>) -> (Option<String>, bool) {
        let current = map.as_ref().map(|m| m.version.clone());
        let frozen = self.snapshot.get_or_insert_with(|| map.clone());
        let pinned = frozen.as_ref().map(|m| &m.version);
        let remind = current.as_ref() != pinned && self.seen != current;
        if current.as_ref() == pinned {
            self.seen = current.clone();
        }
        map.clone_from(frozen);
        (current, remind)
    }

    pub fn delivered(&mut self, version: Option<String>) {
        self.seen = version;
    }
}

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

/// What a run sees of the live configuration: a snapshot and the skill index of its start.
pub struct Lease {
    pub directory: Arc<Mutex<Directory>>,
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
    directory: Arc<Mutex<Directory>>,
    thinking_level: Option<ReasoningEffort>,
    skills: Option<String>,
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
                generation: Vec::new(),
                failures: Default::default(),
            },
            session_ttl,
        )
    }

    /// Only required installation failures prevent startup.
    pub async fn connect(settings: Settings, session_ttl: Duration) -> Result<LiveConfig, Error> {
        let (generation, failures) = settings.load(&[]).await?;
        Ok(LiveConfig::with(
            Snapshot {
                settings,
                generation,
                failures,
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

    /// Refresh tools at the run boundary while retaining a warm session's skills and effort.
    pub fn lease(&self, session_id: Option<&str>) -> Arc<Lease> {
        let now = Instant::now();
        if let Some(session_id) = session_id {
            let mut pins = lock(&self.pins);
            pins.retain(|_, pin| now.duration_since(pin.last_used) < self.session_ttl);
            if let Some(pin) = pins.get_mut(session_id) {
                pin.last_used = now;
                let current = lock(&self.current).clone();
                let mut settings = current.settings.clone();
                settings.thinking_level = pin.thinking_level;
                return Arc::new(Lease {
                    directory: pin.directory.clone(),
                    snapshot: Arc::new(Snapshot {
                        settings,
                        generation: current.generation.clone(),
                        failures: current.failures.clone(),
                    }),
                    skills: pin.skills.clone(),
                });
            }
        }
        let lease = Arc::new(Lease {
            directory: Arc::default(),
            snapshot: lock(&self.current).clone(),
            skills: self.skills_dir.as_deref().and_then(skills::index),
        });
        if let Some(session_id) = session_id {
            lock(&self.pins).insert(
                session_id.to_owned(),
                Pin {
                    directory: lease.directory.clone(),
                    thinking_level: lease.settings.thinking_level,
                    skills: lease.skills.clone(),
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

#[test]
fn frozen_directory_reminds_once_per_delivered_change_including_deletion() {
    let map = |version: &str| {
        Some(MemoryMap {
            text: version.into(),
            version: version.into(),
        })
    };
    for first in [None, map("a")] {
        let mut pin = Directory::default();
        let (v, remind) = pin.prepare(&mut first.clone());
        assert!(!remind);
        pin.delivered(v);
        let mut change = map("b");
        let (v, remind) = pin.prepare(&mut change);
        assert!(remind);
        assert_eq!(change, first);
        assert!(pin.prepare(&mut map("b")).1);
        pin.delivered(v);
        assert!(!pin.prepare(&mut map("b")).1);
        assert_eq!(pin.prepare(&mut None).1, first.is_some());
    }
}
