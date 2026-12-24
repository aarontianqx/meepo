//! The two-stage system prompt through a real server and worker.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use serde_json::json;
use support::models::ScriptedModels;
use support::{Stack, TestWorker};

/// The first user text of the latest request, which opens with `<current-time>`.
fn last_turn_time(models: &ScriptedModels) -> String {
    let seen = models.seen.lock().unwrap();
    let last = seen.last().unwrap();
    let meepo_agent::Message::User { parts } = last.last().unwrap() else {
        panic!("the request does not end with the user turn");
    };
    let meepo_agent::Part::Text { text } = &parts[0] else {
        panic!("the user turn is not text");
    };
    text.lines().next().unwrap().to_owned()
}

#[tokio::test]
async fn a_session_freezes_its_identity_and_new_sessions_follow_the_space() {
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
    assert!(last_turn_time(&models).ends_with("+00:00</current-time>"));

    stack
        .console
        .patch(
            &format!("/api/spaces/{}", space.id),
            json!({"description": "Release notes", "instructions": "Be brief.",
                   "timezone": "Asia/Shanghai"}),
        )
        .await;

    // The session created before the change keeps what it froze.
    let second = stack.console.send(&space.session_id, "two").await;
    stack.console.wait_for_status(&second, "completed").await;
    assert!(last_turn_time(&models).ends_with("+00:00</current-time>"));

    assert!(format!("{:?}", models.seen.lock().unwrap()[1].last()).contains("Be brief."));
    // A session created afterwards reads the new settings.
    let fresh = stack.console.open_session(&space.id).await;
    let third = stack
        .console
        .send(fresh["id"].as_str().unwrap(), "three")
        .await;
    stack.console.wait_for_status(&third, "completed").await;
    assert!(last_turn_time(&models).ends_with("+08:00</current-time>"));

    let systems = models.systems.lock().unwrap().clone();
    assert_eq!(systems.len(), 3);
    assert_eq!(
        systems[0], systems[1],
        "the prompt must stay byte-identical"
    );
    assert!(systems[0].contains("Timezone: UTC."));
    assert!(systems[0].contains("Space description: (none)."));
    assert!(systems[0].contains("Initial working directory: "));
    let declarations = models.declarations.lock().unwrap().clone();
    assert_eq!(declarations.len(), systems.len());
    for (system, tools) in systems.iter().zip(&declarations) {
        for name in ["bash", "memory_write"] {
            let spec = tools.iter().find(|tool| tool.name == name).unwrap();
            assert!(!spec.description.is_empty());
            assert!(!system.contains(&spec.description));
        }
    }
    assert!(systems[2].contains("Timezone: Asia/Shanghai."));
    assert!(systems[2].contains("Space description: Release notes."));
    assert!(systems[2].contains("Space instructions\nBe brief."));
    worker.stop().await;
}

#[tokio::test]
async fn an_unknown_timezone_is_rejected_when_the_space_is_edited() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let response = reqwest::Client::new()
        .patch(format!("http://{}/api/spaces/{}", stack.addr(), space.id))
        .bearer_auth(support::ADMIN_TOKEN)
        .json(&json!({"timezone": "Mars/Olympus"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
}

#[tokio::test]
async fn bash_runs_in_the_session_timezone() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    stack
        .console
        .patch(
            &format!("/api/spaces/{}", space.id),
            json!({"timezone": "Asia/Shanghai"}),
        )
        .await;
    let fresh = stack.console.open_session(&space.id).await;
    let models = ScriptedModels::new(vec![
        support::models::reply(vec![support::models::call(
            "c1",
            "bash",
            json!({"command": "echo $TZ"}),
        )]),
        support::models::reply(vec![support::models::text("done")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    let run = stack
        .console
        .send(fresh["id"].as_str().unwrap(), "tz")
        .await;
    stack.console.wait_for_status(&run, "completed").await;
    let events = stack.console.events(&run).await;
    let output = events
        .iter()
        .find(|event| event["event"]["type"] == "tool_result")
        .and_then(|event| event["event"]["result"].as_str())
        .unwrap()
        .to_owned();
    assert_eq!(output.trim(), "Asia/Shanghai");
    worker.stop().await;
}
