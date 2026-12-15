//! Project instructions (`AGENTS.md`) found when a tool first touches a project.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use meepo_agent::{Message, Part};
use serde_json::json;
use support::Fixture;

/// A project at `proj/` with a root file and one for `proj/sub/`.
fn project(fx: &Fixture) {
    fx.write_file("proj/.git/HEAD", "");
    fx.write_file("proj/AGENTS.md", "root rules\n");
    fx.write_file("proj/sub/AGENTS.md", "sub rules\n");
    fx.write_file("proj/sub/file.txt", "content\n");
    fx.write_file("proj/other/file.txt", "other\n");
}

fn marker_count(text: &str) -> usize {
    text.matches("[Project instructions: ").count()
}

#[tokio::test]
async fn a_read_appends_the_chain_from_the_project_root_down() {
    let fx = Fixture::new();
    project(&fx);
    let out = fx.call("read", json!({"path": "proj/sub/file.txt"})).await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.starts_with("content\n"));
    let root = out.text.find("root rules").unwrap();
    let sub = out.text.find("sub rules").unwrap();
    assert!(root < sub);
    assert_eq!(marker_count(&out.text), 2);
    let project_dir = fx.root().join("proj");
    assert!(
        out.text
            .contains(&format!("(project {}, sha256:", project_dir.display()))
    );
    assert!(out.text.contains(&format!(
        "applies to files under {}]",
        project_dir.join("sub").display()
    )));
}

#[tokio::test]
async fn a_file_is_sent_once_per_conversation() {
    let fx = Fixture::new();
    project(&fx);
    fx.call("read", json!({"path": "proj/sub/file.txt"})).await;
    let again = fx.call("read", json!({"path": "proj/sub/file.txt"})).await;
    assert_eq!(marker_count(&again.text), 0);
    let sibling = fx
        .call("read", json!({"path": "proj/other/file.txt"}))
        .await;
    assert_eq!(
        marker_count(&sibling.text),
        0,
        "root already sent, no file in other/"
    );
}

#[tokio::test]
async fn a_changed_file_is_sent_again() {
    let fx = Fixture::new();
    project(&fx);
    fx.call("read", json!({"path": "proj/sub/file.txt"})).await;
    fx.write_file("proj/AGENTS.md", "new root rules\n");
    let out = fx.call("read", json!({"path": "proj/sub/file.txt"})).await;
    assert_eq!(marker_count(&out.text), 1);
    assert!(out.text.contains("new root rules"));
    assert!(!out.text.contains("sub rules"));
}

#[tokio::test]
async fn the_ledger_is_rebuilt_from_the_conversation() {
    let fx = Fixture::new();
    project(&fx);
    let first = fx.call("read", json!({"path": "proj/sub/file.txt"})).await;

    // A cold start with an empty conversation sends everything again.
    fx.ledger.restore(&[]);
    let cold = fx.call("read", json!({"path": "proj/sub/file.txt"})).await;
    assert_eq!(marker_count(&cold.text), 2);

    // A conversation that still holds the result keeps it quiet.
    fx.ledger.restore(&[Message::ToolResult {
        call: "c".into(),
        parts: vec![Part::Text { text: first.text }],
        is_error: false,
    }]);
    let warm = fx.call("read", json!({"path": "proj/sub/file.txt"})).await;
    assert_eq!(marker_count(&warm.text), 0);
}

#[tokio::test]
async fn every_path_taking_tool_discovers_instructions() {
    for (tool, args) in [
        ("write", json!({"path": "proj/sub/new.txt", "content": "x"})),
        ("ls", json!({"path": "proj/sub"})),
        ("find", json!({"pattern": "*.txt", "path": "proj/sub"})),
        ("grep", json!({"pattern": "content", "path": "proj/sub"})),
        ("bash", json!({"command": "cat ./proj/sub/file.txt"})),
        ("bash", json!({"command": "cd ./proj/sub && ls"})),
    ] {
        let fx = Fixture::new();
        project(&fx);
        let out = fx.call(tool, args.clone()).await;
        assert!(!out.is_error, "{tool} {args}: {}", out.text);
        assert_eq!(marker_count(&out.text), 2, "{tool} {args}: {}", out.text);
    }
}

#[tokio::test]
async fn edit_discovers_instructions_too() {
    let fx = Fixture::new();
    project(&fx);
    let out = fx
        .call(
            "edit",
            json!({"path": "proj/sub/file.txt", "edits": [{"oldText": "content", "newText": "changed"}]}),
        )
        .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(marker_count(&out.text), 2);
}

#[tokio::test]
async fn without_a_git_directory_the_task_directory_is_the_root() {
    let fx = Fixture::new();
    fx.write_file("AGENTS.md", "task rules\n");
    fx.write_file("a/AGENTS.md", "a rules\n");
    fx.write_file("a/f.txt", "x\n");
    let out = fx.call("read", json!({"path": "a/f.txt"})).await;
    assert_eq!(marker_count(&out.text), 2);
    assert!(out.text.find("task rules").unwrap() < out.text.find("a rules").unwrap());
}

#[tokio::test]
async fn nothing_above_the_project_root_is_read() {
    let fx = Fixture::new();
    fx.write_file("AGENTS.md", "outer rules\n");
    project(&fx);
    let out = fx.call("read", json!({"path": "proj/sub/file.txt"})).await;
    assert!(!out.text.contains("outer rules"));
}

#[tokio::test]
async fn files_outside_the_task_directory_need_a_git_root() {
    let fx = Fixture::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let base = elsewhere.path().canonicalize().unwrap();
    std::fs::write(base.join("AGENTS.md"), "foreign rules\n").unwrap();
    std::fs::write(base.join("f.txt"), "x\n").unwrap();
    let plain = fx
        .call(
            "read",
            json!({"path": base.join("f.txt").to_str().unwrap()}),
        )
        .await;
    assert_eq!(marker_count(&plain.text), 0);

    std::fs::create_dir(base.join(".git")).unwrap();
    let repo = fx
        .call(
            "read",
            json!({"path": base.join("f.txt").to_str().unwrap()}),
        )
        .await;
    assert_eq!(marker_count(&repo.text), 1);
    assert!(repo.text.contains("foreign rules"));
}

#[tokio::test]
async fn a_path_that_does_not_exist_adds_nothing() {
    let fx = Fixture::new();
    project(&fx);
    let missing = fx.call("read", json!({"path": "proj/sub/nope.txt"})).await;
    assert!(missing.is_error);
    assert_eq!(marker_count(&missing.text), 0);
}

#[tokio::test]
async fn long_files_are_cut_and_big_results_leave_the_file_for_later() {
    let fx = Fixture::new();
    fx.write_file("proj/.git/HEAD", "");
    fx.write_file("proj/AGENTS.md", &"r".repeat(20 * 1024));
    fx.write_file(
        "proj/big.txt",
        &format!("{}\n", "b".repeat(50 * 1024 - 100)),
    );
    fx.write_file("proj/small.txt", "s\n");

    // 50 KiB of file plus a 16 KiB instruction file would pass 64 KiB.
    let big = fx.call("read", json!({"path": "proj/big.txt"})).await;
    assert_eq!(marker_count(&big.text), 0);

    let small = fx.call("read", json!({"path": "proj/small.txt"})).await;
    assert_eq!(marker_count(&small.text), 1);
    assert!(small.text.ends_with("AGENTS.md for the rest]"));
    assert!(small.text.contains("\n[truncated; read "));
    assert!(small.text.len() < 17 * 1024 + 512);
}
