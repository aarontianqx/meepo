//! The skill index in the system prompt: read when a session starts, kept while it runs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::Path;

use support::models::{ScriptedModels, reply, text};
use support::{Stack, TestWorker};

fn skill(root: &Path, name: &str, description: &str) {
    let dir = root.join("skills").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\nInstructions.\n"),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_keeps_the_skills_it_started_with_and_a_new_one_sees_new_skills() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let models = ScriptedModels::new(vec![
        reply(vec![text("one")]),
        reply(vec![text("two")]),
        reply(vec![text("three")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    skill(worker.data_dir(), "deploy", "Ships a release");

    let run = stack.console.send(&space.session_id, "first").await;
    stack.console.wait_for_status(&run, "completed").await;
    skill(worker.data_dir(), "triage", "Sorts incoming bugs");
    let run = stack.console.send(&space.session_id, "second").await;
    stack.console.wait_for_status(&run, "completed").await;

    let other = stack.console.open_session(&space.id).await;
    let run = stack
        .console
        .send(other["id"].as_str().unwrap(), "third")
        .await;
    stack.console.wait_for_status(&run, "completed").await;

    let systems = models.systems.lock().unwrap().clone();
    assert!(
        systems[0].contains("- deploy: Ships a release ("),
        "{}",
        systems[0]
    );
    assert!(!systems[0].contains("triage"));
    assert_eq!(systems[1], systems[0], "a warm session keeps its prompt");
    assert!(
        systems[2].contains("- deploy:") && systems[2].contains("- triage: Sorts incoming bugs (")
    );
    worker.stop().await;
}
