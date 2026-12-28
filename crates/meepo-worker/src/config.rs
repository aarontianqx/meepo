//! What the worker needs to run, resolved from the environment, the configuration file and the
//! defaults, in that order of precedence.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use meepo_protocol::reasoning::ReasoningEffort;
use meepo_tools::InstructionLimits;

use crate::live::LiveConfig;
use crate::reload::settings_of;
use crate::worker_file::{FileError, WorkerFile};

const THINKING_PIN_TTL: Duration = Duration::from_secs(3600);

pub struct WorkerConfig {
    pub processes: meepo_tools::processes::Limits,
    /// Base URL of the server, e.g. `ws://host:8080`.
    pub server_url: String,
    /// The enrollment token issued by the server for a space.
    pub token: String,
    /// Holds the worker id and the session journals.
    pub data_dir: PathBuf,
    /// Local instructions and ordered skill sources resolved at startup.
    pub sources: crate::prompt::Sources,
    /// Name shown in the Console's worker list.
    pub hostname: String,
    pub max_slots: u32,
    pub max_subagents: u32,
    pub subagent_tools: Vec<String>,
    pub max_model_requests: Option<u32>,
    pub tags: Vec<String>,
    /// First pause after a lost connection; doubles up to `reconnect_max`.
    pub reconnect_initial: Duration,
    pub reconnect_max: Duration,
    /// How much of a project's `AGENTS.md` a tool result and a compaction note may carry.
    pub instruction_limits: InstructionLimits,
    /// How long an idle session keeps the default thinking level it started with.
    pub thinking_pin_ttl: Duration,
    /// The settings that change while the worker runs, and who holds which version.
    pub live: Arc<LiveConfig>,
    /// A thinking level fixed by the environment; a reload of the file cannot change it.
    pub thinking_pin: Option<ReasoningEffort>,
    /// The configuration file that is watched for changes.
    pub config_path: Option<PathBuf>,
}

