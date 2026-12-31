//! Read execution evidence without reopening the journal as a writer.
use super::query::Local;
use meepo_agent::{Journal, Message, Part};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path};
use tokio_util::sync::CancellationToken;

const PAGE: usize = 16 * 1024;

pub fn scan(root: &Path, q: &Local, cancel: CancellationToken) -> Result<Value, String> {
    let mut path = root.to_owned();
    let archives = root.with_extension("history");
    let directory = archives.symlink_metadata().is_ok_and(|m| m.is_dir());
    if let Some(id) = &q.segment {
        if !directory {
            return Err("Archive unavailable".into());
        }
        let id = uuid::Uuid::parse_str(id).map_err(|_| "Expected segment UUID")?;
        path = archives.join(format!("{id}.jsonl"));
    }
    if let Some(id) = &q.agent {
        let id = uuid::Uuid::parse_str(id).map_err(|_| "Expected agent UUID")?;
        path = root.with_extension("agents").join(format!("{id}.jsonl"));
    }
    if !(path.symlink_metadata().is_ok_and(|m| m.is_file()) || q.list && directory) {
        return Err(
            "Local execution unavailable. Check recorded messages or report missing evidence."
                .into(),
        );
    }
    if q.list {
        let mut agents: Vec<_> = std::fs::read_dir(root.with_extension("agents"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension()? != "jsonl" {
                    return None;
                }
                uuid::Uuid::parse_str(p.file_stem()?.to_str()?)
                    .ok()
                    .map(|v| v.to_string())
            })
            .collect();
        agents.sort();
        let mut segments = Vec::new();
        if directory {
            for entry in std::fs::read_dir(&archives).map_err(|_| "Archive unavailable")? {
                let p = entry.map_err(|_| "Archive unavailable")?.path();
                if p.extension().is_some_and(|e| e == "jsonl")
                    && p.symlink_metadata().is_ok_and(|m| m.is_file())
                    && let Some(id) = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .and_then(|s| uuid::Uuid::parse_str(s).ok())
                {
                    segments.push(id.to_string())
                }
            }
            segments.sort();
        }
        let start = q.from - 1;
        let count = agents.len().max(segments.len());
        if start > count {
            return Err("Invalid list position".into());
        }
        let end = start.saturating_add(q.limit).min(count);
        let next = (end < count).then_some(end + 1);
        let bytes = path
            .symlink_metadata()
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len());
        return Ok(
            json!({"coverage":"local","agents":&agents[start.min(agents.len())..end.min(agents.len())],"segments":&segments[start.min(segments.len())..end.min(segments.len())],"nextFrom":next,"bytes":bytes}),
        );
    }
    let mut calls = HashMap::new();
    let mut records = Vec::new();
    let mut budget = PAGE - 512;
    let mut next = None;
    let mut error = None;
    let term = q.query.as_deref().map(str::to_ascii_lowercase);
    let mut last = 0;
    Journal::scan(&path, |line, message| {
        if cancel.is_cancelled() {
            return false;
        }
        last = line;
        let Some((role, text)) = project(message, q.tool.as_deref(), &mut calls) else {
            return true;
        };
        if line < q.from {
            return true;
        }
        let start = if let Some(term) = &term {
            let Some(pos) = text.to_ascii_lowercase().find(term) else {
                return true;
            };
            text.floor_char_boundary(pos.saturating_sub(160))
        } else if line == q.from {
            q.offset
        } else {
            0
        };
        if !text.is_char_boundary(start) {
            error = Some("Bad byte offset for this entry");
            return false;
        }
        let width = if term.is_some() { 1200 } else { 2000 };
        let end = text.floor_char_boundary(text.len().min(start + width));
        let item = json!({
            "entry": line, "role": role, "offset": start, "text": &text[start..end],
            "nextOffset": (end < text.len()).then_some(end)
        });
        let bytes = item.to_string().len() + 1;
        if records.len() >= q.limit || bytes > budget {
            next = Some(line);
            return false;
        }
        budget -= bytes;
        records.push(item);
        true
    })
    .map_err(|_| "Local journal incomplete or unsupported. Do not assume full coverage.")?;
    if let Some(e) = error {
        return Err(e.into());
    }
    if q.offset > 0 && (last < q.from || records.first().is_none_or(|r| r["entry"] != q.from)) {
        return Err("Unknown entry for offset".into());
    }
    Ok(
        json!({"coverage":"local","segment":q.segment,"items":records,"nextFrom":next,"scannedThrough":last}),
    )
}

// Keep visible messages and call/result pairs. Internal replay state, reasoning
// blocks, images and duplicated compaction prefixes are not execution evidence.
fn project(
    message: Option<Message>,
    tool: Option<&str>,
    calls: &mut HashMap<String, Option<String>>,
) -> Option<(&'static str, String)> {
    let mut text = Vec::new();
    let (role, parts) = match message {
        None => {
            return tool
                .is_none()
                .then(|| ("compaction", "Context compacted".into()));
        }
        Some(Message::User { parts }) if tool.is_none() => ("user", parts),
        Some(Message::User { .. }) => return None,
        Some(Message::Assistant { parts, .. }) => ("assistant", parts),
        Some(Message::ToolResult {
            call,
            parts,
            is_error,
        }) => {
            let name = match calls.remove(&call) {
                Some(None) => return None,
                other => other.flatten(),
            };
            if tool.is_some() && tool != name.as_deref() {
                return None;
            }
            text.push(format!("{} ({call})", name.as_deref().unwrap_or("tool")));
            (
                if is_error {
                    "tool_error"
                } else {
                    "tool_result"
                },
                parts,
            )
        }
    };
    for part in parts {
        match part {
            Part::Text { text: value } if role != "assistant" || tool.is_none() => text.push(value),
            Part::ToolCall { id, name, args, .. } => {
                // Searching a live journal must not find its own query or
                // recursively reproduce the pages it just returned.
                if name == "bash"
                    && args["command"]
                        .as_str()
                        .is_some_and(|s| s.trim_start().starts_with("meepo history "))
                {
                    calls.insert(id, None);
                    continue;
                }
                if tool.is_none_or(|t| t == name) {
                    text.push(format!("{name} ({id}) {args}"));
                }
                calls.insert(id, Some(name));
            }
            _ => {}
        }
    }
    (!text.is_empty()).then(|| (role, text.join("\n")))
}
