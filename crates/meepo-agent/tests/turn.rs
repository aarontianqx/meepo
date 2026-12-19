//! The turn loop: ordering, cancellation, steering and retry.

mod support;

use std::time::{Duration, Instant};

use meepo_agent::{Agent, AgentEvent, Message, ModelEvent, Outcome, Part};
use serde_json::json;
use support::{
    Scripted, assistant, call, journal_lines, no_cancellations, reasoning, settings, text, tools,
};
use tokio_util::sync::CancellationToken;

mod events_and_results {
    use super::*;

    #[tokio::test]
    async fn events_follow_the_journal_and_results_keep_call_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let model = Scripted::new(vec![
            vec![(
                0,
                assistant(vec![
                    reasoning(),
                    text("let me check"),
                    call("c1", "echo", json!({"v": 1})),
                    call("c2", "echo", json!({"v": 2})),
                ]),
            )],
            vec![(0, assistant(vec![reasoning(), text("done")]))],
        ]);
        let (mut agent, _steer) = Agent::resume(
            model,
            tools(no_cancellations()),
            &path,
            1_000_000,
            settings(),
        )
        .unwrap();
        let mut results = vec![];
        let outcome = agent
            .run_turn("hello", CancellationToken::new(), |event| match event {
                AgentEvent::Assistant {
                    journal_entries, ..
                }
                | AgentEvent::ToolResult {
                    journal_entries, ..
                } => {
                    assert!(
                        journal_lines(&path) >= journal_entries,
                        "event before journal write"
                    );
                    if let AgentEvent::ToolResult {
                        message: Message::ToolResult { call, .. },
                        ..
                    } = event
                    {
                        results.push(call);
                    }
                }
                _ => {}
            })
            .await;
        assert_eq!(outcome, Outcome::Completed);
        assert_eq!(results, ["c1", "c2"]);
    }
}

mod cancellation {
    use super::*;

    #[tokio::test]
    async fn cancel_during_the_model_stream_journals_no_partial_message() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![vec![(5_000, assistant(vec![text("never")]))]]);
        let (mut agent, _steer) = Agent::resume(
            model,
            tools(no_cancellations()),
            &dir.path().join("session.jsonl"),
            1_000_000,
            settings(),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            trigger.cancel();
        });
        let started = Instant::now();
        let outcome = agent.run_turn("hi", cancel, |_| {}).await;
        assert_eq!(outcome, Outcome::Cancelled);
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(agent.messages().len(), 1, "only the user input");
    }

    #[tokio::test]
    async fn cancel_during_a_tool_keeps_call_and_result_paired() {
        let dir = tempfile::tempdir().unwrap();
        let cancelled = no_cancellations();
        let model = Scripted::new(vec![vec![(
            0,
            assistant(vec![call("s1", "sleep", json!({"ms": 10_000}))]),
        )]]);
        let (mut agent, _steer) = Agent::resume(
            model,
            tools(cancelled.clone()),
            &dir.path().join("session.jsonl"),
            1_000_000,
            settings(),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            trigger.cancel();
        });
        let outcome = agent.run_turn("go", cancel, |_| {}).await;
        assert_eq!(outcome, Outcome::Cancelled);
        assert_eq!(
            *cancelled.lock().unwrap(),
            1,
            "the tool observed cancellation"
        );
        assert!(matches!(
            agent.messages().last(),
            Some(Message::ToolResult { is_error: true, .. })
        ));
    }
}

mod steering_and_retry {
    use super::*;

    #[tokio::test]
    async fn steering_reaches_the_model_before_the_next_request() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![
            vec![(0, assistant(vec![call("e1", "echo", json!({"v": 1}))]))],
            vec![(0, assistant(vec![text("ok")]))],
        ]);
        let (mut agent, steer) = Agent::resume(
            model.clone(),
            tools(no_cancellations()),
            &dir.path().join("session.jsonl"),
            1_000_000,
            settings(),
        )
        .unwrap();
        steer.send("actually use B".to_owned()).unwrap();
        agent
            .run_turn("do A", CancellationToken::new(), |_| {})
            .await;
        let seen = model.seen.lock().unwrap();
        assert!(seen[0].iter().any(
            |m| matches!(m, Message::User { parts } if parts == &vec![text("actually use B")])
        ));
    }

    #[tokio::test]
    async fn a_steer_that_arrives_during_the_final_response_is_answered_in_the_same_turn() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![
            vec![(0, assistant(vec![text("first answer")]))],
            vec![(0, assistant(vec![text("second answer")]))],
        ]);
        let (mut agent, steer) = Agent::resume(
            model.clone(),
            tools(no_cancellations()),
            &dir.path().join("session.jsonl"),
            1_000_000,
            settings(),
        )
        .unwrap();
        let mut sent = false;
        let outcome = agent
            .run_turn("do A", CancellationToken::new(), |event: AgentEvent| {
                if matches!(event, AgentEvent::Assistant { .. }) && !sent {
                    sent = true;
                    steer.send("also B".to_owned()).unwrap();
                }
            })
            .await;
        assert_eq!(outcome, Outcome::Completed);
        let seen = model.seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "the steer must trigger one more request");
        assert!(
            seen[1]
                .iter()
                .any(|m| matches!(m, Message::User { parts } if parts == &vec![text("also B")]))
        );
    }

    #[tokio::test]
    async fn a_stream_with_visible_partial_text_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let model = Scripted::new(vec![
            vec![(0, ModelEvent::TextDelta("par".to_owned()))], // ends without Done
            vec![(0, assistant(vec![text("full")]))],
        ]);
        let (mut agent, _steer) = Agent::resume(
            model,
            tools(no_cancellations()),
            &dir.path().join("session.jsonl"),
            1_000_000,
            settings(),
        )
        .unwrap();
        let mut retried = 0;
        let outcome = agent
            .run_turn("hi", CancellationToken::new(), |event| {
                if event == AgentEvent::Retried {
                    retried += 1;
                }
            })
            .await;
        assert_eq!(
            (outcome, retried),
            (Outcome::Failed("incomplete_stream".into()), 0)
        );
    }
}

mod pictures {
    use super::*;

    #[tokio::test]
    async fn a_picture_follows_the_results_of_its_step_as_a_user_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let model = Scripted::new(vec![
            vec![(
                0,
                assistant(vec![
                    call("c1", "camera", json!({})),
                    call("c2", "echo", json!({"v": 2})),
                ]),
            )],
            vec![(0, assistant(vec![text("nice")]))],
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
            .run_turn("look", CancellationToken::new(), |_| {})
            .await;

        let roles: Vec<&str> = agent
            .messages()
            .iter()
            .map(|message| match message {
                Message::User { .. } => "user",
                Message::Assistant { .. } => "assistant",
                Message::ToolResult { .. } => "tool",
            })
            .collect();
        assert_eq!(
            roles,
            ["user", "assistant", "tool", "tool", "user", "assistant"]
        );
        let Message::User { parts } = &agent.messages()[4] else {
            panic!("expected the picture message");
        };
        assert_eq!(
            parts[1],
            Part::Image {
                mime: "image/jpeg".to_owned(),
                data: "QUJD".to_owned()
            }
        );

        // The journal keeps the picture, so a restart replays it.
        let (resumed, _steer) = Agent::resume(
            model,
            tools(no_cancellations()),
            &path,
            1_000_000,
            settings(),
        )
        .unwrap();
        assert_eq!(resumed.messages(), agent.messages());
    }
}
