//! Turns that queue behind a busy session are answered together.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;

use meepo_agent::{Message, Part};
use support::models::{ScriptedModels, gated, text};
use support::{Stack, TestWorker};
use tokio::sync::Notify;

#[tokio::test(flavor = "multi_thread")]
async fn turns_queued_behind_a_running_one_run_as_one_turn() {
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
    stack.console.wait_for_status(&two, "completed").await;
    for absorbed in [&three, &four] {
        stack.console.wait_for_status(absorbed, "merged").await;
        let run = stack.console.run(absorbed).await;
        assert_eq!(run["mergedIntoRunId"], two.as_str());
        assert_eq!(
            stack.console.event_types(absorbed).await,
            ["run_merged"],
            "an absorbed run ends with its merge event"
        );
    }

    // The model read the three messages in one user turn, in order.
    let text = {
        let seen = models.seen.lock().unwrap();
        let Message::User { parts } = seen.last().unwrap().last().unwrap() else {
            panic!("the last message is the user's");
        };
        let Part::Text { text } = &parts[0] else {
            panic!("text");
        };
        text.clone()
    };
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} in {text}"))
    };
    assert!(at("[queued message 1]") < at("two"));
    assert!(at("two") < at("[queued message 2]"));
    assert!(at("[queued message 2]") < at("three"));
    assert!(at("three") < at("four"));
    worker.stop().await;
}
