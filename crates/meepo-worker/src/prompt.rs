//! Worker-local instructions and skills share the lifetime of the journal prefix.
use crate::link::Link;
use meepo_protocol::method::PromptPrepare;
use meepo_protocol::prompt::{PrepareParams, PrepareResult};
use std::path::PathBuf;

#[derive(Default, Clone, Debug)]
pub struct Sources {
    pub skill_dirs: Vec<PathBuf>,
    pub trusted_project_roots: Vec<PathBuf>,
    pub instructions_file: Option<PathBuf>,
}
mod runtime;
pub use runtime::{Instructions, Runtime};
/// The server's half of the prompt for the run; fails with the server's own message.
pub async fn prepare(link: &Link, run_id: &str, epoch: u32) -> Result<PrepareResult, String> {
    let params = PrepareParams {
        run_id: run_id.to_owned(),
        dispatch_epoch: epoch,
    };
    link.request_durable::<PromptPrepare>(&params)
        .await
        .map_err(|error| error.message)
}

/// Where the agent's final message goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// A session: the reply appears in the chat window by itself.
    Chat,
    /// A ticket: the reply is recorded as the ticket's result.
    TicketResult,
}

impl Delivery {
    pub fn rule(self) -> &'static str {
        match self {
            Delivery::Chat => {
                "Your reply is delivered to this session's chat window automatically; do not \
                 send it through other tools (messaging CLIs, APIs) unless the user asks you to \
                 contact somewhere else. Lead with the outcome and next decision. Use short paragraphs, short headings and shallow lists. Link verified sources directly. Avoid wide tables, raw diagnostics, local paths, runtime identifiers and progress recaps. Distinguish observations, assumptions and verification gaps. Keep important details when the user requests depth."
            }
            Delivery::TicketResult => {
                "You work on a background ticket: nobody is chatting with you. Your final \
                 message is recorded as the ticket's result, so end with a short summary of \
                 what you did and found."
            }
        }
    }
}
