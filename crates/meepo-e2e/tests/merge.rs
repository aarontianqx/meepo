//! Inputs arriving during the last model call are still part of the live turn.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;

use meepo_agent::{Message, Part};
use support::models::{ScriptedModels, gated, text};
use support::{Stack, TestWorker};
use tokio::sync::Notify;

#[tokio::test(flavor = "multi_thread")]
async fn follow_ups_reach_the_running_turn_in_order() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let gate = Arc::new(Notify::new());
    let models = ScriptedModels::new(vec![
        gated(&gate, vec![text("first answer")]),
        support::models::reply(vec![text("answer to all three")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;

    let first = stack.console.send(&space.session_id, "one").await;
    stack.console.wait_for_status(&first, "running").await;
    let two = stack.console.send(&space.session_id, "two").await;
    let three = stack.console.send(&space.session_id, "three").await;
    let four = stack.console.send(&space.session_id, "four").await;
    gate.notify_one();

    stack.console.wait_for_status(&first, "completed").await;
    for absorbed in [&two, &three, &four] {
        stack.console.wait_for_status(absorbed, "merged").await;
        let run = stack.console.run(absorbed).await;
        assert_eq!(run["mergedIntoRunId"], first.as_str());
        assert_eq!(
            stack.console.event_types(absorbed).await,
            ["run_merged"],
            "an absorbed run ends with its merge event"
        );
    }

    {
        let seen = models.seen.lock().unwrap();
        let users = seen
            .last()
            .unwrap()
            .iter()
            .filter_map(|message| {
                let Message::User { parts } = message else {
                    return None;
                };
                let Part::Text { text } = &parts[0] else {
                    return None;
                };
                Some(text.as_str())
            })
            .collect::<Vec<_>>();
        assert!(users.ends_with(&["two", "three", "four"]), "{users:?}");
    }
    worker.stop().await;
}
