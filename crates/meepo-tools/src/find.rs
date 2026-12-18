//! The `find` tool: files and directories by glob, respecting ignore files.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use globset::{Glob, GlobBuilder, GlobMatcher};
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::call::{Outcome, into_output, limit_of, parse_args};
use crate::truncate::{MAX_BYTES, format_size, truncate_head_by_bytes, with_notices};
use crate::walk::walker;
use crate::workspace::Workspace;

const DEFAULT_LIMIT: usize = 1000;

/// Finds paths by glob.
pub struct FindTool {
    workspace: Workspace,
}

impl FindTool {
    pub fn new(workspace: Workspace) -> Self {
        Self { workspace }
    }
}

#[derive(Deserialize)]
struct Args {
    pattern: String,
    path: Option<String>,
    limit: Option<f64>,
}

#[async_trait]
impl Tool for FindTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: meepo_protocol::tool::FIND.to_owned(),
            description: format!(
                "Search for files by glob pattern. Returns matching file paths relative to the search directory. Respects .gitignore. Output is truncated to {DEFAULT_LIMIT} results or {}KB (whichever is hit first).",
                MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Glob pattern relative to the search directory, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"},
                    "path": {"type": "string", "description": "Directory to search in (default: current directory)"},
                    "limit": {"type": "number", "description": "Maximum number of results (default: 1000)"},
                },
                "required": ["pattern"],
            }),
        }
    }

    async fn call(&self, _call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        into_output(self.find(args, cancel).await)
    }
}

impl FindTool {
    async fn find(&self, args: Value, cancel: CancellationToken) -> Outcome {
        let Args {
            pattern,
            path,
            limit,
        } = parse_args(args)?;
        let root = self.workspace.resolve(path.as_deref().unwrap_or("."));
        let limit = limit_of(limit, DEFAULT_LIMIT);
        let metadata = tokio::fs::metadata(&root)
            .await
            .map_err(|_| format!("Path not found: {}", root.display()))?;
        if !metadata.is_dir() {
            return Err(format!("Not a directory: {}", root.display()));
        }
        let matcher = Matcher::new(&pattern, &root)?;
        let found =
            tokio::task::spawn_blocking(move || search(&root, &matcher, limit + 1, &cancel))
                .await
                .map_err(|error| error.to_string())??;
        render(found, limit)
    }
}

fn render(mut found: Vec<String>, limit: usize) -> Outcome {
    if found.is_empty() {
        return Ok("No files found matching pattern".to_owned());
    }
    let limit_reached = found.len() > limit;
    found.truncate(limit);
    let cut = truncate_head_by_bytes(&found.join("\n"));
    let mut notices = Vec::new();
    if limit_reached {
        notices.push(format!(
            "{limit} results limit reached. Use limit={} for more, or refine pattern",
            limit * 2
        ));
    }
    if cut.truncated() {
        notices.push(format!("{} limit reached", format_size(MAX_BYTES)));
    }
    Ok(with_notices(cut.content, &notices))
}

/// A glob that is matched against file names, or against whole paths when it has a slash.
struct Matcher {
    glob: GlobMatcher,
    whole_path: bool,
}

impl Matcher {
    fn new(pattern: &str, root: &Path) -> Result<Self, String> {
        let mut pattern = pattern;
        while let Some(rest) = pattern.strip_prefix("./") {
            pattern = rest;
        }
        let whole_path = pattern.contains('/');
        // Lowercase patterns match any case, like fd's smart case.
        let ignore_case = pattern == pattern.to_lowercase();
        let full = if whole_path && !pattern.starts_with('/') {
            format!("{}/{pattern}", escape(&root.to_string_lossy()))
        } else {
            pattern.to_owned()
        };
        let glob: Glob = GlobBuilder::new(&full)
            .case_insensitive(ignore_case)
            .literal_separator(true)
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            glob: glob.compile_matcher(),
            whole_path,
        })
    }

    fn matches(&self, path: &Path) -> bool {
        if self.whole_path {
            self.glob.is_match(path)
        } else {
            path.file_name()
                .is_some_and(|name| self.glob.is_match(name))
        }
    }
}

/// Backslash-escapes the characters a glob treats specially.
fn escape(text: &str) -> String {
    let text = text.trim_end_matches('/');
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']' | '{' | '}') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Paths under `root` that match, relative to it, directories with a trailing slash; stops after
/// `wanted` of them.
fn search(
    root: &Path,
    matcher: &Matcher,
    wanted: usize,
    cancel: &CancellationToken,
) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    for entry in walker(root).build().flatten() {
        if cancel.is_cancelled() {
            return Err("Operation aborted".to_owned());
        }
        if entry.depth() == 0 || !matcher.matches(entry.path()) {
            continue;
        }
        let relative: PathBuf = entry
            .path()
            .strip_prefix(root)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| entry.path().to_path_buf());
        let mut text = relative.to_string_lossy().into_owned();
        if entry.file_type().is_some_and(|kind| kind.is_dir()) {
            text.push('/');
        }
        found.push(text);
        if found.len() >= wanted {
            break;
        }
    }
    Ok(found)
}
