//! What the model reads for one session turn: the dispatched prompt behind the current time and,
//! when it changed, the project the agent works in.

use meepo_core::format_time;

/// The turn text for `prompt`, with the time shown in the session's `timezone`.
pub fn frame(
    prompt: &str,
    current_time_ms: i64,
    timezone: &str,
    active_project: Option<&str>,
    conditional: bool,
) -> String {
    let mut input = format!(
        "<current-time>{}</current-time>\n",
        format_time(current_time_ms, timezone)
    );
    if let Some(project) = active_project {
        input.push_str(project);
        input.push('\n');
    }
    if conditional {
        input.push_str(include_str!("../prompts/conditional.md").trim());
        input.push('\n');
    }
    input.push_str(prompt);
    input
}

/// The turn text of a ticket attempt: the objective and context, and the idempotency key its
/// external calls should carry.
pub fn ticket_prompt(
    objective: &str,
    context_summary: Option<&str>,
    idempotency_key: &str,
) -> String {
    let mut prompt = format!(
        "# Objective\n{objective}\n\nTool environment: MEEPO_IDEMPOTENCY_KEY={idempotency_key}. \
         Pass this value as the idempotency key on external API calls."
    );
    if let Some(context) = context_summary {
        prompt.push_str(&format!("\n\n# Context\n{context}"));
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_comes_first_then_the_project_then_the_prompt() {
        assert_eq!(
            frame(
                "hello",
                0,
                "UTC",
                Some("<active-project root=\"/p\"/>"),
                false
            ),
            "<current-time>1970-01-01T00:00:00+00:00</current-time>\n<active-project root=\"/p\"/>\nhello"
        );
        assert_eq!(
            frame("hello", 0, "UTC", None, false),
            "<current-time>1970-01-01T00:00:00+00:00</current-time>\nhello"
        );
    }

    #[test]
    fn a_ticket_prompt_carries_the_objective_the_key_and_the_context() {
        let prompt = ticket_prompt("do it", Some("because"), "t1-2");
        assert_eq!(
            prompt,
            "# Objective\ndo it\n\nTool environment: MEEPO_IDEMPOTENCY_KEY=t1-2. Pass this value as the idempotency key on external API calls.\n\n# Context\nbecause"
        );
        assert!(!ticket_prompt("do it", None, "t1-1").contains("# Context"));
    }

    #[test]
    fn the_time_is_shown_in_the_session_timezone() {
        assert_eq!(
            frame("hi", 1_797_078_000_000, "Asia/Shanghai", None, false),
            "<current-time>2026-12-12T20:20:00+08:00</current-time>\nhi"
        );
    }
}
