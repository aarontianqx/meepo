//! The `ls` tool: one directory's entries, sorted, directories marked with a slash.

use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::call::{Outcome, into_output, limit_of, parse_args};
use crate::truncate::{MAX_BYTES, format_size, truncate_head_by_bytes, with_notices};
use crate::workspace::Workspace;

const DEFAULT_LIMIT: usize = 500;

/// Lists directories.
pub struct LsTool {
    workspace: Workspace,
}

impl LsTool {
    pub fn new(workspace: Workspace) -> Self {
        Self { workspace }
    }
}

#[derive(Deserialize)]
struct Args {
    path: Option<String>,
    limit: Option<f64>,
}

#[async_trait]
impl Tool for LsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: meepo_protocol::tool::LS.to_owned(),
            description: format!(
                "List directory contents. Returns entries sorted alphabetically, with '/' suffix for directories. Includes dotfiles. Output is truncated to {DEFAULT_LIMIT} entries or {}KB (whichever is hit first).",
                MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Directory to list (default: current directory)"},
                    "limit": {"type": "number", "description": "Maximum number of entries to return (default: 500)"},
                },
            }),
        }
    }

    async fn call(&self, _call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        into_output(self.list(args, cancel).await)
    }
}

impl LsTool {
    async fn list(&self, args: Value, cancel: CancellationToken) -> Outcome {
        let Args { path, limit } = parse_args(args)?;
        let directory = self.workspace.resolve(path.as_deref().unwrap_or("."));
        let limit = limit_of(limit, DEFAULT_LIMIT);

        let metadata = tokio::fs::metadata(&directory)
            .await
            .map_err(|_| format!("Path not found: {}", directory.display()))?;
        if !metadata.is_dir() {
            return Err(format!("Not a directory: {}", directory.display()));
        }
        let mut reader = tokio::fs::read_dir(&directory)
            .await
            .map_err(|error| format!("Cannot read directory: {error}"))?;
        let mut names = Vec::new();
        while let Some(entry) = reader
            .next_entry()
            .await
            .map_err(|error| format!("Cannot read directory: {error}"))?
        {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort_by_cached_key(|name| name.to_lowercase());

        let mut listed = Vec::new();
        let mut limit_reached = false;
        for name in names {
            if cancel.is_cancelled() {
                return Err("Operation aborted".to_owned());
            }
            if listed.len() >= limit {
                limit_reached = true;
                break;
            }
            // `metadata` follows symlinks; an entry that cannot be inspected (a dangling link) is
            // left out.
            let Ok(entry) = tokio::fs::metadata(directory.join(&name)).await else {
                continue;
            };
            listed.push(if entry.is_dir() {
                format!("{name}/")
            } else {
                name
            });
        }
        if listed.is_empty() {
            return Ok("(empty directory)".to_owned());
        }

        let cut = truncate_head_by_bytes(&listed.join("\n"));
        let mut notices = Vec::new();
        if limit_reached {
            notices.push(format!(
                "{limit} entries limit reached. Use limit={} for more",
                limit * 2
            ));
        }
        if cut.truncated() {
            notices.push(format!("{} limit reached", format_size(MAX_BYTES)));
        }
        Ok(with_notices(cut.content, &notices))
    }
}
