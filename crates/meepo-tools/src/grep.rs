//! The `grep` tool: matching lines with file names and line numbers, respecting ignore files.

use std::io;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::overrides::OverrideBuilder;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::call::{Outcome, into_output, limit_of, parse_args};
use crate::truncate::{
    MAX_BYTES, MAX_MATCH_LINE, format_size, truncate_head_by_bytes, truncate_line, with_notices,
};
use crate::walk::walker;
use crate::workspace::Workspace;

const DEFAULT_LIMIT: usize = 100;

/// Searches file contents.
pub struct GrepTool {
    workspace: Workspace,
}

impl GrepTool {
    pub fn new(workspace: Workspace) -> Self {
        Self { workspace }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Args {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    ignore_case: Option<bool>,
    literal: Option<bool>,
    context: Option<f64>,
    limit: Option<f64>,
}

#[async_trait]
impl Tool for GrepTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: meepo_protocol::tool::GREP.to_owned(),
            description: format!(
                "Search file contents for a pattern. Returns matching lines with file paths and line numbers. Respects .gitignore. Output is truncated to {DEFAULT_LIMIT} matches or {}KB (whichever is hit first). Long lines are truncated to {MAX_MATCH_LINE} chars.",
                MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Search pattern (regex or literal string)"},
                    "path": {"type": "string", "description": "Directory or file to search (default: current directory)"},
                    "glob": {"type": "string", "description": "Filter files by glob pattern relative to path, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"},
                    "ignoreCase": {"type": "boolean", "description": "Case-insensitive search (default: false)"},
                    "literal": {"type": "boolean", "description": "Treat pattern as literal string instead of regex (default: false)"},
                    "context": {"type": "number", "description": "Number of lines to show before and after each match (default: 0)"},
                    "limit": {"type": "number", "description": "Maximum number of matches to return (default: 100)"},
                },
                "required": ["pattern"],
            }),
        }
    }

    async fn call(&self, _call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        into_output(self.grep(args, cancel).await)
    }
}

impl GrepTool {
    async fn grep(&self, args: Value, cancel: CancellationToken) -> Outcome {
        let args: Args = parse_args(args)?;
        let target = self.workspace.resolve(args.path.as_deref().unwrap_or("."));
        let metadata = tokio::fs::metadata(&target)
            .await
            .map_err(|_| format!("Path not found: {}", target.display()))?;
        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(args.ignore_case.unwrap_or(false))
            .fixed_strings(args.literal.unwrap_or(false))
            .build(&args.pattern)
            .map_err(|error| error.to_string())?;
        let context = match args.context {
            Some(lines) if lines.is_finite() && lines > 0.0 => lines.floor() as usize,
            _ => 0,
        };
        let search = Search {
            target,
            is_dir: metadata.is_dir(),
            glob: args.glob.map(|glob| strip_current_dir(&glob).to_owned()),
            context,
            limit: limit_of(args.limit, DEFAULT_LIMIT),
        };
        let limit = search.limit;
        let hits = tokio::task::spawn_blocking(move || search.run(&matcher, &cancel))
            .await
            .map_err(|error| error.to_string())??;
        Ok(render(hits, limit))
    }
}

/// `./src/*.rs` and `!./src/*.rs` mean `src/*.rs` and `!src/*.rs`.
fn strip_current_dir(glob: &str) -> String {
    let (negation, mut rest) = match glob.strip_prefix('!') {
        Some(rest) => ("!", rest),
        None => ("", glob),
    };
    while let Some(next) = rest.strip_prefix("./") {
        rest = next;
    }
    format!("{negation}{rest}")
}

fn render(hits: Hits, limit: usize) -> String {
    if hits.matches == 0 {
        return "No matches found".to_owned();
    }
    let cut = truncate_head_by_bytes(&hits.lines.join("\n"));
    let mut notices = Vec::new();
    if hits.limit_exceeded {
        notices.push(format!(
            "{limit} matches limit reached. Use limit={} for more, or refine pattern",
            limit * 2
        ));
    }
    if cut.truncated() {
        notices.push(format!("{} limit reached", format_size(MAX_BYTES)));
    }
    if hits.lines_cut {
        notices.push(format!(
            "Some lines truncated to {MAX_MATCH_LINE} chars. Use read tool to see full lines"
        ));
    }
    with_notices(cut.content, &notices)
}

struct Search {
    target: PathBuf,
    is_dir: bool,
    glob: Option<String>,
    context: usize,
    limit: usize,
}

impl Search {
    fn run(
        &self,
        matcher: &grep_regex::RegexMatcher,
        cancel: &CancellationToken,
    ) -> Result<Hits, String> {
        let mut searcher = SearcherBuilder::new()
            .before_context(self.context)
            .after_context(self.context)
            .binary_detection(BinaryDetection::quit(0))
            .build();
        let mut hits = Hits::new(self.limit, self.context);
        if !self.is_dir {
            self.search_file(&mut searcher, matcher, &self.target, &mut hits);
            return Ok(hits);
        }
        let mut walk = walker(&self.target);
        if let Some(glob) = &self.glob {
            let mut overrides = OverrideBuilder::new(&self.target);
            overrides.add(glob).map_err(|error| error.to_string())?;
            walk.overrides(overrides.build().map_err(|error| error.to_string())?);
        }
        for entry in walk.build().flatten() {
            if cancel.is_cancelled() {
                return Err("Operation aborted".to_owned());
            }
            if hits.done {
                break;
            }
            if entry.file_type().is_some_and(|kind| kind.is_file()) {
                self.search_file(&mut searcher, matcher, entry.path(), &mut hits);
            }
        }
        Ok(hits)
    }

