//! The local tools of a worker: `read`, `write`, `edit`, `bash`, `grep`, `find` and `ls`, rooted at
//! a task directory.

mod bash;
mod shared;
pub use shared::SharedFiles;
mod budget;
mod call;
mod edit;
mod fetch;
mod file_lock;
mod find;
mod web_text;
pub use fetch::FetchUrl;
mod grep;
mod image_attachment;
mod instruction_files;
mod instruction_ledger;
mod ls;
mod output_tail;
mod project_instructions;
mod read;
mod shell_process;
mod text_edit;
mod touch;
mod truncate;
mod walk;
mod workspace;
mod write;

use std::sync::Arc;

use meepo_agent::Tool;

pub use budget::Budgeted;
pub use image_attachment::{Attachment, prepare as prepare_image};
pub use instruction_ledger::{InstructionLedger, InstructionLimits, marker_lines};
pub use workspace::Workspace;

/// The local tools of one task. Each result passes the output budget guard, and the results of
/// calls that touch a project also carry its `AGENTS.md` files the conversation (as recorded in
/// `ledger`) does not hold yet. `bash_env` is set on top of the worker's environment in every
/// command.
pub fn local_tools(
    workspace: &Workspace,
    bash_env: Vec<(String, String)>,
    ledger: &Arc<InstructionLedger>,
    image_input: bool,
) -> Vec<Arc<dyn Tool>> {
    build(workspace, bash_env, ledger, image_input, false)
}
fn build(
    workspace: &Workspace,
    bash_env: Vec<(String, String)>,
    ledger: &Arc<InstructionLedger>,
    image_input: bool,
    readonly: bool,
) -> Vec<Arc<dyn Tool>> {
    let locks = file_lock::FileLocks::default();
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(read::ReadTool::new(workspace.clone(), image_input)),
        Arc::new(write::WriteTool::new(workspace.clone(), locks.clone())),
        Arc::new(edit::EditTool::new(workspace.clone(), locks)),
        Arc::new(bash::BashTool::new(workspace.clone(), bash_env)),
        Arc::new(grep::GrepTool::new(workspace.clone())),
        Arc::new(find::FindTool::new(workspace.clone())),
        Arc::new(ls::LsTool::new(workspace.clone())),
    ];
    tools
        .into_iter()
        .filter(|t| {
            !readonly || meepo_protocol::tool::LOCAL_READ_ONLY.contains(&t.spec().name.as_str())
        })
        .map(|tool| {
            let guarded: Arc<dyn Tool> = if readonly {
                tool
            } else {
                Arc::new(Budgeted::new(tool, workspace.root()))
            };
            Arc::new(project_instructions::WithInstructions::new(
                guarded,
                workspace.clone(),
                ledger.clone(),
            )) as Arc<dyn Tool>
        })
        .collect()
}
