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

/// The five memory tools over one service.
pub fn memory_tools(memory: Arc<MemoryService>) -> Vec<Arc<dyn ServerTool>> {
    [Op::List, Op::Search, Op::Read, Op::Write, Op::Delete]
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
}

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
    prefix: Option<String>,
    limit: Option<u64>,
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

#[async_trait]
impl ServerTool for MemoryTool {
    fn spec(&self) -> ServerToolSpec {
        let path = json!({"type": "string", "description": "Memory path, for example project/payment-retries"});
        let prefix = json!({"type": "string"});
        let limit = json!({"type": "number"});
        let (name, description, parameters, effect) = match self.op {
            Op::List => (
                "memory_list",
                "List metadata in the shared Space notebook when the task depends on saved knowledge.",
                json!({"type": "object", "properties": {"prefix": prefix, "limit": limit}}),
                ToolEffect::Read,
            ),
            Op::Search => (
                "memory_search",
                "Look up saved knowledge in the shared Space notebook by literal substring, including Chinese. Returns metadata and bounded snippets.",
                json!({"type": "object", "required": ["query"],
                       "properties": {"query": {"type": "string"}, "prefix": prefix, "limit": limit}}),
                ToolEffect::Read,
            ),
            Op::Read => (
                "memory_read",
                "Read current memory and revision. Optional UTF-8 byte offset/limit or tail; maximum 32 KB.",
                json!({"type": "object", "required": ["path"], "properties": {
                    "path": path, "offset": {"type": "number"}, "limit": limit, "tail": {"type": "number"}}}),
                ToolEffect::Read,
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
                           "expected_revision": {"type": "number"}}}),
                ToolEffect::Write,
            ),
            Op::Delete => (
                "memory_delete",
                "Delete obsolete memory using its current revision.",
                json!({"type": "object", "required": ["path", "expected_revision"],
                       "properties": {"path": path, "expected_revision": {"type": "number"}}}),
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

    async fn call(&self, ctx: &RunContext, input: Value) -> Result<Value, DomainError> {
        let space = ctx.space_id.as_str();
        let actor = || MemoryActor::Agent {
            session_id: ctx.actor_ref(),
            author_id: ctx.author_id.clone(),
        };
        match self.op {
            Op::List => {
                let a: ListArgs = args(input)?;
                json_of(
                    &self
                        .memory
                        .list(space, a.prefix.as_deref(), a.limit)
                        .await?,
                )
            }
            Op::Search => {
                let a: SearchArgs = args(input)?;
                let hits = self
                    .memory
                    .search(space, &a.query, a.prefix.as_deref(), a.limit)
                    .await?;
                json_of(&hits)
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
