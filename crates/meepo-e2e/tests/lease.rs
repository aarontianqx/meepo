//! Leases and fencing: a worker that went away loses its runs, and cannot write afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use support::models::{ScriptedModels, gated, text};
use support::proxy::Proxy;
use support::{Stack, TestWorker, eventually};
use tokio::sync::Notify;

mod expired_lease {
    use super::*;

    #[tokio::test]
    async fn a_silent_worker_loses_its_running_run_and_is_fenced_when_it_returns() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let proxy = Proxy::start(stack.addr()).await;
        let gate = Arc::new(Notify::new());
        let models = ScriptedModels::new(vec![gated(&gate, vec![text("too late")])]);
        let worker = TestWorker::start(
            format!("ws://{}", proxy.addr),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        let run_id = stack.console.send(&space.session_id, "go").await;
        stack.console.wait_for_status(&run_id, "running").await;

        // The worker drops off the network and the lease runs out.
        proxy.accept(false);
        proxy.cut();
        stack.clock.advance(Duration::from_secs(610));
        stack.console.wait_for_status(&run_id, "failed").await;
        assert_eq!(
            stack.console.run(&run_id).await["terminalReason"],
            "lease_lost"
        );

        // It returns and finishes its model call; the server must not take the reply.
        proxy.accept(true);
        gate.notify_one();
        eventually("the worker to give up the run", || async {
            worker.worker.active_run_count() == 0
        })
        .await;
        assert_eq!(
            stack.console.event_types(&run_id).await,
            ["run_started", "run_failed"]
        );
        worker.stop().await;
    }
}

mod stale_epoch {
    use super::*;

    #[tokio::test]
    async fn a_dispatch_replayed_to_another_worker_fences_the_first_one() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let proxy = Proxy::start(stack.addr()).await;
        let worker_a = TestWorker::start(
            format!("ws://{}", proxy.addr),
            &space.token,
            ScriptedModels::new(vec![]).provider(),
        );
        worker_a.connected().await;

        // A receives the dispatch but nothing it says reaches the server.
        proxy.mute_upstream(true);
        let run_id = stack.console.send(&space.session_id, "go").await;
        stack.console.wait_for_status(&run_id, "dispatched").await;
        proxy.accept(false);
        proxy.cut();

        // The unstarted dispatch expires and goes back to the queue.
        stack.clock.advance(Duration::from_secs(10));
        stack.console.wait_for_status(&run_id, "queued").await;

        // B takes it with a newer epoch and finishes it.
        let token_b = stack.worker_token(&space.id).await;
        let worker_b = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &token_b,
            ScriptedModels::new(vec![]).provider(),
        );
        worker_b.connected().await;
        // Main sessions follow the space's worker: B takes over only after an explicit rebind.
        stack
            .console
            .post(
                &format!("/api/spaces/{}/binding", space.id),
                json!({"workerId": worker_b.worker.worker_id()}),
            )
            .await;
        stack.console.wait_for_status(&run_id, "completed").await;
        let run = stack.console.run(&run_id).await;
        assert_eq!(run["dispatchEpoch"], 2);
        assert_eq!(run["workerId"], worker_b.worker.worker_id());

        // A comes back still holding epoch 1; the server fences it.
        proxy.mute_upstream(false);
        proxy.accept(true);
        eventually("the first worker to give up the run", || async {
            worker_a.worker.active_run_count() == 0
        })
        .await;
        assert_eq!(
            stack.console.event_types(&run_id).await,
            [
                "run_started",
                "run_metric",
                "assistant_text",
                "run_completed"
            ]
        );
        worker_a.stop().await;
        worker_b.stop().await;
    }
}

mod rebind_while_running {
    use super::*;

    #[tokio::test]
    async fn a_rebind_fails_the_running_turn_as_interrupted() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let gate = Arc::new(Notify::new());
        let models = ScriptedModels::new(vec![gated(&gate, vec![text("never sent")])]);
        let worker_a = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker_a.connected().await;
        let run_id = stack.console.send(&space.session_id, "go").await;
        stack.console.wait_for_status(&run_id, "running").await;

        let token_b = stack.worker_token(&space.id).await;
        let worker_b = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &token_b,
            ScriptedModels::new(vec![]).provider(),
        );
        worker_b.connected().await;
        stack
            .console
            .post(
                &format!("/api/spaces/{}/binding", space.id),
                json!({"workerId": worker_b.worker.worker_id()}),
            )
            .await;

        stack.console.wait_for_status(&run_id, "failed").await;
        assert_eq!(
            stack.console.run(&run_id).await["terminalReason"],
            "interrupted"
        );
        gate.notify_one();
        worker_a.stop().await;
        worker_b.stop().await;
    }
}
