//! The worker's half of the system prompt: what only this host knows, appended to the server's
//! frozen identity block, and the two server calls around it.

use std::path::Path;

use meepo_agent::ToolSpec;
use meepo_protocol::method::{PromptPrepare, PromptRecord};
use meepo_protocol::prompt::{
    PrepareParams, PrepareResult, PromptSnapshot, RecordParams, ToolSummary,
};

use crate::link::Link;

const MEMORY_DISCLAIMER: &str = "This map is a snapshot from session start and may be incomplete. \
     Memory tools always return current data — search first; do not answer from this map alone.";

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

/// Reports the rendered prompt for audit. A failure is logged: the run does not depend on it.
pub async fn record(
    link: &Link,
    run_id: &str,
    epoch: u32,
    prepared: &PrepareResult,
    current_memory_version: Option<String>,
    system_prompt: &str,
    tools: &[ToolSpec],
) {
    let params = RecordParams {
        run_id: run_id.to_owned(),
        dispatch_epoch: epoch,
        snapshot: PromptSnapshot {
            current_memory_version,
            base: prepared.base.clone(),
            memory_map: prepared.memory_map.clone(),
            system_prompt: system_prompt.to_owned(),
            tools: tools
                .iter()
                .map(|tool| ToolSummary {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                })
                .collect(),
        },
    };
    if let Err(error) = link.request_durable::<PromptRecord>(&params).await {
        tracing::warn!(run = run_id, error = %error.message, "the prompt snapshot was not recorded");
    }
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
    fn rule(self) -> &'static str {
        match self {
            Delivery::Chat => {
                "Your reply is delivered to this session's chat window automatically; do not \
                 send it through other tools (messaging CLIs, APIs) unless the user asks you to \
                 contact somewhere else."
            }
            Delivery::TicketResult => {
                "You work on a background ticket: nobody is chatting with you. Your final \
                 message is recorded as the ticket's result, so end with a short summary of \
                 what you did and found."
            }
        }
    }
}

/// The system prompt: the prepared identity, this host's working directory and delivery rule, its
/// skill index, the tool catalog (`tools` must be in a stable order) and the dispatch's own
/// contribution.
pub fn render(
    prepared: &PrepareResult,
    work_dir: &Path,
    delivery: Delivery,
    skills: Option<&str>,
    tools: &[ToolSpec],
    contribution: Option<&str>,
) -> String {
    let mut prompt = format!(
        "{}\n\nYour isolated working directory is {}.\n{}",
        prepared.base,
        work_dir.display(),
        delivery.rule()
    );
    if let Some(skills) = skills {
        prompt.push_str("\n\n");
        prompt.push_str(skills);
    }
    if !tools.is_empty() {
        prompt.push_str("\n\nAvailable tools:");
        for tool in tools {
            prompt.push_str(&format!("\n- {}: {}", tool.name, tool.description));
        }
    }
    if let Some(contribution) = contribution {
        prompt.push_str("\n\n");
        prompt.push_str(contribution);
    }
    // Last, so the rest of the prompt stays a stable cache prefix when memory changes.
    if let Some(map) = &prepared.memory_map {
        prompt.push_str(&format!(
            "\n\nMemory Map (revision {})\n{MEMORY_DISCLAIMER}\n{}",
            map.version, map.text
        ));
    }
    prompt
}

#[cfg(test)]
mod tests {
    use meepo_protocol::prompt::MemoryMap;
    use serde_json::json;

    use super::*;

    fn tool(name: &str, description: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_owned(),
            description: description.to_owned(),
            parameters: json!({}),
        }
    }

    fn prepared() -> PrepareResult {
        PrepareResult {
            base: "BASE".to_owned(),
            timezone: "UTC".to_owned(),
            memory_map: None,
        }
    }

    #[test]
    fn sections_follow_the_documented_order() {
        let prompt = render(
            &prepared(),
            Path::new("/work"),
            Delivery::Chat,
            Some("Available skills:\n- s: Does s"),
            &[tool("a", "Does a"), tool("b", "Does b")],
            Some("EXTRA"),
        );
        let at = |needle: &str| prompt.find(needle).unwrap_or(usize::MAX);
        assert!(prompt.starts_with("BASE\n\nYour isolated working directory is /work.\n"));
        assert!(at("working directory") < at("Your reply is delivered"));
        assert!(at("Your reply is delivered") < at("Available skills:\n- s: Does s"));
        assert!(at("Available skills") < at("Available tools:\n- a: Does a\n- b: Does b"));
        assert!(prompt.ends_with("\n\nEXTRA"));
    }

    #[test]
    fn the_memory_map_comes_last() {
        let mut with_map = prepared();
        with_map.memory_map = Some(MemoryMap {
            text: "ops/ (1): oncall".to_owned(),
            version: "abc".to_owned(),
        });
        let prompt = render(
            &with_map,
            Path::new("/w"),
            Delivery::Chat,
            None,
            &[tool("a", "A")],
            Some("EXTRA"),
        );
        let at = |needle: &str| prompt.find(needle).unwrap_or(usize::MAX);
        assert!(at("EXTRA") < at("Memory Map (revision abc)"));
        assert!(prompt.ends_with("do not answer from this map alone.\nops/ (1): oncall"));
        assert!(
            !render(
                &prepared(),
                Path::new("/w"),
                Delivery::Chat,
                None,
                &[],
                None
            )
            .contains("Memory Map")
        );
    }

    #[test]
    fn a_ticket_is_told_its_final_message_is_the_result() {
        let prompt = render(
            &prepared(),
            Path::new("/w"),
            Delivery::TicketResult,
            None,
            &[],
            None,
        );
        assert!(prompt.contains("recorded as the ticket's result"));
        assert!(!prompt.contains("chat window"));
    }

    #[test]
    fn an_empty_catalog_and_no_contribution_add_nothing() {
        let prompt = render(
            &prepared(),
            Path::new("/w"),
            Delivery::Chat,
            None,
            &[],
            None,
        );
        assert!(!prompt.contains("Available tools"));
        assert!(!prompt.contains("Available skills"));
        assert!(prompt.ends_with("somewhere else."));
    }
}
