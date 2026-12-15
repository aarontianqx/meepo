//! A worker without the session's journal rebuilds the conversation from the server transcript.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;

use meepo_agent::{Message, Part};
use serde_json::json;
use support::models::{ScriptedModels, call, reply, text};
use support::{Stack, TestWorker};

/// Everything the model of `models` was shown in its latest request, flattened to readable text.
fn last_request(models: &Arc<ScriptedModels>) -> String {
    let seen = models.seen.lock().unwrap();
    let mut lines = Vec::new();
    for message in seen.last().unwrap() {
        let (role, parts) = match message {
            Message::User { parts } => ("user", parts),
            Message::Assistant { parts, .. } => ("assistant", parts),
            Message::ToolResult { parts, .. } => ("tool", parts),
        };
        for part in parts {
            match part {
                Part::Text { text } => lines.push(format!("{role}: {text}")),
                Part::ToolCall { name, .. } => lines.push(format!("{role}: call {name}")),
                _ => {}
            }
        }
    }
    lines.join("\n")
}

async fn rebind(stack: &Stack, space_id: &str, worker: &TestWorker) {
    stack
        .console
        .post(
            &format!("/api/spaces/{space_id}/binding"),
            json!({"workerId": worker.worker.worker_id()}),
        )
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_moved_away_and_back_sees_the_turns_run_elsewhere() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let models_a = ScriptedModels::new(vec![
        reply(vec![call("c1", "bash", json!({"command": "echo first"}))]),
        reply(vec![text("noted ALPHA")]),
        reply(vec![text("welcome back")]),
    ]);
    let worker_a = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models_a.provider(),
    );
    worker_a.connected().await;
    let run = stack
        .console
        .send(&space.session_id, "remember ALPHA")
        .await;
    stack.console.wait_for_status(&run, "completed").await;

    // The second worker has never seen the session and starts from the transcript.
    let models_b = ScriptedModels::new(vec![reply(vec![text("noted BRAVO")])]);
    let token_b = stack.worker_token(&space.id).await;
    let worker_b = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &token_b,
        models_b.provider(),
    );
    worker_b.connected().await;
    rebind(&stack, &space.id, &worker_b).await;
    let run = stack.console.send(&space.session_id, "now BRAVO").await;
    stack.console.wait_for_status(&run, "completed").await;
    let shown = last_request(&models_b);
    assert!(shown.contains("remember ALPHA"), "{shown}");
    assert!(shown.contains("assistant: call bash"), "{shown}");
    assert!(shown.contains("tool: first"), "{shown}");
    assert!(shown.contains("assistant: noted ALPHA"), "{shown}");
    assert!(shown.ends_with("now BRAVO"), "{shown}");

    // Moving back: A's own journal lacks B's turn, so it is dropped and rebuilt.
    rebind(&stack, &space.id, &worker_a).await;
    let run = stack.console.send(&space.session_id, "back to A").await;
    stack.console.wait_for_status(&run, "completed").await;
    let shown = last_request(&models_a);
    assert!(shown.contains("now BRAVO"), "{shown}");
    assert!(shown.contains("assistant: noted BRAVO"), "{shown}");
    assert!(shown.ends_with("back to A"), "{shown}");
    worker_a.stop().await;
    worker_b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_journal_is_rebuilt_from_the_transcript() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let models = ScriptedModels::new(vec![
        reply(vec![text("noted ALPHA")]),
        reply(vec![text("yes")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    let run = stack
        .console
        .send(&space.session_id, "remember ALPHA")
        .await;
    stack.console.wait_for_status(&run, "completed").await;

    std::fs::remove_file(
        worker
            .data_dir()
            .join("journals")
            .join(format!("{}.jsonl", space.session_id)),
    )
    .unwrap();
    let run = stack.console.send(&space.session_id, "still there?").await;
    stack.console.wait_for_status(&run, "completed").await;

    let shown = last_request(&models);
    assert!(shown.contains("remember ALPHA"), "{shown}");
    assert!(shown.contains("assistant: noted ALPHA"), "{shown}");
    assert!(shown.ends_with("still there?"), "{shown}");
    worker.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_turn_has_nothing_to_rebuild() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let models = ScriptedModels::new(vec![reply(vec![text("hello")])]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    let run = stack.console.send(&space.session_id, "hi").await;
    stack.console.wait_for_status(&run, "completed").await;
    assert_eq!(models.seen.lock().unwrap()[0].len(), 1);
    worker.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_history_is_summarized_once_and_the_summary_is_reused() {
    const TURNS: usize = 60;
    let stack = Stack::start().await;
    // A window of 8192 tokens summarizes what a worker holds beyond 16 KiB, 2 KiB at a time.
    let space = stack.space_with_window(8192).await;
    let long = "x".repeat(400);
    let models_a = ScriptedModels::new(
        (0..TURNS)
            .map(|_| reply(vec![text(&long)]))
            .collect::<Vec<_>>(),
    );
    let worker_a = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models_a.provider(),
    );
    worker_a.connected().await;
    for turn in 1..=TURNS {
        let run = stack
            .console
            .send(&space.session_id, &format!("marker-{turn:02}"))
            .await;
        stack.console.wait_for_status(&run, "completed").await;
    }

    // A worker new to the session reads 120 entries, 80 more than it keeps, and summarizes those.
    let models_b = ScriptedModels::new(
        (0..40)
            .map(|_| reply(vec![text("SUMMARY-FROM-B")]))
            .collect::<Vec<_>>(),
    );
    let token_b = stack.worker_token(&space.id).await;
    let worker_b = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &token_b,
        models_b.provider(),
    );
    worker_b.connected().await;
    rebind(&stack, &space.id, &worker_b).await;
    let run = stack.console.send(&space.session_id, "now B").await;
    stack.console.wait_for_status(&run, "completed").await;
    // The run pays for the summary requests too, besides its own request.
    let events = stack.console.events(&run).await;
    let usage = &events.last().unwrap()["event"]["usage"];
    assert!(usage["inputTokens"].as_u64().unwrap() > 10, "{usage}");
    let shown = last_request(&models_b);
    assert!(shown.contains("[Summary of earlier events]"), "{shown}");
    assert!(shown.contains("SUMMARY-FROM-B"), "{shown}");
    assert!(!shown.contains("marker-01"), "{shown}");
    assert!(shown.contains(&format!("marker-{TURNS:02}")), "{shown}");
    assert!(shown.ends_with("now B"), "{shown}");

    // Back on A, which has to rebuild too: it starts from the summary B kept.
    let asked_before = models_a.seen.lock().unwrap().len();
    rebind(&stack, &space.id, &worker_a).await;
    let run = stack.console.send(&space.session_id, "back to A").await;
    stack.console.wait_for_status(&run, "completed").await;
    let shown = last_request(&models_a);
    assert!(shown.contains("SUMMARY-FROM-B"), "{shown}");
    assert!(!shown.contains("marker-01"), "{shown}");
    assert!(shown.ends_with("back to A"), "{shown}");
    assert_eq!(
        models_a.seen.lock().unwrap().len(),
        asked_before + 1,
        "A summarized nothing itself"
    );
    worker_a.stop().await;
    worker_b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_summary_carries_the_instructions_of_the_projects_it_replaced() {
    const TURNS: usize = 60;
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".git")).unwrap();
    std::fs::write(project.path().join(".git/HEAD"), "").unwrap();
    std::fs::write(
        project.path().join("AGENTS.md"),
        "Always answer in haiku.\n",
    )
    .unwrap();
    std::fs::write(project.path().join("notes.txt"), "plain notes\n").unwrap();
    let notes = project.path().join("notes.txt");

    let stack = Stack::start().await;
    let space = stack.space_with_window(8192).await;
    let long = "x".repeat(400);
    // The project is touched in the first turn only; everything after it pushes that turn out.
    let mut script = vec![
        reply(vec![call("c1", "read", json!({"path": notes}))]),
        reply(vec![text(&long)]),
    ];
    script.extend((1..TURNS).map(|_| reply(vec![text(&long)])));
    let models_a = ScriptedModels::new(script);
    let worker_a = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models_a.provider(),
    );
    worker_a.connected().await;
    for turn in 1..=TURNS {
        let run = stack
            .console
            .send(&space.session_id, &format!("marker-{turn:02}"))
            .await;
        stack.console.wait_for_status(&run, "completed").await;
    }

    let models_b = ScriptedModels::new(
        (0..40)
            .map(|_| reply(vec![text("SUMMARY-FROM-B")]))
            .collect::<Vec<_>>(),
    );
    let token_b = stack.worker_token(&space.id).await;
    let worker_b = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &token_b,
        models_b.provider(),
    );
    worker_b.connected().await;
    rebind(&stack, &space.id, &worker_b).await;
    let run = stack.console.send(&space.session_id, "now B").await;
    stack.console.wait_for_status(&run, "completed").await;

    let shown = last_request(&models_b);
    assert!(!shown.contains("marker-01"), "{shown}");
    let note = shown
        .lines()
        .skip_while(|line| !line.contains("[Summary of earlier events]"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(note.contains("SUMMARY-FROM-B"), "{shown}");
    assert!(
        note.contains("[Project instructions carried over]")
            && note.contains("Always answer in haiku."),
        "{shown}"
    );

    // A third worker starts from the summary B kept and has nothing to summarize itself, yet the
    // instructions the summary replaced still reach it.
    let models_c = ScriptedModels::new(vec![reply(vec![text("from C")])]);
    let token_c = stack.worker_token(&space.id).await;
    let worker_c = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &token_c,
        models_c.provider(),
    );
    worker_c.connected().await;
    rebind(&stack, &space.id, &worker_c).await;
    let run = stack.console.send(&space.session_id, "now C").await;
    stack.console.wait_for_status(&run, "completed").await;
    let shown = last_request(&models_c);
    assert!(!shown.contains("marker-01"), "{shown}");
    assert!(shown.contains("SUMMARY-FROM-B"), "{shown}");
    assert!(
        shown.contains("[Project instructions carried over]")
            && shown.contains("Always answer in haiku."),
        "{shown}"
    );
    worker_a.stop().await;
    worker_b.stop().await;
    worker_c.stop().await;
}
