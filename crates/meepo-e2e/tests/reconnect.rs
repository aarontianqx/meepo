//! Connection loss during a run: nothing is lost and nothing is duplicated.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use support::models::{ScriptedModels, call, gated, text};
use support::proxy::Proxy;
use support::{Stack, TestWorker, eventually};
use tokio::sync::Notify;

mod cut_connection {
    use super::*;

    #[tokio::test]
    async fn a_run_resumes_after_the_link_is_cut_mid_run() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let proxy = Proxy::start(stack.addr()).await;
        let gate = Arc::new(Notify::new());
        let models = ScriptedModels::new(vec![
            support::models::reply(vec![call("c1", "echo", json!({"v": 1}))]),
            gated(&gate, vec![text("final")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", proxy.addr),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        let run_id = stack.console.send(&space.session_id, "go").await;

        // The tool result is durable and the model is now held back.
        eventually("the tool result to be stored", || async {
            stack.console.event_types(&run_id).await.len() == 4
        })
        .await;
        proxy.accept(false);
        proxy.cut();
        eventually("disconnect observed", || async {
            !worker.worker.is_connected()
        })
        .await;
        stack.clock.advance(Duration::from_secs(60));
        let node = stack
            .console
            .get(&format!("/api/workers/{}", worker.worker.worker_id()))
            .await;
        assert_eq!(node["maintenance"]["tasks"][0]["phase"], "recovering");
        gate.notify_one();
        proxy.accept(true);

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
        let seqs: Vec<u64> = stack
            .console
            .events(&run_id)
            .await
            .iter()
            .map(|event| event["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(
            proxy.connections(),
            2,
            "the worker must have reconnected once"
        );
        worker.stop().await;
    }

    #[tokio::test]
    async fn events_whose_acknowledgement_was_lost_are_not_stored_twice() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let proxy = Proxy::start(stack.addr()).await;
        let gate = Arc::new(Notify::new());
        let models = ScriptedModels::new(vec![gated(&gate, vec![text("held")])]);
        let worker = TestWorker::start(
            format!("ws://{}", proxy.addr),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        let run_id = stack.console.send(&space.session_id, "go").await;
        eventually("run_started to be stored", || async {
            stack.console.event_types(&run_id).await.len() == 1
        })
        .await;
        // The prompt exchange is over once the model is asked; only then is the link cut off.
        eventually("the model to be asked", || async {
            !models.seen.lock().unwrap().is_empty()
        })
        .await;

        // The reply reaches the server, but its acknowledgement never reaches the worker.
        proxy.mute_downstream(true);
        gate.notify_one();
        eventually("the reply to be stored", || async {
            stack.console.event_types(&run_id).await.len() == 3
        })
        .await;
        proxy.cut();
        proxy.mute_downstream(false);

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
        let replies = stack
            .console
            .transcript(&space.session_id)
            .await
            .into_iter()
            .filter(|event| event["type"] == "assistant_text")
            .count();
        assert_eq!(
            replies, 1,
            "the resent event must not reach the transcript twice"
        );
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_tool_does_not_run_before_its_call_is_acknowledged() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let proxy = Proxy::start(stack.addr()).await;
        let gate = Arc::new(Notify::new());
        let models = ScriptedModels::new(vec![
            gated(&gate, vec![call("c1", "echo", json!({"v": 1}))]),
            support::models::reply(vec![text("done")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", proxy.addr),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        let run_id = stack.console.send(&space.session_id, "go").await;
        eventually("run_started to be stored", || async {
            stack.console.event_types(&run_id).await.len() == 1
        })
        .await;
        // The prompt exchange is over once the model is asked; only then is the link cut off.
        eventually("the model to be asked", || async {
            !models.seen.lock().unwrap().is_empty()
        })
        .await;

        // The tool_call reaches the server, but its acknowledgement does not reach the worker.
        proxy.mute_downstream(true);
        gate.notify_one();
        eventually("the tool_call to be stored", || async {
            stack.console.event_types(&run_id).await.len() == 3
        })
        .await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(
            stack.console.event_types(&run_id).await,
            ["run_started", "run_metric", "tool_call"],
            "the tool must wait for the acknowledgement of its call"
        );

        proxy.cut();
        proxy.mute_downstream(false);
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
        worker.stop().await;
    }
}
