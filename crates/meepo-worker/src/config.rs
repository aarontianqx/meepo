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

const SESSION_TTL: Duration = Duration::from_secs(3600);

pub struct WorkerConfig {
    /// Base URL of the server, e.g. `ws://host:8080`.
    pub server_url: String,
    /// The enrollment token issued by the server for a space.
    pub token: String,
    /// Holds the worker id and the session journals.
    pub data_dir: PathBuf,
    /// Scanned for skills when a session or ticket starts cold; never the personal `~/.agents`.
    pub skills_dir: PathBuf,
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
    /// How long an idle session keeps the MCP tools and default thinking level it started with.
    pub session_ttl: Duration,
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
    /// Defaults for everything but the server, the token and the data directory.
    pub fn new(server_url: String, token: String, data_dir: PathBuf) -> WorkerConfig {
        let skills_dir = data_dir.join("skills");
        WorkerConfig {
            server_url,
            token,
            skills_dir: skills_dir.clone(),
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
            session_ttl: SESSION_TTL,
            live: Arc::new(LiveConfig::empty(SESSION_TTL).with_skills_dir(skills_dir)),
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
            LiveConfig::connect(settings_of(&file, config.thinking_pin), config.session_ttl)
                .await?
                .with_skills_dir(config.skills_dir.clone()),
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
        let mut config = WorkerConfig::new(server_url, token, data_dir);
        if let Some(dir) = env("MEEPO_SKILLS_DIR")
            .map(PathBuf::from)
            .or_else(|| file.skills_dir.clone())
        {
            config.skills_dir = expand_home(dir, env("HOME"));
        }
        if let Some(slots) = number(env, "MEEPO_MAX_SLOTS")?.or(file.max_slots) {
            if !(1..=128).contains(&slots) {
                return Err(invalid("MEEPO_MAX_SLOTS", "must be 1 to 128"));
            }
            config.max_slots = slots;
        }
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
        if let Some(millis) = number::<u64>(env, "MEEPO_SESSION_TTL_MS")?.or(file.session_ttl_ms) {
            if millis < 1000 {
                return Err(invalid("MEEPO_SESSION_TTL_MS", "must be at least 1000"));
            }
            config.session_ttl = Duration::from_millis(millis);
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

/// A leading `~` stands for the home directory, as in a shell.
fn expand_home(path: PathBuf, home: Option<String>) -> PathBuf {
    match (path.strip_prefix("~"), home) {
        (Ok(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => path,
    }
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
    fn skills_come_from_the_data_directory_unless_configured_and_a_tilde_is_the_home() {
        let base = [("MEEPO_SERVER_URL", "ws://x"), ("MEEPO_WORKER_TOKEN", "t")];
        let with = |extra: &[(&'static str, &'static str)]| {
            let pairs: Vec<_> = base.iter().chain(extra).copied().collect();
            WorkerConfig::resolve(&env(&pairs), &WorkerFile::default()).unwrap()
        };
        assert_eq!(
            with(&[("MEEPO_WORKER_DIR", "/data")]).skills_dir,
            PathBuf::from("/data/skills")
        );
        let home = [
            ("HOME", "/home/me"),
            ("MEEPO_SKILLS_DIR", "~/.agents/skills"),
        ];
        assert_eq!(
            with(&home).skills_dir,
            PathBuf::from("/home/me/.agents/skills")
        );
        let from_file = file("skillsDir = \"/opt/skills\"\n");
        let config = WorkerConfig::resolve(&env(&base), &from_file).unwrap();
        assert_eq!(config.skills_dir, PathBuf::from("/opt/skills"));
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
        assert_eq!(config.session_ttl, SESSION_TTL);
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
        assert!(with(("MEEPO_SESSION_TTL_MS", "10")).is_some());
        assert!(with(("MEEPO_THINKING_LEVEL", "extreme")).is_some());
        assert!(with(("MEEPO_THINKING_LEVEL", "max")).is_none());
    }
}
