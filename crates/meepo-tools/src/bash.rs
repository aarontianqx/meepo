//! The `bash` tool: one shell command in the task directory, its output cut to the tail.

use std::time::Duration;

use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::call::{Outcome, into_output, parse_args};
use crate::output_tail::{OutputTail, Snapshot};
use crate::shell_process::{Finished, Invocation, run};
use crate::truncate::{Limit, MAX_BYTES, MAX_LINES, format_size};
use crate::workspace::Workspace;

/// One year bounds explicit execution deadlines independently of foreground waits.
const MAX_TIMEOUT_MS: f64 = 31_536_000_000.0;

/// Runs shell commands.
pub struct BashTool {
    workspace: Workspace,
    pub(crate) scope: Option<crate::processes::Scope>,
    env: Vec<(String, String)>,
}

impl BashTool {
    /// `env` is set on top of the worker's environment, which loses its `MEEPO_*` variables.
    pub fn new(workspace: Workspace, env: Vec<(String, String)>) -> Self {
        Self {
            workspace,
            env,
            scope: None,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Args {
    #[serde(default)]
    pub background: bool,
    #[serde(default)]
    pub description: String,
    pub notify: Option<bool>,
    pub command: String,
    pub timeout: Option<f64>,
}

#[async_trait]
impl Tool for BashTool {
    fn spec(&self) -> ToolSpec {
        let mut spec = ToolSpec {
            name: "bash".to_owned(),
            description: format!(
                "Run a shell command in the working directory. Inspect files with read. Bash enables pipefail. Run tests separately. If you capture an exit code to print diagnostics, finish with exit \"$rc\" to preserve it. Distinguish no matches or early pipe closure (SIGPIPE) from real failures. \
                 Use separate calls for independent commands: concatenated output can merge values \
                 when a file lacks a final newline. Returns the last {MAX_LINES} lines or {} KiB \
                 of combined stdout and stderr. Longer output is saved to a file. Timeout is in seconds.",
                MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "activity":meepo_protocol::tool::Activity::parameter(),
                    "command": {"type": "string", "description": "Shell command to execute"},
                    "timeout": {"type": "number", "exclusiveMinimum":0,"maximum":MAX_TIMEOUT_MS / 1000.0, "description": "Timeout in seconds (optional, no default timeout)"},
                },
                "required": ["command", "activity"],
            }),
        };
        if let Some(scope) = &self.scope {
            scope.describe(&mut spec);
        }
        spec
    }

    async fn call(&self, _call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        into_output(self.execute(args, cancel).await)
    }
}

impl BashTool {
    async fn execute(&self, args: Value, cancel: CancellationToken) -> Outcome {
        let args: Args = parse_args(args)?;
        if let Some(scope) = &self.scope {
            return scope
                .execute(args, self.workspace.root(), &self.env, cancel)
                .await;
        }
        if args.background {
            return Err("Background execution is unavailable for this role".into());
        }
        let Args {
            command, timeout, ..
        } = args;
        let limit = timeout.map(timeout_of).transpose()?;
        if cancel.is_cancelled() {
            return Err("aborted".to_owned());
        }
        let mut output = OutputTail::new(self.workspace.root());
        let finished = run(
            Invocation {
                command: &command,
                cwd: self.workspace.root(),
                env: &self.env,
                timeout: limit,
            },
            &cancel,
            |data| output.append(data),
        )
        .await?;
        let snapshot = output.snapshot();
        render(finished, &snapshot, timeout)
    }
}

pub(crate) fn render(finished: Finished, snapshot: &Snapshot, timeout: Option<f64>) -> Outcome {
    match finished {
        Finished::Exited(code) => {
            let text = display(snapshot, "(no output)");
            if code == 0 {
                Ok(text)
            } else {
                let mut status = format!("Command exited with code {code}");
                if code == 141 {
                    status.push_str(". Possible SIGPIPE: a downstream reader may have closed early. Verify the pipeline before treating the output as complete.");
                }
                Err(with_status(&text, &status))
            }
        }
        Finished::Aborted => Err(with_status(&display(snapshot, ""), "Command aborted")),
        Finished::TimedOut { shell_exit } => {
            let seconds = timeout.unwrap_or_default();
            let mut status = format!("Command timed out after {seconds} seconds");
            if let Some(exit) = shell_exit {
                status.push_str(&format!(
                        ". The shell exited with code {} after {} seconds, but background processes it started kept writing output until the timeout.",
                        exit.code, exit.after_seconds
                    ));
            }
            Err(with_status(&display(snapshot, ""), &status))
        }
    }
}

pub(crate) fn timeout_of(seconds: f64) -> Result<Duration, String> {
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err("Invalid timeout: must be a finite number of seconds".to_owned());
    }
    if seconds * 1000.0 > MAX_TIMEOUT_MS {
        return Err(format!(
            "Invalid timeout: maximum is {} seconds",
            MAX_TIMEOUT_MS / 1000.0
        ));
    }
    Ok(Duration::from_secs_f64(seconds))
}

/// The output as the model sees it, with a notice when only its tail is shown.
fn display(snapshot: &Snapshot, when_empty: &str) -> String {
    let truncation = &snapshot.truncation;
    let mut text = if truncation.content.is_empty() {
        when_empty.to_owned()
    } else {
        truncation.content.clone()
    };
    let Some(limit) = truncation.truncated_by else {
        return text;
    };
    let full = snapshot.full_output.as_ref().map_or_else(
        || "unavailable".to_owned(),
        |path| path.display().to_string(),
    );
    let first = truncation.total_lines - truncation.output_lines + 1;
    let last = truncation.total_lines;
    let notice = if truncation.last_line_partial {
        format!(
            "[Showing last {} of line {last} (line is {}). Full output: {full}]",
            format_size(truncation.output_bytes),
            format_size(snapshot.last_line_bytes),
        )
    } else if limit == Limit::Lines {
        format!(
            "[Showing lines {first}-{last} of {}. Full output: {full}]",
            truncation.total_lines
        )
    } else {
        format!(
            "[Showing lines {first}-{last} of {} ({} limit). Full output: {full}]",
            truncation.total_lines,
            format_size(MAX_BYTES)
        )
    };
    text.push_str("\n\n");
    text.push_str(&notice);
    text
}

fn with_status(text: &str, status: &str) -> String {
    if text.is_empty() {
        status.to_owned()
    } else {
        format!("{text}\n\n{status}")
    }
}
