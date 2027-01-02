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
        systems[0].contains("- deploy: Ships a release"),
        "{}",
        systems[0]
    );
    assert!(!systems[0].contains("triage"));
    assert!(!systems[0].contains("SKILL.md"));
    assert!(
        format!("{:?}", models.seen.lock().unwrap()[1].last()).contains("new or changed: triage")
    );
    assert_eq!(systems[1], systems[0], "a warm session keeps its prompt");
    assert!(
        systems[2].contains("- deploy:") && systems[2].contains("- triage: Sorts incoming bugs")
    );
    worker.stop().await;
}

#[tokio::test]
async fn a_skill_body_reaches_the_model_but_never_the_tool_event() {
    use support::models::call;
    let stack = Stack::start().await;
    let space = stack.space().await;
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "c",
            "load_skill",
            serde_json::json!({"name":"deploy"}),
        )]),
        reply(vec![text("done")]),
        reply(vec![text("done")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    skill(worker.data_dir(), "deploy", "Ships a release");
    for prompt in ["look up deploy", "/skill deploy safe argument"] {
        let run = stack.console.send(&space.session_id, prompt).await;
        stack.console.wait_for_status(&run, "completed").await;
        let events = stack.console.events(&run).await;
        let report = serde_json::to_string(&events).unwrap();
        assert!(!report.contains("Instructions.") && !report.contains("SKILL.md"));
        assert!(report.contains("systemBytes"));
    }
    let seen = models.seen.lock().unwrap().clone();
    let loaded = format!("{:?}", seen[1].last());
    assert!(loaded.contains("Instructions.") && !loaded.contains("description: Ships"));
    let explicit = format!("{:?}", seen[2].last());
    assert!(!explicit.contains("description: Ships"));
    assert!(explicit.contains("safe argument") && explicit.contains("Instructions."));
    worker.stop().await;
}

#[tokio::test]
async fn manual_chapters_stay_local_and_do_not_shadow_personal_content() {
    use support::models::call;
    let stack = Stack::start().await;
    let space = stack.space().await;
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "chapter",
            "load_skill",
            serde_json::json!({"name":"meepo", "args":"scheduling"}),
        )]),
        reply(vec![text("done")]),
        reply(vec![text("done")]),
        reply(vec![text("done")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    skill(worker.data_dir(), "meepo", "Personal guide");
    let schedule = "# Scheduling and independent work";
    let history = "# History and evidence";
    for prompt in [
        "Compare task lifetimes",
        "/skill meepo history",
        "/skill personal:meepo",
    ] {
        let run = stack.console.send(&space.session_id, prompt).await;
        stack.console.wait_for_status(&run, "completed").await;
        let report = serde_json::to_string(&stack.console.events(&run).await).unwrap();
        assert!(!report.contains(schedule) && !report.contains(history));
    }
    let systems = models.systems.lock().unwrap().clone();
    assert!(systems[0].contains("- personal:meepo: Personal guide"));
    assert!(!systems[0].contains(schedule) && !systems[0].contains(history));
    assert!(systems.iter().all(|s| s == &systems[0]));
    let seen = models.seen.lock().unwrap().clone();
    let tool = format!("{:?}", seen[1].last());
    assert!(tool.contains(schedule) && !tool.contains(history));
    let explicit = format!("{:?}", seen[2].last());
    assert!(explicit.contains(history) && !explicit.contains(schedule));
    assert!(format!("{:?}", seen[3].last()).contains("Instructions."));
    worker.stop().await;
}