    fn search_file(
        &self,
        searcher: &mut Searcher,
        matcher: &grep_regex::RegexMatcher,
        file: &Path,
        hits: &mut Hits,
    ) {
        let label = self.label(file);
        let mut sink = FileSink {
            hits,
            matcher,
            label: &label,
        };
        // A file that cannot be read is skipped, like ripgrep does.
        let _ = searcher.search_path(matcher, file, &mut sink);
    }

    /// How a file is named in the output: relative to the searched directory, or its own name.
    fn label(&self, file: &Path) -> String {
        if self.is_dir
            && let Ok(relative) = file.strip_prefix(&self.target)
            && !relative.as_os_str().is_empty()
        {
            return relative.to_string_lossy().into_owned();
        }
        file.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// What a search collected, in output order.
struct Hits {
    lines: Vec<String>,
    /// Bytes the full output would have, to stop storing past the byte limit.
    bytes: usize,
    matches: usize,
    lines_cut: bool,
    limit: usize,
    context: usize,
    /// The match limit was reached; context after the last match is still collected.
    limit_hit: bool,
    last_file: String,
    trailing_context_end: u64,
    /// A match beyond the limit exists.
    limit_exceeded: bool,
    /// Nothing more is needed.
    done: bool,
}

impl Hits {
    fn new(limit: usize, context: usize) -> Self {
        Self {
            lines: Vec::new(),
            bytes: 0,
            matches: 0,
            lines_cut: false,
            limit,
            context,
            limit_hit: false,
            last_file: String::new(),
            trailing_context_end: 0,
            limit_exceeded: false,
            done: false,
        }
    }

    /// Takes one line from the searcher; false stops the search.
    fn take(&mut self, file: &str, number: u64, bytes: &[u8], is_match: bool) -> bool {
        if !self.limit_hit {
            self.push(file, number, bytes, is_match);
            if is_match {
                self.matches += 1;
                if self.matches >= self.limit {
                    self.limit_hit = true;
                    self.trailing_context_end = number + self.context as u64;
                }
            }
            return true;
        }
        // Past the limit only the context after the last match is wanted, and one more match
        // tells that the limit cut something off.
        let in_window = file == self.last_file && number <= self.trailing_context_end;
        if in_window {
            self.push(file, number, bytes, false);
        }
        if is_match {
            self.limit_exceeded = true;
        }
        if self.limit_exceeded && !(in_window && number < self.trailing_context_end) {
            self.done = true;
            return false;
        }
        true
    }

    fn push(&mut self, file: &str, number: u64, bytes: &[u8], is_match: bool) {
        file.clone_into(&mut self.last_file);
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim_end_matches(['\n', '\r']);
        let (text, cut) = truncate_line(text);
        self.lines_cut |= cut;
        let line = if is_match {
            format!("{file}:{number}: {text}")
        } else {
            format!("{file}-{number}- {text}")
        };
        // The line after the byte limit is kept so the final cut sees that it must happen.
        if self.bytes <= MAX_BYTES + 1 {
            self.lines.push(line.clone());
        }
        self.bytes += line.len() + 1;
    }
}

struct FileSink<'a> {
    matcher: &'a grep_regex::RegexMatcher,
    hits: &'a mut Hits,
    label: &'a str,
}

impl Sink for FileSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _: &Searcher, found: &SinkMatch<'_>) -> Result<bool, io::Error> {
        let number = found.line_number().unwrap_or(0);
        let mut bytes = found.bytes();
        // JSONL and minified sources often match far beyond the visible head.
        let centered;
        if bytes.len() > MAX_MATCH_LINE
            && let Ok(Some(hit)) = self.matcher.find(bytes)
            && hit.end() > MAX_MATCH_LINE
            && let Ok(text) = std::str::from_utf8(bytes)
            && let Some(prefix) = text.get(..hit.start())
            && let Some(matched) = text.get(hit.start()..hit.end())
        {
            let span = matched.encode_utf16().take(MAX_MATCH_LINE).count();
            let before = prefix.encode_utf16().take(MAX_MATCH_LINE + 1).count();
            if before + span > MAX_MATCH_LINE {
                // Budget two UTF-16 units for the ellipsis and space.
                let lead = (MAX_MATCH_LINE.saturating_sub(2 + span) / 2).min(160);
                let mut kept = 0;
                let mut start = hit.start();
                for (at, c) in prefix.char_indices().rev() {
                    kept += c.len_utf16();
                    if kept > lead {
                        break;
                    }
                    start = at;
                }
                self.hits.lines_cut = true;
                let end = text.floor_char_boundary(text.len().min(start + MAX_MATCH_LINE * 4 + 4));
                centered = format!("… {}", &text[start..end]);
                bytes = centered.as_bytes();
            }
        }
        Ok(self.hits.take(self.label, number, bytes, true))
    }

    fn context(&mut self, _: &Searcher, found: &SinkContext<'_>) -> Result<bool, io::Error> {
        let number = found.line_number().unwrap_or(0);
        Ok(self.hits.take(self.label, number, found.bytes(), false))
    }
}
