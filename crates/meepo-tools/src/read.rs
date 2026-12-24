//! The `read` tool: a text file as numbered-by-offset lines, cut to the display limits, or an
//! image file the model can look at.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use async_trait::async_trait;
use meepo_agent::{Tool, ToolImage, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::call::{Outcome, into_output, io_failure, parse_args};
use crate::image_attachment::prepare;
use crate::truncate::{Limit, MAX_BYTES, MAX_LINES, Truncation, format_size, truncate_head};
use crate::workspace::Workspace;

/// Reads text files, a window of lines at a time.
pub struct ReadTool {
    workspace: Workspace,
    /// Whether the model can look at images; when not, an image file is only described.
    image_input: bool,
}

impl ReadTool {
    pub fn new(workspace: Workspace, image_input: bool) -> Self {
        Self {
            workspace,
            image_input,
        }
    }
}

#[derive(Deserialize)]
struct Args {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[async_trait]
impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: meepo_protocol::tool::READ.to_owned(),
            description: format!(
                "Read the contents of a file. Supports text files and images (jpg, png, gif, webp; large images are downscaled). For text files, output is truncated to {MAX_LINES} lines or {}KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete.",
                MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path to the file to read (relative or absolute)"},
                    "offset": {"type": "integer", "minimum": 0, "description": "Line number to start reading from (1-indexed)"},
                    "limit": {"type": "integer", "minimum": 0, "description": "Maximum number of lines to read"},
                },
                "required": ["path"],
            }),
        }
    }

    async fn call(&self, _call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        match self.read(args, cancel).await {
            Ok(output) => output,
            Err(text) => into_output(Err(text)),
        }
    }
}

impl ReadTool {
    async fn read(&self, args: Value, cancel: CancellationToken) -> Result<ToolOutput, String> {
        let Args {
            path,
            offset,
            limit,
        } = parse_args(args)?;
        let absolute = self.workspace.resolve_for_read(&path);
        let start = offset.map_or(0, |offset| offset.saturating_sub(1));
        let selection = {
            let absolute = absolute.clone();
            tokio::task::spawn_blocking(move || select_lines(&absolute, start, limit, &cancel))
                .await
                .map_err(|error| error.to_string())??
        };
        if let Some(mime) = selection.image {
            return self.attach(&absolute, mime).await;
        }
        render(&path, offset, start, limit, selection).map(|text| into_output(Ok(text)))
    }

    /// The image file as the model's picture, or a note when the model cannot take one.
    async fn attach(&self, absolute: &Path, mime: &str) -> Result<ToolOutput, String> {
        let shown_path = absolute.display();
        if !self.image_input {
            return Ok(into_output(Ok(format!(
                "Read image file [{mime}]\n[Image not attached: the current model does not accept image input. The original is at {shown_path}.]"
            ))));
        }
        let file = absolute.to_path_buf();
        let attachment = tokio::task::spawn_blocking(move || prepare(&file))
            .await
            .map_err(|error| error.to_string())??;
        let resized = if attachment.shown == attachment.original {
            String::new()
        } else {
            format!(
                "; shown downscaled to {}x{}",
                attachment.shown.0, attachment.shown.1
            )
        };
        Ok(ToolOutput {
            public_bytes: None,
            text: format!(
                "Read image file [{mime}]\n[Image original: {shown_path}, {}x{}{resized}]",
                attachment.original.0, attachment.original.1
            ),
            is_error: false,
            images: vec![ToolImage {
                mime: attachment.mime.to_owned(),
                data: attachment.data,
            }],
        })
    }
}

/// The lines a read shows, with the number of lines in the file.
struct Selection {
    total_file_lines: usize,
    truncation: Truncation,
    /// Bytes of the first selected line, for the notice when it alone exceeds the byte limit.
    first_line_bytes: usize,
    /// The file is an image, of this MIME type.
    image: Option<&'static str>,
}

