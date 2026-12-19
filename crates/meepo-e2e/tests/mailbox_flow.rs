//! The happy path through real sockets: console mailbox, dispatch, events and transcript.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use std::time::Duration;

use serde_json::json;
use support::models::{ScriptedModels, call, reply, text};
use support::{Stack, TestWorker};

mod message_to_run {
    use super::*;

    #[tokio::test]
    async fn a_mailbox_message_runs_and_its_events_and_reply_are_visible() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let models = ScriptedModels::new(vec![reply(vec![text("hello back")])]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        let run_id = stack.console.send(&space.session_id, "hello").await;
        stack.console.wait_for_status(&run_id, "completed").await;

        assert_eq!(
            stack.console.event_types(&run_id).await,
            [
                "run_started",
                "run_metric",
                "assistant_text",
                "run_completed"
            ]
        );
        let events = stack.console.transcript(&space.session_id).await;
        let transcript: Vec<(&str, &str)> = events
            .iter()
            .filter(|e| matches!(e["type"].as_str(), Some("user_message" | "assistant_text")))
            .map(|e| {
                (
                    e["type"].as_str().unwrap(),
                    e["payload"]["content"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            transcript,
            [("user_message", "hello"), ("assistant_text", "hello back")]
        );
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_run_queued_before_any_worker_exists_starts_when_one_connects() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let run_id = stack.console.send(&space.session_id, "anyone there").await;
        tokio::time::sleep(Duration::from_millis(1_200)).await;
        assert_eq!(stack.console.status(&run_id).await, "queued");

        let models = ScriptedModels::new(vec![]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        stack.console.wait_for_status(&run_id, "completed").await;
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_later_run_in_the_session_sees_the_earlier_conversation() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let models = ScriptedModels::new(vec![]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        let first = stack.console.send(&space.session_id, "one").await;
        stack.console.wait_for_status(&first, "completed").await;
        let second = stack.console.send(&space.session_id, "two").await;
        stack.console.wait_for_status(&second, "completed").await;

        // user "one", assistant "ok", user "two": the journal carried the first turn over.
        let last_request_len = models.seen.lock().unwrap().last().map(Vec::len);
        assert_eq!(last_request_len, Some(3));
        worker.stop().await;
    }
}

mod server_tools {
    use super::*;

    #[tokio::test]
    async fn a_tool_call_goes_through_the_server_and_its_result_is_recorded() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let models = ScriptedModels::new(vec![
            reply(vec![call("c1", "echo", json!({"v": 7}))]),
            reply(vec![text("done")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        let run_id = stack.console.send(&space.session_id, "use the tool").await;
        stack.console.wait_for_status(&run_id, "completed").await;

        assert_eq!(
            stack.console.event_types(&run_id).await,
            [
                "run_started",
                "run_metric",
                "tool_call",
                "tool_result",
                "run_metric",
                "assistant_text",
                "run_completed"
            ]
        );
        let events = stack.console.events(&run_id).await;
        let result = events[3]["event"]["result"].as_str().unwrap();
        assert!(
            result.contains("\"echo\"") && result.contains('7'),
            "{result}"
        );
        assert_eq!(events[3]["event"]["isError"], false);
        worker.stop().await;
    }
}