/// Why the worker cannot start from its configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{0} is required")]
    Missing(&'static str),
    #[error("{name}: {reason}")]
    Invalid { name: &'static str, reason: String },
    #[error(transparent)]
    File(#[from] FileError),
    #[error("cannot connect the MCP servers: {0}")]
    Extension(#[from] meepo_extensions::Error),
}

impl WorkerConfig {
    /// Explicit filesystem sources let embedded workers run without consulting the host home.
    pub fn new(
        server_url: String,
        token: String,
        data_dir: PathBuf,
        skill_dirs: Vec<PathBuf>,
    ) -> WorkerConfig {
        WorkerConfig {
            processes: Default::default(),
            server_url,
            token,
            sources: crate::prompt::Sources {
                skill_dirs,
                ..Default::default()
            },
            data_dir,
            hostname: "unknown-host".to_owned(),
            max_slots: 4,
            max_subagents: 10,
            subagent_tools: vec![],
            max_model_requests: None,
            tags: vec![],
            reconnect_initial: Duration::from_millis(500),
            reconnect_max: Duration::from_secs(10),
            instruction_limits: InstructionLimits::default(),
            thinking_pin_ttl: THINKING_PIN_TTL,
            live: Arc::new(LiveConfig::empty(THINKING_PIN_TTL)),
            thinking_pin: None,
            config_path: None,
        }
    }

    /// Reads the configuration file (`MEEPO_WORKER_CONFIG`, else `~/.meepo/worker.toml`; a missing
    /// file is fine), applies `env` over it and connects the MCP servers the file names.
    pub async fn load(env: &dyn Fn(&str) -> Option<String>) -> Result<WorkerConfig, ConfigError> {
        let path = env("MEEPO_WORKER_CONFIG")
            .map(PathBuf::from)
            .or_else(|| env("HOME").map(|home| PathBuf::from(home).join(".meepo/worker.toml")));
        let file = match &path {
            Some(path) => WorkerFile::read(path)?,
            None => WorkerFile::default(),
        };
        let mut config = WorkerConfig::resolve(env, &file)?;
        config.live = Arc::new(
            LiveConfig::connect(
                settings_of(&file, config.thinking_pin),
                config.thinking_pin_ttl,
            )
            .await?,
        );
        config.config_path = path;
        Ok(config)
    }

    /// `env` over `file` over the defaults. Nothing is connected.
    pub fn resolve(
        env: &dyn Fn(&str) -> Option<String>,
        file: &WorkerFile,
    ) -> Result<WorkerConfig, ConfigError> {
        let server_url = env("MEEPO_SERVER_URL")
            .or_else(|| file.server_url.clone())
            .ok_or(ConfigError::Missing("MEEPO_SERVER_URL (or serverUrl)"))?;
        let token = env("MEEPO_WORKER_TOKEN")
            .or_else(|| file.enrollment_token.clone())
            .ok_or(ConfigError::Missing(
                "MEEPO_WORKER_TOKEN (or enrollmentToken)",
            ))?;
        let data_dir = env("MEEPO_WORKER_DIR")
            .map(PathBuf::from)
            .or_else(|| file.data_dir.clone())
            .unwrap_or_else(|| PathBuf::from("meepo-worker-data"));
        let mut config = WorkerConfig::new(server_url, token, data_dir, skill_dirs(env, file)?);
        let home = env("HOME").filter(|s| !s.is_empty()).map(PathBuf::from);
        let expand = |path: PathBuf| -> Result<PathBuf, ConfigError> {
            if path.as_os_str().is_empty() {
                return Err(invalid("trustedProjectRoots", "empty path"));
            }
            match path.strip_prefix("~") {
                Ok(rest) => Ok(home
                    .as_ref()
                    .ok_or(ConfigError::Missing("HOME"))?
                    .join(rest)),
                Err(_) => Ok(path),
            }
        };
        config.sources.instructions_file = match env("MEEPO_INSTRUCTIONS_FILE")
            .map(PathBuf::from)
            .or_else(|| file.instructions_file.clone())
        {
            Some(p) if p.as_os_str().is_empty() => None,
            Some(p) => Some(expand(p)?),
            None => home.as_ref().map(|h| h.join(".agents/AGENTS.md")),
        };
        config.sources.trusted_project_roots = file
            .trusted_project_roots
            .iter()
            .cloned()
            .map(expand)
            .collect::<Result<_, _>>()?;
        if let Some(slots) = number(env, "MEEPO_MAX_SLOTS")?.or(file.max_slots) {
            if !(1..=128).contains(&slots) {
                return Err(invalid("MEEPO_MAX_SLOTS", "must be 1 to 128"));
            }
            config.max_slots = slots;
        }
        if !file.processes.valid() {
            return Err(invalid("processes", "invalid process limits"));
        }
        config.processes = file.processes.clone();
        config.subagent_tools = file.subagent_tools.clone();
        config.max_subagents = number(env, "MEEPO_MAX_SUBAGENTS")?
            .or(file.max_subagents)
            .unwrap_or(10);
        config.max_model_requests =
            number(env, "MEEPO_MAX_MODEL_REQUESTS")?.or(file.max_model_requests);
        if config.max_subagents > 1024 {
            return Err(invalid("MEEPO_MAX_SUBAGENTS", "must be 0 to 1024"));
        }
        if config
            .max_model_requests
            .is_some_and(|n| !(1..=1024).contains(&n))
        {
            return Err(invalid("MEEPO_MAX_MODEL_REQUESTS", "must be 1 to 1024"));
        }
        if let Some(tags) = env("MEEPO_TAGS")
            .map(|list| list.split(',').map(str::trim).map(str::to_owned).collect())
            .or_else(|| file.tags.clone())
        {
            config.tags = tags.into_iter().filter(|tag| !tag.is_empty()).collect();
        }
        if let Some(millis) =
            number::<u64>(env, "MEEPO_THINKING_PIN_TTL_MS")?.or(file.thinking_pin_ttl_ms)
        {
            if millis < 1000 {
                return Err(invalid(
                    "MEEPO_THINKING_PIN_TTL_MS",
                    "must be at least 1000",
                ));
            }
            config.thinking_pin_ttl = Duration::from_millis(millis);
        }
        config.thinking_pin = env("MEEPO_THINKING_LEVEL")
            .map(|level| match level.as_str() {
                "low" => Ok(ReasoningEffort::Low),
                "high" => Ok(ReasoningEffort::High),
                "max" => Ok(ReasoningEffort::Max),
                _ => Err(invalid("MEEPO_THINKING_LEVEL", "must be low, high or max")),
            })
            .transpose()?;
        config.instruction_limits = instruction_limits(env, file)?;
        Ok(config)
    }
}

/// An explicit list replaces the default, even when it is empty.
fn skill_dirs(
    env: &dyn Fn(&str) -> Option<String>,
    file: &WorkerFile,
) -> Result<Vec<PathBuf>, ConfigError> {
    if env("MEEPO_SKILLS_DIR").is_some() {
        return Err(invalid(
            "MEEPO_SKILLS_DIR",
            "use MEEPO_SKILL_DIRS for the search path",
        ));
    }
    let home = env("HOME").filter(|s| !s.is_empty()).map(PathBuf::from);
    let dirs = match env("MEEPO_SKILL_DIRS") {
        Some(paths) if paths.is_empty() => Vec::new(),
        Some(paths) => std::env::split_paths(&paths).collect(),
        None => match &file.skill_dirs {
            Some(dirs) => dirs.clone(),
            None => return Ok(home.into_iter().map(|h| h.join(".agents/skills")).collect()),
        },
    };
    dirs.into_iter()
        .map(|path| {
            if path.as_os_str().is_empty() {
                return Err(invalid("skillDirs", "empty path in skill search list"));
            }
            match path.strip_prefix("~") {
                Ok(rest) => Ok(home
                    .as_ref()
                    .ok_or(ConfigError::Missing("HOME for skillDirs"))?
                    .join(rest)),
                Err(_) => Ok(path),
            }
        })
        .collect()
}

fn instruction_limits(
    env: &dyn Fn(&str) -> Option<String>,
    file: &WorkerFile,
) -> Result<InstructionLimits, ConfigError> {
    let file_bytes = number(env, "MEEPO_PROJECT_INSTRUCTION_FILE_BYTES")?
        .or(file.project_instruction_file_bytes);
    let total_bytes = number(env, "MEEPO_PROJECT_INSTRUCTION_TOTAL_BYTES")?
        .or(file.project_instruction_total_bytes);
    if file_bytes.is_none() && total_bytes.is_none() {
        return Ok(InstructionLimits::default());
    }
    let (default_file, default_total) = InstructionLimits::default().sizes();
    InstructionLimits::new(
        file_bytes.unwrap_or(default_file),
        total_bytes.unwrap_or(default_total),
    )
    .map_err(|reason| invalid("project instruction limits", &reason))
}

fn number<T: std::str::FromStr>(
    env: &dyn Fn(&str) -> Option<String>,
    name: &'static str,
) -> Result<Option<T>, ConfigError> {
    env(name)
        .map(|value| value.parse().map_err(|_| invalid(name, "must be a number")))
        .transpose()
}

fn invalid(name: &'static str, reason: &str) -> ConfigError {
    ConfigError::Invalid {
        name,
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn env(pairs: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: HashMap<&str, &str> = pairs.iter().copied().collect();
        move |name| map.get(name).map(|value| (*value).to_owned())
    }

    fn file(text: &str) -> WorkerFile {
        WorkerFile::parse(text, false).unwrap()
    }

    #[test]
    fn skills_default_to_the_account_and_configured_lists_replace_all_lower_sources() {
        let home = env(&[("HOME", "/home/me")]);
        assert_eq!(
            skill_dirs(&home, &WorkerFile::default()).unwrap(),
            [PathBuf::from("/home/me/.agents/skills")]
        );
        let configured = file(r#"skillDirs = ["~/first", "/opt/second"]"#);
        assert_eq!(
            skill_dirs(&home, &configured).unwrap(),
            [
                PathBuf::from("/home/me/first"),
                PathBuf::from("/opt/second")
            ]
        );
        assert!(
            skill_dirs(&home, &file("skillDirs = []"))
                .unwrap()
                .is_empty()
        );
        assert!(
            skill_dirs(&env(&[]), &WorkerFile::default())
                .unwrap()
                .is_empty()
        );
        assert!(skill_dirs(&env(&[]), &configured).is_err());
        assert!(skill_dirs(&home, &file(r#"skillDirs = [""]"#)).is_err());
        let override_env = env(&[("MEEPO_SKILL_DIRS", "/custom")]);
        assert_eq!(
            skill_dirs(&override_env, &configured).unwrap(),
            [PathBuf::from("/custom")]
        );
        assert!(
            skill_dirs(&env(&[("MEEPO_SKILL_DIRS", "")]), &configured)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_environment_wins_over_the_file_which_wins_over_the_defaults() {
        let from_file = file(
            "serverUrl = \"ws://file\"\nenrollmentToken = \"t-file\"\nmaxSlots = 2\ntags = [\"a\"]\n",
        );
        let config = WorkerConfig::resolve(
            &env(&[("MEEPO_SERVER_URL", "ws://env"), ("MEEPO_MAX_SLOTS", "7")]),
            &from_file,
        )
        .unwrap();
        assert_eq!(config.server_url, "ws://env");
        assert_eq!(config.token, "t-file");
        assert_eq!(config.max_slots, 7);
        assert_eq!(config.tags, ["a"]);
        assert_eq!(config.thinking_pin_ttl, THINKING_PIN_TTL);
    }

    #[test]
    fn the_server_and_the_token_are_required() {
        let error = WorkerConfig::resolve(&env(&[]), &WorkerFile::default())
            .err()
            .unwrap();
        assert!(matches!(error, ConfigError::Missing(_)));
    }

    #[test]
    fn out_of_range_values_are_refused_at_startup() {
        let base = [("MEEPO_SERVER_URL", "ws://h"), ("MEEPO_WORKER_TOKEN", "t")];
        let with = |extra: (&'static str, &'static str)| {
            let mut pairs = base.to_vec();
            pairs.push(extra);
            WorkerConfig::resolve(&env(&pairs), &WorkerFile::default()).err()
        };
        assert!(with(("MEEPO_MAX_SLOTS", "0")).is_some());
        assert!(with(("MEEPO_MAX_SLOTS", "many")).is_some());
        assert!(with(("MEEPO_THINKING_PIN_TTL_MS", "10")).is_some());
        assert!(with(("MEEPO_THINKING_LEVEL", "extreme")).is_some());
        assert!(with(("MEEPO_THINKING_LEVEL", "max")).is_none());
    }
}
