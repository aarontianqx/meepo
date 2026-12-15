//! The `write` tool: creates or overwrites a file, making its parent directories.

use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::call::{Outcome, into_output, io_failure, parse_args};
use crate::file_lock::FileLocks;
use crate::workspace::Workspace;

/// Writes whole files.
pub struct WriteTool {
    workspace: Workspace,
    locks: FileLocks,
}

impl WriteTool {
    pub(crate) fn new(workspace: Workspace, locks: FileLocks) -> Self {
        Self { workspace, locks }
    }
}

#[derive(Deserialize)]
struct Args {
    path: String,
    content: String,
}

#[async_trait]
impl Tool for WriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write".to_owned(),
            description: "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path to the file to write (relative or absolute)"},
                    "content": {"type": "string", "description": "Content to write to the file"},
                },
                "required": ["path", "content"],
            }),
        }
    }

    async fn call(&self, _call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        into_output(self.write(args, cancel).await)
    }
}

impl WriteTool {
    async fn write(&self, args: Value, cancel: CancellationToken) -> Outcome {
        let Args { path, content } = parse_args(args)?;
        let absolute = self.workspace.resolve(&path);
        let _guard = self.locks.lock(&absolute).await;
        let aborted = || {
            cancel
                .is_cancelled()
                .then(|| "Operation aborted".to_owned())
        };
        if let Some(error) = aborted() {
            return Err(error);
        }
        if let Some(dir) = absolute.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(|error| io_failure(&error, "mkdir", dir))?;
        }
        if let Some(error) = aborted() {
            return Err(error);
        }
        tokio::fs::write(&absolute, content)
            .await
            .map_err(|error| io_failure(&error, "open", &absolute))?;
        Ok(format!("Successfully wrote to {path}"))
    }
}
