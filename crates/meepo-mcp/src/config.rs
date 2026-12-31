//! The `[mcp.<server>]` tables of `worker.toml`.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

/// How long a connection (handshake plus tool discovery) may take unless configured.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one tool call may take unless configured.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// The configured servers by name; sorted, so the tool catalog is stable.
pub type McpConfig = BTreeMap<String, ServerConfig>;

/// One external server: a child process spoken to over stdio (`command`) or a Streamable HTTP
/// endpoint (`url`), never both.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub spaces: Vec<String>,
    #[serde(default)]
    pub exports: Vec<String>,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub allow_tickets: bool,
    #[serde(default)]
    pub deferred: Vec<String>,
    pub authorization_env: Option<String>,
    pub cwd: Option<std::path::PathBuf>,
    #[serde(skip)]
    pub isolated: bool,
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// Added to the worker's environment (minus `MEEPO_*`) for the child process.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Bounds the connection (default 30 s) and each call (default 60 s).
    pub timeout_seconds: Option<u64>,
}

/// What a server is reached through.
pub(crate) enum Transport<'a> {
    Stdio {
        command: &'a str,
        args: &'a [String],
        env: &'a BTreeMap<String, String>,
    },
    Http {
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
    },
}

/// Why a configuration is refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("MCP server name `{0}` must be letters, digits, `_` or `-`")]
    Name(String),
    #[error("MCP server `{0}` needs exactly one of `command` and `url`")]
    Transport(String),
    #[error("MCP server `{0}` has a zero timeout")]
    Timeout(String),
}

/// Checks every server of `config`.
pub fn validate(config: &McpConfig) -> Result<(), ConfigError> {
    for (name, server) in config {
        let valid_name = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid_name {
            return Err(ConfigError::Name(name.clone()));
        }
        server.transport(name)?;
        if server.timeout_seconds == Some(0) {
            return Err(ConfigError::Timeout(name.clone()));
        }
    }
    Ok(())
}

impl ServerConfig {
    pub(crate) fn transport(&self, name: &str) -> Result<Transport<'_>, ConfigError> {
        match (&self.command, &self.url) {
            (Some(command), None) => Ok(Transport::Stdio {
                command,
                args: &self.args,
                env: &self.env,
            }),
            (None, Some(url)) => Ok(Transport::Http {
                url,
                headers: &self.headers,
            }),
            _ => Err(ConfigError::Transport(name.to_owned())),
        }
    }

    pub(crate) fn connect_timeout(&self) -> Duration {
        self.timeout_seconds
            .map_or(CONNECT_TIMEOUT, Duration::from_secs)
    }

    pub(crate) fn call_timeout(&self) -> Duration {
        self.timeout_seconds
            .map_or(CALL_TIMEOUT, Duration::from_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> McpConfig {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_server_has_either_a_command_or_a_url() {
        assert_eq!(
            validate(&parse(
                r#"{"a":{"command":"x"},"b":{"url":"http://h/mcp"}}"#
            )),
            Ok(())
        );
        assert_eq!(
            validate(&parse(r#"{"a":{}}"#)),
            Err(ConfigError::Transport("a".into()))
        );
        assert_eq!(
            validate(&parse(r#"{"a":{"command":"x","url":"http://h"}}"#)),
            Err(ConfigError::Transport("a".into()))
        );
    }

    #[test]
    fn names_are_limited_to_the_alphabet_of_tool_names() {
        assert_eq!(
            validate(&parse(r#"{"a b":{"command":"x"}}"#)),
            Err(ConfigError::Name("a b".into()))
        );
        assert_eq!(validate(&parse(r#"{"a_b-1":{"command":"x"}}"#)), Ok(()));
    }

    #[test]
    fn timeouts_default_per_phase_and_one_value_bounds_both() {
        let server = ServerConfig::default();
        assert_eq!(server.connect_timeout(), Duration::from_secs(30));
        assert_eq!(server.call_timeout(), Duration::from_secs(60));
        let server = ServerConfig {
            timeout_seconds: Some(5),
            ..ServerConfig::default()
        };
        assert_eq!(server.connect_timeout(), Duration::from_secs(5));
        assert_eq!(server.call_timeout(), Duration::from_secs(5));
    }

    #[test]
    fn an_unknown_key_is_refused_so_a_typo_does_not_pass_silently() {
        assert!(serde_json::from_str::<McpConfig>(r#"{"a":{"comand":"x"}}"#).is_err());
    }
}