fn render(
    path: &str,
    offset: Option<usize>,
    start: usize,
    limit: Option<usize>,
    selection: Selection,
) -> Outcome {
    let Selection {
        total_file_lines,
        truncation,
        first_line_bytes,
        ..
    } = selection;
    if start >= total_file_lines {
        return Err(format!(
            "Offset {} is beyond end of file ({total_file_lines} lines total)",
            offset.unwrap_or(0)
        ));
    }
    let first_shown = start + 1;
    if truncation.first_line_exceeds_limit {
        return Ok(format!(
            "[Line {first_shown} is {}, exceeds {} limit. Use bash: sed -n '{first_shown}p' {path} | head -c {MAX_BYTES}]",
            format_size(first_line_bytes),
            format_size(MAX_BYTES),
        ));
    }
    if let Some(limit_hit) = truncation.truncated_by {
        let last_shown = first_shown + truncation.output_lines - 1;
        let next = last_shown + 1;
        let notice = match limit_hit {
            Limit::Lines => format!(
                "[Showing lines {first_shown}-{last_shown} of {total_file_lines}. Use offset={next} to continue.]"
            ),
            Limit::Bytes => format!(
                "[Showing lines {first_shown}-{last_shown} of {total_file_lines} ({} limit). Use offset={next} to continue.]",
                format_size(MAX_BYTES)
            ),
        };
        return Ok(format!("{}\n\n{notice}", truncation.content));
    }
    if let Some(limit) = limit {
        let shown = (start + limit).min(total_file_lines) - start;
        if start + shown < total_file_lines {
            let remaining = total_file_lines - (start + shown);
            let next = start + shown + 1;
            return Ok(format!(
                "{}\n\n[{remaining} more lines in file. Use offset={next} to continue.]",
                truncation.content
            ));
        }
    }
    Ok(truncation.content)
}

/// Streams the file once: counts every line, keeps only the selected lines the display can show.
fn select_lines(
    path: &Path,
    start: usize,
    limit: Option<usize>,
    cancel: &CancellationToken,
) -> Result<Selection, String> {
    let fail = |error: std::io::Error, syscall: &str| io_failure(&error, syscall, path);
    let file = File::open(path).map_err(|error| fail(error, "access"))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut head = [0u8; 12];
    let sniffed = sniff(&mut reader, &mut head).map_err(|error| fail(error, "read"))?;
    if let Some(mime) = image_type(&head[..sniffed]) {
        return Ok(Selection {
            total_file_lines: 0,
            truncation: truncate_head(""),
            first_line_bytes: 0,
            image: Some(mime),
        });
    }

    let end = limit.map_or(usize::MAX, |limit| start.saturating_add(limit));
    let mut stored: Vec<String> = Vec::new();
    let mut stored_bytes = 0usize;
    let mut stored_past_caps = false;
    let mut first_line_bytes = 0usize;
    let mut selected = 0usize;
    // The selected line being read: the part worth keeping and its true size.
    let mut current: Vec<u8> = Vec::new();
    let mut current_bytes = 0usize;
    let mut line = 0usize;

    let mut finish_line = |current: &mut Vec<u8>, current_bytes: &mut usize, line: usize| {
        if line < start || line >= end {
            return;
        }
        if selected == 0 {
            first_line_bytes = *current_bytes;
        }
        selected += 1;
        // One line past the caps is kept so `truncate_head` sees that it must cut.
        if stored_past_caps {
            current.clear();
            *current_bytes = 0;
            return;
        }
        if stored.len() > MAX_LINES || stored_bytes > MAX_BYTES {
            stored_past_caps = true;
        }
        let text = String::from_utf8_lossy(current).into_owned();
        stored_bytes += text.len() + usize::from(!stored.is_empty());
        stored.push(text);
        current.clear();
        *current_bytes = 0;
    };

    loop {
        if cancel.is_cancelled() {
            return Err("Operation aborted".to_owned());
        }
        let chunk = reader.fill_buf().map_err(|error| fail(error, "read"))?;
        if chunk.is_empty() {
            break;
        }
        let consumed = chunk.len();
        let mut position = 0;
        while position < consumed {
            let newline = chunk[position..].iter().position(|&b| b == b'\n');
            let piece_end = newline.map_or(consumed, |at| position + at);
            if line >= start && line < end {
                let piece = &chunk[position..piece_end];
                current_bytes += piece.len();
                // A line over the byte cap is never shown; keeping its first cap bytes is
                // enough to know that, and never stores all of a gigabyte line.
                if current.len() <= MAX_BYTES {
                    current.extend_from_slice(
                        &piece[..piece.len().min(MAX_BYTES + 1 - current.len())],
                    );
                }
            }
            match newline {
                Some(_) => {
                    finish_line(&mut current, &mut current_bytes, line);
                    line += 1;
                    position = piece_end + 1;
                }
                None => position = consumed,
            }
        }
        reader.consume(consumed);
    }
    finish_line(&mut current, &mut current_bytes, line);

    Ok(Selection {
        total_file_lines: line + 1,
        truncation: truncate_head(&stored.join("\n")),
        first_line_bytes,
        image: None,
    })
}

/// Fills `head` with the file's first bytes without consuming them.
fn sniff(reader: &mut BufReader<File>, head: &mut [u8; 12]) -> std::io::Result<usize> {
    let available = reader.fill_buf()?;
    let n = available.len().min(head.len());
    head[..n].copy_from_slice(&available[..n]);
    Ok(n)
}

fn image_type(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}
