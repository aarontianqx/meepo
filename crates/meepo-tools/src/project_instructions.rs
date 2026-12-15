//! The tool wrapper that appends the `AGENTS.md` files of a touched project to a tool result.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::budget::PASS_THROUGH_BYTES;
use crate::instruction_ledger::InstructionLedger;
use crate::touch::touched_paths;
use crate::workspace::Workspace;

/// Appends project instructions to the results of the tools that touch a project.
pub(crate) struct WithInstructions {
    inner: Arc<dyn Tool>,
    name: String,
    workspace: Workspace,
    ledger: Arc<InstructionLedger>,
}

impl WithInstructions {
    pub fn new(inner: Arc<dyn Tool>, workspace: Workspace, ledger: Arc<InstructionLedger>) -> Self {
        let name = inner.spec().name;
        Self {
            inner,
            name,
            workspace,
            ledger,
        }
    }
}

#[async_trait]
impl Tool for WithInstructions {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    async fn call(&self, call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        let touched = touched_paths(&self.name, &args, &self.workspace);
        let mut output = self.inner.call(call_id, args, cancel).await;
        if touched.is_empty() {
            return output;
        }
        // Looking is cheap file system work, but it is blocking work all the same.
        let ledger = self.ledger.clone();
        let task_dir = self.workspace.root().to_path_buf();
        let room = PASS_THROUGH_BYTES.saturating_sub(output.text.len());
        let blocks = tokio::task::spawn_blocking(move || ledger.collect(&task_dir, &touched, room))
            .await
            .unwrap_or_default();
        for block in blocks {
            output.text.push_str("\n\n");
            output.text.push_str(&block);
        }
        output
    }
}
