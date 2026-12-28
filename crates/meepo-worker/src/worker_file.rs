//! The `worker.toml` (or `.json`) file: what a worker owner configures outside the environment.

use std::path::{Path, PathBuf};

use meepo_mcp::McpConfig;
use meepo_protocol::reasoning::ReasoningEffort;
use serde::Deserialize;

/// The contents of a worker configuration file. Every key is optional; the environment wins
/// over the file. Reject misspelled keys so a broken override cannot expose personal skills.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkerFile {
    #[serde(default)]
    pub processes: meepo_tools::processes::Limits,
    #[serde(default)]
    pub web: Web,
    pub server_url: Option<String>,
    pub enrollment_token: Option<String>,
    pub data_dir: Option<PathBuf>,
    pub skill_dirs: Option<Vec<PathBuf>>,
    pub instructions_file: Option<PathBuf>,
    #[serde(default)]
    pub trusted_project_roots: Vec<PathBuf>,
    pub max_slots: Option<u32>,
    pub max_subagents: Option<u32>,
    #[serde(default)]
    pub subagent_tools: Vec<String>,
    pub max_model_requests: Option<u32>,
    pub tags: Option<Vec<String>>,
    pub thinking_pin_ttl_ms: Option<u64>,
    pub project_instruction_file_bytes: Option<usize>,
    pub project_instruction_total_bytes: Option<usize>,
    #[serde(default)]
    pub model_defaults: ModelDefaults,
    #[serde(default)]
    pub mcp: McpConfig,
    #[serde(default)]
    pub tool_discovery: bool,
    #[serde(default)]
    pub plugins: meepo_extensions::Plugins,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Web {
    pub fetch: Option<bool>,
}

/// What the worker uses when neither the space nor the model chooses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDefaults {
    pub thinking_level: Option<ReasoningEffort>,
}

/// Why a configuration file could not be used.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid worker configuration: {0}")]
    Parse(String),
    #[error(transparent)]
    Mcp(#[from] meepo_mcp::ConfigError),
}

impl WorkerFile {
    /// Reads the file at `path`; a missing file is an empty configuration.
    pub fn read(path: &Path) -> Result<WorkerFile, FileError> {
        match std::fs::read_to_string(path) {
            Ok(text) => WorkerFile::parse_at(&text, path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(WorkerFile::default()),
            Err(source) => Err(FileError::Read {
                path: path.to_owned(),
                source,
            }),
        }
    }

    pub(crate) fn parse_at(text: &str, path: &Path) -> Result<Self, FileError> {
        let mut file = Self::parse(text, is_json(path))?;
        if let Some(base) = path.parent() {
            for plugin in file.plugins.values_mut() {
                plugin.path = base.join(&plugin.path);
            }
        }
        Ok(file)
    }
    /// Parses `text` as JSON or TOML and checks the MCP servers.
    pub fn parse(text: &str, json: bool) -> Result<WorkerFile, FileError> {
        let file: WorkerFile = if json {
            serde_json::from_str(text).map_err(|e| FileError::Parse(e.to_string()))?
        } else {
            toml::from_str(text).map_err(|e| FileError::Parse(e.to_string()))?
        };
        meepo_mcp::validate(&file.mcp)?;
        Ok(file)
    }
}

/// The file's format follows its extension.
pub fn is_json(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toml_file_carries_settings_modeldefaults_and_servers() {
        let file = WorkerFile::parse(
            r#"
serverUrl = "ws://host:8080"
maxSlots = 2
tags = ["linux"]
skillDirs = ["/custom", "/shared"]

[modelDefaults]
thinkingLevel = "high"

[mcp.local]
command = "node"
args = ["server.mjs"]
timeoutSeconds = 5

[mcp.remote]
url = "https://example.test/mcp"
[mcp.remote.headers]
Authorization = "Bearer x"
"#,
            false,
        )
        .unwrap();
        assert_eq!(file.max_slots, Some(2));
        assert_eq!(
            file.model_defaults.thinking_level,
            Some(ReasoningEffort::High)
        );
        assert_eq!(file.mcp.len(), 2);
        assert_eq!(file.mcp["local"].timeout_seconds, Some(5));
        assert_eq!(file.mcp["remote"].headers["Authorization"], "Bearer x");
    }

    #[test]
    fn an_unknown_directory_key_cannot_silently_enable_default_skills() {
        assert!(WorkerFile::parse("skillDir = []", false).is_err());
    }

    #[test]
    fn json_files_use_the_same_keys() {
        let file =
            WorkerFile::parse(r#"{"tags":["a"],"mcp":{"x":{"command":"c"}}}"#, true).unwrap();
        assert_eq!(file.tags, Some(vec!["a".to_owned()]));
        assert!(file.mcp.contains_key("x"));
    }

    #[test]
    fn a_broken_server_entry_rejects_the_whole_file() {
        let error =
            WorkerFile::parse("[mcp.bad]\ncommand = \"c\"\nurl = \"u\"\n", false).unwrap_err();
        assert!(matches!(error, FileError::Mcp(_)), "{error}");
    }

    #[test]
    fn a_missing_file_is_an_empty_configuration() {
        let file = WorkerFile::read(Path::new("/nonexistent/worker.toml")).unwrap();
        assert_eq!(file, WorkerFile::default());
    }
}
