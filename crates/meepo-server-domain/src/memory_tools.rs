//! The agent's memory tools: the same operations as the console, scoped to the run's space.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_core::{DomainError, MemoryActor};
use meepo_protocol::tool::{ServerToolSpec, ToolAvailability, ToolEffect};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::memory::{MemoryService, MemoryWriteInput, ReadWindow};
use crate::ports::RunContext;
use crate::server_tools::ServerTool;

const PAGE_MAX: u64 = 50;

/// The memory tools over one service.
pub fn memory_tools(memory: Arc<MemoryService>) -> Vec<Arc<dyn ServerTool>> {
    [
        Op::List,
        Op::Search,
        Op::Read,
        Op::Write,
        Op::Edit,
        Op::Delete,
    ]
    .into_iter()
    .map(|op| {
        Arc::new(MemoryTool {
            op,
            memory: memory.clone(),
        }) as Arc<dyn ServerTool>
    })
    .collect()
}

#[derive(Clone, Copy)]
enum Op {
    List,
    Search,
    Read,
    Write,
    Edit,
    Delete,
}

struct MemoryTool {
    op: Op,
    memory: Arc<MemoryService>,
}

#[derive(Deserialize)]
struct ListArgs {
    prefix: Option<String>,
    limit: Option<u64>,
    cursor: Option<usize>,
}

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
    prefix: Option<String>,
    limit: Option<u64>,
    cursor: Option<usize>,
}

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    #[serde(flatten)]
    window: ReadWindow,
}

#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    #[serde(flatten)]
    input: MemoryWriteInput,
}

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    expected_revision: u64,
    old_text: String,
    new_text: String,
}
#[derive(Deserialize)]
struct DeleteArgs {
    path: String,
    expected_revision: u64,
}

fn args<T: DeserializeOwned>(value: Value) -> Result<T, DomainError> {
    serde_json::from_value(value)
        .map_err(|e| DomainError::Validation(format!("invalid arguments: {e}")))
}

fn json_of<T: serde::Serialize>(value: &T) -> Result<Value, DomainError> {
    serde_json::to_value(value).map_err(|e| DomainError::Internal(e.to_string()))
}

impl Op {
    fn spec(self) -> ServerToolSpec {
        let path = json!({"type": "string", "description": "Memory path, for example project/payment-retries"});
        let prefix = json!({"type": "string"});
        let limit = json!({"type":"integer","minimum":1,"maximum":PAGE_MAX});
        let bytes = json!({"type":"integer","minimum":1,"maximum":crate::memory::WINDOW_MAX_BYTES});
        let (name, description, parameters, effect) = match self {
            Op::List => (
                "memory_list",
                "List metadata in the shared Space notebook when the task depends on saved knowledge. Pass nextCursor as cursor to continue.",
                json!({"type": "object", "properties": {"prefix": prefix, "cursor":{"type":"integer","minimum":0},"limit": limit}}),
                ToolEffect::Read,
            ),
            Op::Search => (
                "memory_search",
                "Look up saved knowledge in the shared Space notebook by whitespace-separated terms. Quote required phrases. Partial hits are labeled. Snippet offsets and lengths are UTF-8 bytes. Pass nextCursor as cursor to continue.",
                json!({"type": "object", "required": ["query"],
                       "properties": {"query": {"type": "string"}, "prefix": prefix, "cursor":{"type":"integer","minimum":0},"limit": limit}}),
                ToolEffect::Read,
            ),
            Op::Read => (
                "memory_read",
                "Read current memory and revision. Use a zero-based UTF-8 byte offset and limit, or tail alone. Default limit and maximum window are 32768 bytes.",
                json!({"type": "object", "required": ["path"], "properties": {
                    "path": path, "offset": {"type":"integer","minimum":0}, "limit": bytes, "tail": bytes}}),
                ToolEffect::Read,
            ),
            Op::Edit => (
                "memory_edit",
                "Edit part of an existing shared entry at its current revision. Replace one exact unique old_text, or append with empty old_text. Preserve metadata.",
                json!({"type":"object","required":["path","expected_revision","old_text","new_text"],"properties":{"path":path,"expected_revision":{"type":"integer","minimum":1},"old_text":{"type":"string"},"new_text":{"type":"string"}}}),
                ToolEffect::Write,
            ),
            Op::Write => (
                "memory_write",
                "Write curated, durable knowledge. Read first, pass expected_revision to prevent overwriting concurrent edits; 0 creates. Do not store secrets or transient chat.",
                json!({"type": "object", "required": ["path", "description", "content", "expected_revision"],
                       "properties": {
                           "path": path,
                           "description": {"type": "string"},
                           "content": {"type": "string"},
                           "keywords": {"type": "array", "items": {"type": "string"}},
                           "pinned": {"type": "boolean"},
                           "expected_revision": {"type": "integer","minimum":0}}}),
                ToolEffect::Write,
            ),
            Op::Delete => (
                "memory_delete",
                "Delete obsolete memory using its current revision.",
                json!({"type": "object", "required": ["path", "expected_revision"],
                       "properties": {"path": path, "expected_revision": {"type": "integer","minimum":1}}}),
                ToolEffect::Write,
            ),
        };
        ServerToolSpec {
            binding: None,
            upload: false,
            name: name.to_owned(),
            description: description.to_owned(),
            parameters,
            effect,
            availability: ToolAvailability::SessionAndTicket,
        }
    }
}

