//! The server's half of a session's system prompt: the identity block frozen per session.

use meepo_core::{Space, format_time};

/// The text a session shows in place of an unset space description.
const NO_DESCRIPTION: &str = "(none)";

/// Where the prompt's agent works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Window {
    Session {
        created_ms: i64,
    },
    /// A ticket attempt: no conversation, no chat window.
    Ticket,
}

/// The identity block for an agent in `space`. `timezone` is the session's own copy of
/// the space timezone.
pub fn render_base(space: &Space, timezone: &str, window: Window) -> String {
    let clock = match window {
        Window::Session { created_ms } => format!(
            "Session created at: {}. Current time is supplied with each turn.",
            format_time(created_ms, timezone)
        ),
        Window::Ticket => "Current time is supplied with the objective.".to_owned(),
    };
    let blocks = [
        format!(
            "You are Meepo, a general-purpose collaborative assistant in space \"{}\".",
            space.name
        ),
        format!(
            "Space description: {}.",
            space.description.as_deref().unwrap_or(NO_DESCRIPTION)
        ),
        format!(
            "Timezone: {timezone}. Every timestamp you are shown (current time, message times) \
             is ISO 8601 in this timezone and carries its UTC offset; write times you produce \
             the same way."
        ),
        clock,
    ];
    blocks.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn space() -> Space {
        Space::new("sp_1".to_owned(), "Docs".to_owned(), 0)
    }

    #[test]
    fn a_plain_space_renders_the_fixed_blocks_only() {
        let base = render_base(
            &space(),
            "Asia/Shanghai",
            Window::Session {
                created_ms: 1_797_078_000_000,
            },
        );
        assert!(base.starts_with(
            "You are Meepo, a general-purpose collaborative assistant in space \"Docs\"."
        ));
        assert!(base.contains("Space description: (none)."));
        assert!(base.contains("Timezone: Asia/Shanghai."));
        assert!(base.contains("Session created at: 2026-12-12T20:20:00+08:00."));
        assert!(!base.contains("[Project instructions: <path> …]"));
    }

    #[test]
    fn a_ticket_prompt_has_no_session_to_date() {
        let base = render_base(&space(), "UTC", Window::Ticket);
        assert!(base.contains("Current time is supplied with the objective."));
        assert!(!base.contains("Session created at"));
    }
}
