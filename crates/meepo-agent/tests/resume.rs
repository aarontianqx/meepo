//! Resuming from the journal: exact replay and crash repair.

mod support;

use meepo_agent::{Agent, Journal, JournalError, Message};
use serde_json::json;
use support::{
    Scripted, assistant, call, journal_lines, no_cancellations, reasoning, settings, text, tools,
};
use tokio_util::sync::CancellationToken;

mod replay {
    use super::*;

    #[tokio::test]
    async fn a_cold_start_replays_the_exact_context_including_signatures() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let model = Scripted::new(vec![
            vec![(
                0,
                assistant(vec![reasoning(), call("c1", "echo", json!({"v": 1}))]),
            )],
            vec![(0, assistant(vec![reasoning(), text("done")]))],
            vec![(0, assistant(vec![text("turn 2 answer")]))],
        ]);
        let (mut agent, _steer) = Agent::resume(
            model.clone(),
            tools(no_cancellations()),
            &path,
            1_000_000,
            settings(),
        )
        .unwrap();
        agent
            .run_turn("hello", CancellationToken::new(), |_| {})
            .await;
        let before = agent.messages().to_vec();
        drop(agent);

        let (mut resumed, _steer) = Agent::resume(
            model.clone(),
            tools(no_cancellations()),
            &path,
            1_000_000,
            settings(),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(resumed.messages()).unwrap(),
            serde_json::to_string(&before).unwrap(),
            "replay equals the live context byte for byte"
        );
        resumed
            .run_turn("second", CancellationToken::new(), |_| {})
            .await;
        let seen = model.seen.lock().unwrap();
        let last_request = seen.last().unwrap();
        assert_eq!(
            &last_request[..before.len()],
            &before[..],
            "the model sees the exact prefix"
        );
    }
}

mod crash_repair {
    use super::*;

    #[tokio::test]
    async fn an_unanswered_tool_call_gets_an_unknown_outcome_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let (mut journal, _) = Journal::open(&path).unwrap();
        journal.append_message(&Message::user_text("x")).unwrap();
        journal
            .append_message(&Message::Assistant {
                parts: vec![call("c9", "echo", json!({}))],
                origin: "anthropic".to_owned(),
            })
            .unwrap();
        drop(journal);

        let (agent, _steer) = Agent::resume(
            Scripted::new(vec![]),
            tools(no_cancellations()),
            &path,
            1_000_000,
            settings(),
        )
        .unwrap();
        assert!(matches!(
            agent.messages().last(),
            Some(Message::ToolResult { call, is_error: true, .. }) if call == "c9"
        ));
        assert_eq!(journal_lines(&path), 3, "the answer is journaled too");
    }
}

mod damaged_journal {
    use super::*;

    #[test]
    fn a_torn_last_line_is_cut_off_and_appending_continues() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let (mut journal, _) = Journal::open(&path).unwrap();
        journal.append_message(&Message::user_text("kept")).unwrap();
        drop(journal);
        // A crash in the middle of the next write.
        let mut content = std::fs::read_to_string(&path).unwrap();
        content.push_str("{\"v\":1,\"entry\":{\"type\":\"mess");
        std::fs::write(&path, content).unwrap();

        let (mut journal, messages) = Journal::open(&path).unwrap();
        assert_eq!(messages, [Message::user_text("kept")]);
        journal
            .append_message(&Message::user_text("after"))
            .unwrap();
        drop(journal);
        let (_, messages) = Journal::open(&path).unwrap();
        assert_eq!(
            messages,
            [Message::user_text("kept"), Message::user_text("after")]
        );
    }

    #[test]
    fn damage_before_the_last_line_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, "not json\n").unwrap();
        assert!(matches!(
            Journal::open(&path),
            Err(JournalError::Corrupt { line: 1, .. })
        ));
    }

    #[test]
    fn an_unknown_format_version_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let line = r#"{"v":99,"entry":{"type":"message","message":{"role":"user","parts":[]}}}"#;
        std::fs::write(&path, format!("{line}\n")).unwrap();
        assert!(matches!(
            Journal::open(&path),
            Err(JournalError::UnsupportedVersion { line: 1, found: 99 })
        ));
    }
}
