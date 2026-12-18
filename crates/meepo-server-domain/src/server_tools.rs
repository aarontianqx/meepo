//! Server-hosted tools: the catalog declared in `run.dispatch` and the handlers behind `tool.call`.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use meepo_core::DomainError;
use meepo_protocol::tool::{ServerToolSpec, ToolAvailability, ToolEffect};
use serde_json::{Value, json};

use crate::memory::MemoryService;
use crate::memory_tools::memory_tools;
use crate::orchestration::{Orchestration, orchestration_tools};
use crate::ports::RunContext;

/// One server-hosted tool.
#[async_trait]
pub trait ServerTool: Send + Sync {
    fn spec(&self) -> ServerToolSpec;

    /// Runs the tool for the run `ctx` describes.
    async fn call(&self, ctx: &RunContext, args: Value) -> Result<Value, DomainError>;
    async fn send_upload(
        &self,
        _ctx: &RunContext,
        _target: Option<&str>,
        _upload: crate::Upload,
    ) -> Result<Value, DomainError> {
        Err(DomainError::Validation(
            "This tool cannot send attachments".into(),
        ))
    }
}

/// The tools the server offers, by name.
#[derive(Clone, Default)]
pub struct ServerTools {
    tools: BTreeMap<String, Arc<dyn ServerTool>>,
}

impl ServerTools {
    /// The memory tools every run gets, and the orchestration tools of sessions.
    pub fn standard(memory: Arc<MemoryService>, orchestration: Arc<Orchestration>) -> ServerTools {
        let mut tools = ServerTools::default();
        for tool in memory_tools(memory)
            .into_iter()
            .chain(orchestration_tools(orchestration))
        {
            tools.register(tool);
        }
        tools
    }

    /// Adds a write tool that echoes its arguments, to exercise idempotent tool calls in tests.
    pub fn with_echo(mut self) -> ServerTools {
        self.register(Arc::new(Echo));
        self
    }

    pub fn register(&mut self, tool: Arc<dyn ServerTool>) {
        assert!(
            self.tools.insert(tool.spec().name, tool).is_none(),
            "duplicate native declaration"
        );
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn ServerTool>> {
        self.tools.get(name)
    }

    /// The declarations sent with a dispatch: tickets get the tools open to them only.
    pub fn specs_for(&self, ticket: bool) -> Vec<ServerToolSpec> {
        self.tools
            .values()
            .map(|tool| tool.spec())
            .filter(|spec| !ticket || spec.availability == ToolAvailability::SessionAndTicket)
            .collect()
    }
}

struct Echo;

#[async_trait]
impl ServerTool for Echo {
    fn spec(&self) -> ServerToolSpec {
        ServerToolSpec {
            binding: None,
            upload: false,
            name: "echo".to_owned(),
            description: "Returns its arguments unchanged.".to_owned(),
            parameters: json!({"type": "object"}),
            // Declared as a write so retries exercise the idempotency receipts.
            effect: ToolEffect::Write,
            availability: ToolAvailability::SessionAndTicket,
        }
    }

    async fn call(&self, _ctx: &RunContext, args: Value) -> Result<Value, DomainError> {
        Ok(json!({ "echo": args }))
    }
}