#[async_trait]
impl ServerTool for MemoryTool {
    fn spec(&self) -> ServerToolSpec {
        self.op.spec()
    }

    async fn call(&self, ctx: &RunContext, input: Value) -> Result<Value, DomainError> {
        let space = ctx.space_id.as_str();
        let actor = || MemoryActor::Agent {
            session_id: ctx.actor_ref(),
            author_id: ctx.author_id.clone(),
        };
        match self.op {
            Op::List => {
                let a: ListArgs = args(input)?;
                page(
                    self.memory
                        .list(
                            space,
                            a.prefix.as_deref(),
                            Some(PAGE_MAX + 1),
                            u32::try_from(a.cursor.unwrap_or_default())
                                .map_err(|_| DomainError::Validation("invalid cursor".into()))?,
                        )
                        .await?,
                    a.cursor,
                    a.limit,
                )
            }
            Op::Search => {
                let a: SearchArgs = args(input)?;
                let hits = self
                    .memory
                    .ranked(
                        space,
                        &a.query,
                        a.prefix.as_deref(),
                        a.cursor.unwrap_or_default(),
                        PAGE_MAX as usize + 1,
                    )
                    .await?;
                page(hits, a.cursor, a.limit)
            }
            Op::Read => {
                let a: ReadArgs = args(input)?;
                match self.memory.read(space, &a.path, a.window).await {
                    // Nothing stored yet is a normal answer for an agent probing memory; a
                    // failed call would make a model retry or apologize.
                    Err(DomainError::NotFound(_)) => Ok(json!({
                        "found": false,
                        "message": format!("no memory entry at {}", a.path),
                    })),
                    other => json_of(&other?),
                }
            }
            Op::Edit => {
                let a: EditArgs = args(input)?;
                json_of(
                    &self
                        .memory
                        .edit(
                            space,
                            &a.path,
                            a.expected_revision,
                            &a.old_text,
                            &a.new_text,
                            actor(),
                        )
                        .await?,
                )
            }
            Op::Write => {
                let a: WriteArgs = args(input)?;
                json_of(&self.memory.write(space, &a.path, a.input, actor()).await?)
            }
            Op::Delete => {
                let a: DeleteArgs = args(input)?;
                let revision = self
                    .memory
                    .delete(space, &a.path, a.expected_revision)
                    .await?;
                Ok(json!({"deleted": true, "revision": revision}))
            }
        }
    }
}

fn page<T: serde::Serialize>(
    rows: Vec<T>,
    cursor: Option<usize>,
    limit: Option<u64>,
) -> Result<Value, DomainError> {
    let limit = limit.unwrap_or(10);
    if !(1..=PAGE_MAX).contains(&limit) {
        return Err(DomainError::Validation(format!(
            "limit must be between 1 and {PAGE_MAX}"
        )));
    }
    let start = cursor.unwrap_or_default();
    let mut bytes = 128;
    let mut items = Vec::new();
    for row in rows.iter().take(limit as usize) {
        let item = json_of(row)?;
        bytes += item.to_string().len() + 1;
        if bytes > 16384 {
            if items.is_empty() {
                return Err(DomainError::Validation(
                    "Memory metadata exceeds the page budget".into(),
                ));
            }
            break;
        }
        items.push(item);
    }
    let end = start + items.len();
    let next = (items.len() < rows.len()).then_some(end);
    Ok(json!({"items":items,"nextCursor":next,"truncated":next.is_some()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_windows_are_bytes_and_pages_are_entries() {
        let read = Op::Read.spec().parameters;
        let fields = &read["properties"];
        assert!(fields.get("cursor").is_none());
        assert_eq!(fields["offset"], json!({"type":"integer","minimum":0}));
        for key in ["limit", "tail"] {
            assert_eq!(
                fields[key],
                json!({"type":"integer","minimum":1,"maximum":32768})
            );
        }
        for op in [Op::List, Op::Search] {
            assert_eq!(op.spec().parameters["properties"]["limit"]["maximum"], 50);
        }
    }

    #[test]
    fn every_entry_is_reachable_within_both_limits() {
        let rows: Vec<_> = (0..650)
            .map(|n| json!({"index":n,"description":"界".repeat(150)}))
            .collect();
        let mut cursor = None;
        let mut seen = Vec::new();
        loop {
            let result = page(
                rows[cursor.unwrap_or_default()..].to_vec(),
                cursor,
                Some(50),
            )
            .unwrap();
            assert!(result.to_string().len() <= 16384);
            seen.extend_from_slice(result["items"].as_array().unwrap());
            cursor = result["nextCursor"].as_u64().map(|i| i as usize);
            assert_eq!(cursor.is_some(), result["truncated"]);
            if cursor.is_none() {
                break;
            }
            assert_eq!(cursor, Some(seen.len()));
        }
        assert_eq!(seen, rows);
        assert!(page(rows, None, Some(51)).is_err());
    }
}
