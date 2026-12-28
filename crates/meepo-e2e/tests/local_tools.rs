//! A session's local tools work in its own directory on the worker.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use serde_json::json;
use support::models::{ScriptedModels, call, reply, text};
use support::{Stack, TestWorker};

#[tokio::test]
async fn write_bash_and_read_share_the_session_directory() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "c1",
            "write",
            json!({"path": "notes/hello.txt", "content": "hi there\n"}),
        )]),
        reply(vec![call(
            "c2",
            "bash",
            json!({"command": "cat notes/hello.txt && pwd"}),
        )]),
        reply(vec![call("c3", "read", json!({"path": "notes/hello.txt"}))]),
        reply(vec![text("done")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;

    let run_id = stack.console.send(&space.session_id, "do the work").await;
    stack.console.wait_for_status(&run_id, "completed").await;

    let events = stack.console.events(&run_id).await;
    let results: Vec<(&str, bool)> = events
        .iter()
        .filter(|event| event["event"]["type"] == "tool_result")
        .map(|event| {
            (
                event["event"]["result"].as_str().unwrap(),
                event["event"]["isError"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0], ("Successfully wrote to notes/hello.txt", false));
    let session_dir = worker.data_dir().join("sessions").join(&space.session_id);
    let canonical = session_dir.canonicalize().unwrap();
    assert_eq!(
        results[1],
        (
            format!("hi there\n{}\n", canonical.display()).as_str(),
            false
        )
    );
    assert_eq!(results[2], ("hi there\n", false));
    assert_eq!(
        std::fs::read_to_string(session_dir.join("notes/hello.txt")).unwrap(),
        "hi there\n"
    );
    // The journal lives apart from the directory the tools work in.
    assert!(
        worker
            .data_dir()
            .join("journals")
            .join(format!("{}.jsonl", space.session_id))
            .exists()
    );
    worker.stop().await;
}

#[tokio::test]
async fn project_instructions_are_sent_once_across_runs_of_a_session() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "c1",
            "bash",
            json!({"command": "mkdir -p proj/.git && echo 'be brief' > proj/AGENTS.md && echo data > proj/f.txt"}),
        )]),
        reply(vec![call("c2", "read", json!({"path": "proj/f.txt"}))]),
        reply(vec![text("first done")]),
        // The next run starts from the journal and must not see the file again.
        reply(vec![call("c3", "read", json!({"path": "proj/f.txt"}))]),
        reply(vec![text("second done")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;

    let first = stack.console.send(&space.session_id, "set up").await;
    stack.console.wait_for_status(&first, "completed").await;
    let second = stack.console.send(&space.session_id, "look again").await;
    stack.console.wait_for_status(&second, "completed").await;

    let read_result = |events: &[serde_json::Value]| {
        events
            .iter()
            .filter(|event| event["event"]["type"] == "tool_result")
            .filter_map(|event| event["event"]["result"].as_str().map(str::to_owned))
            .next_back()
            .unwrap()
    };
    let first_result = read_result(&stack.console.events(&first).await);
    assert!(first_result.starts_with("data\n"), "{first_result}");
    assert!(!first_result.contains("[Project instructions: "));
    assert!(!first_result.contains("be brief"));
    let last = format!("{:?}", models.seen.lock().unwrap().last());
    assert_eq!(last.matches("[Project instructions: ").count(), 1);
    assert!(last.contains("be brief"));
    let second_result = read_result(&stack.console.events(&second).await);
    assert_eq!(second_result, "data\n");

    // Every turn opens with the time; the project the first run worked in is announced once.
    let user_texts: Vec<String> = models
        .seen
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .iter()
        .filter_map(|message| match message {
            meepo_agent::Message::User { parts } => match &parts[0] {
                meepo_agent::Part::Text { text } => Some(text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(user_texts.len(), 2);
    assert!(user_texts[0].starts_with("<current-time>"));
    assert!(user_texts[0].ends_with("\nset up"));
    assert!(user_texts[1].starts_with("<current-time>"));
    assert!(
        user_texts[1].contains("<active-project root=\""),
        "{}",
        user_texts[1]
    );
    assert!(user_texts[1].ends_with("\nlook again"));
    worker.stop().await;
}

#[tokio::test]
async fn compaction_carries_project_instructions_into_the_note() {
    let stack = Stack::start().await;
    // Leave room for the full catalog. The previous answer alone will cross the soft limit.
    let space = stack.space_with_window(16000).await;
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "c1",
            "bash",
            json!({"command": "mkdir -p proj/.git && echo 'be brief' > proj/AGENTS.md && echo data > proj/f.txt"}),
        )]),
        reply(vec![call("c2", "read", json!({"path": "proj/f.txt"}))]),
        reply(vec![text(&"a".repeat(54000))]),
        reply(vec![text("PROJECT SUMMARY")]),
        reply(vec![text("SUMMARY OF EARLIER WORK")]),
        reply(vec![text("final")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;

    let mut runs = vec![];
    for prompt in ["set up", "go on"] {
        let run = stack.console.send(&space.session_id, prompt).await;
        stack.console.wait_for_status(&run, "completed").await;
        runs.push(run);
    }

    // The sixth request is the second run's own: its first message is the compaction note.
    let (count, first) = {
        let seen = models.seen.lock().unwrap();
        (seen.len(), seen.last().unwrap()[0].clone())
    };
    assert_eq!(count, 6);
    let meepo_agent::Message::User { parts } = &first else {
        panic!("{first:?}")
    };
    let meepo_agent::Part::Text { text } = &parts[0] else {
        panic!()
    };
    assert!(text.starts_with("<system_note>[Summary of earlier events]\nSUMMARY OF EARLIER WORK"));
    assert!(
        text.contains("[Project instructions carried over]"),
        "{text}"
    );
    assert!(text.contains("be brief"));
    assert!(text.contains("meepo history with --here"));

    let events = stack.console.events(&runs[1]).await;
    assert!(
        events
            .iter()
            .any(|event| event["event"]["type"] == "context_note")
    );
    worker.stop().await;
}

/// The user messages of the latest model request, as parts.
fn last_request_user_parts(models: &ScriptedModels) -> Vec<Vec<meepo_agent::Part>> {
    models
        .seen
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .iter()
        .filter_map(|message| match message {
            meepo_agent::Message::User { parts } => Some(parts.clone()),
            _ => None,
        })
        .collect()
}

/// Runs one turn in which the model reads a fresh PNG, and returns what the model saw next.
async fn read_a_picture(stack: &Stack, space: &support::Space) -> Vec<Vec<meepo_agent::Part>> {
    let dir = tempfile::tempdir().unwrap();
    let picture = dir.path().join("pic.png");
    image::RgbImage::from_pixel(16, 16, image::Rgb([200, 30, 30]))
        .save(&picture)
        .unwrap();
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "c1",
            "read",
            json!({"path": picture.to_str().unwrap()}),
        )]),
        reply(vec![text("seen")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    let run = stack.console.send(&space.session_id, "look").await;
    stack.console.wait_for_status(&run, "completed").await;
    worker.stop().await;
    last_request_user_parts(&models)
}

#[tokio::test]
async fn reading_an_image_shows_it_to_a_model_that_can_see() {
    let stack = Stack::start().await;
    let space = stack.space_with_image_input().await;
    let users = read_a_picture(&stack, &space).await;
    let picture = users.last().unwrap();
    assert!(
        matches!(&picture[0], meepo_agent::Part::Text { text } if text.starts_with("[Images returned by tool call c1]"))
    );
    assert!(
        matches!(&picture[1], meepo_agent::Part::Image { mime, data } if mime == "image/jpeg" && !data.is_empty())
    );
}

#[tokio::test]
async fn a_text_only_model_is_told_the_image_was_not_attached() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let users = read_a_picture(&stack, &space).await;
    assert_eq!(users.len(), 1, "no picture message for a text-only model");
}

#[tokio::test]
async fn a_background_process_survives_turns_and_can_be_stopped_in_the_console() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "c1",
            "bash",
            json!({"command":"printf local-only; sleep 90","description":"Preview","background":true}),
        )]),
        reply(vec![text("started")]),
        reply(vec![call("c2", "process_list", json!({}))]),
        reply(vec![text("listed")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    for turn in ["start", "list"] {
        let id = stack.console.send(&space.session_id, turn).await;
        stack.console.wait_for_status(&id, "completed").await;
        let events = stack.console.events(&id).await;
        assert!(
            events.iter().any(|e| e["event"]["result"]
                .as_str()
                .is_some_and(|s| s.contains("proc_") && s.contains("running"))),
            "{events:?}"
        );
    }
    support::eventually("process snapshot", || async {
        stack.console.get("/api/workers").await[0]["maintenance"]["processes"][0]["status"]
            == "running"
    })
    .await;
    let node = &stack.console.get("/api/workers").await[0];
    let job = &node["maintenance"]["processes"][0];
    let process = job["processId"].as_str().unwrap();
    let path = format!(
        "/api/workers/{}/processes/{process}/stop",
        node["id"].as_str().unwrap()
    );
    models.extend(vec![
        reply(vec![call(
            "c3",
            "process_output",
            json!({"processId":process}),
        )]),
        reply(vec![text("read")]),
    ]);
    let id = stack.console.send(&space.session_id, "check").await;
    stack.console.wait_for_status(&id, "completed").await;
    assert!(format!("{:?}", models.seen.lock().unwrap().last()).contains("local-only"));
    assert!(!format!("{:?}", stack.console.events(&id).await).contains("local-only"));
    assert_ne!(
        stack
            .console
            .as_user("outsider")
            .attempt(reqwest::Method::POST, &path, json!({}))
            .await
            .0,
        200
    );
    stack.console.post(&path, json!({})).await;
    support::eventually("stop acknowledged", || async {
        stack.console.get("/api/workers").await[0]["maintenance"]["processes"][0]["status"]
            == "stopped"
    })
    .await;
    worker.stop().await;
}

#[tokio::test]
async fn a_finished_command_wakes_an_idle_session_once() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "c1",
            "bash",
            json!({"command":"sleep 1; exit 7","background":true}),
        )]),
        reply(vec![text("started")]),
        reply(vec![text("finished")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    let id = stack.console.send(&space.session_id, "start").await;
    stack.console.wait_for_status(&id, "completed").await;
    support::eventually("process wake", || async {
        models.seen.lock().unwrap().len() >= 3
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(models.seen.lock().unwrap().len(), 3);
    assert!(format!("{:?}", models.seen.lock().unwrap().last()).contains("<process-update>"));
    worker.stop().await;
}
