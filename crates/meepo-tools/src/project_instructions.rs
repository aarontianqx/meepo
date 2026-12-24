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
        if touched.is_empty() {
            return self.inner.call(call_id, args, cancel).await;
        }
        let guard = matches!(self.name.as_str(), "write" | "edit");
        let private = self.name == "read"
            && touched.iter().any(|p| {
                self.ledger.is_worker_file(p)
                    || p.file_name()
                        .is_some_and(|n| n == "AGENTS.md" || n == "SKILL.md")
            });
        let ledger = self.ledger.clone();
        let task_dir = self.workspace.root().to_path_buf();
        let mut output = if guard {
            let result = tokio::task::spawn_blocking(move || {
                ledger.collect(&task_dir, &touched, PASS_THROUGH_BYTES - 256, true)
            })
            .await;
            match result {
                Ok((false, _)) => self.inner.call(call_id, args, cancel).await,
                other => {
                    let mut output=ToolOutput{text:"No change made. Check applicable AGENTS.md rules before retrying this operation.".into(),is_error:true,..Default::default()};
                    if let Ok((_, blocks)) = other {
                        append(&mut output, blocks);
                    }
                    output
                }
            }
        } else {
            let mut output = self.inner.call(call_id, args, cancel).await;
            let room = PASS_THROUGH_BYTES.saturating_sub(output.text.len());
            if let Ok((_, blocks)) = tokio::task::spawn_blocking(move || {
                ledger.collect(&task_dir, &touched, room, false)
            })
            .await
            {
                append(&mut output, blocks);
            }
            output
        };
        if private {
            output.public_bytes = Some(0);
        }
        output
    }
}

fn append(output: &mut ToolOutput, blocks: Vec<String>) {
    if !blocks.is_empty() {
        output.public_bytes = Some(output.text.len());
    }
    for block in blocks {
        output.text.push_str("\n\n");
        output.text.push_str(&block);
    }
}
