//! The `edit` tool: argument repair, line endings, BOM and concurrent edits.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;

use serde_json::json;
use support::Fixture;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn one_edit_replaces_its_block() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "alpha\nbeta\ngamma\n");
    let out = fx
        .call(
            "edit",
            json!({"path": "a.txt", "edits": [{"oldText": "beta", "newText": "BETA"}]}),
        )
        .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(out.text, "Successfully replaced 1 block(s) in a.txt.");
    assert_eq!(fx.read_file("a.txt"), "alpha\nBETA\ngamma\n");
}

#[tokio::test]
async fn several_edits_are_matched_against_the_original() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "x y");
    let out = fx
        .call(
            "edit",
            json!({"path": "a.txt", "edits": [
                {"oldText": "x", "newText": "y"},
                {"oldText": "y", "newText": "z"},
            ]}),
        )
        .await;
    assert_eq!(out.text, "Successfully replaced 2 block(s) in a.txt.");
    assert_eq!(fx.read_file("a.txt"), "y z");
}

#[tokio::test]
async fn a_failed_edit_leaves_the_file_alone() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "one\ntwo\n");
    let out = fx
        .call(
            "edit",
            json!({"path": "a.txt", "edits": [
                {"oldText": "one", "newText": "1"},
                {"oldText": "three", "newText": "3"},
            ]}),
        )
        .await;
    assert!(out.is_error);
    assert!(out.text.starts_with("Could not find edits[1] in a.txt."));
    assert_eq!(fx.read_file("a.txt"), "one\ntwo\n");
}

#[tokio::test]
async fn a_missing_file_names_the_error_code() {
    let fx = Fixture::new();
    let out = fx
        .call(
            "edit",
            json!({"path": "none.txt", "edits": [{"oldText": "a", "newText": "b"}]}),
        )
        .await;
    assert!(out.is_error);
    assert_eq!(
        out.text,
        "Could not edit file: none.txt. Error code: ENOENT."
    );
}

#[tokio::test]
async fn no_edits_is_invalid() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "a");
    let out = fx.call("edit", json!({"path": "a.txt", "edits": []})).await;
    assert_eq!(
        out.text,
        "Edit tool input is invalid. edits must contain at least one replacement."
    );
}

#[tokio::test]
async fn edits_sent_as_a_json_string_are_understood() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "a b");
    let edits = json!([{"oldText": "a", "newText": "A"}]).to_string();
    let out = fx
        .call("edit", json!({"path": "a.txt", "edits": edits}))
        .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(fx.read_file("a.txt"), "A b");
}

#[tokio::test]
async fn a_single_edit_object_is_understood() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "a b");
    let out = fx
        .call(
            "edit",
            json!({"path": "a.txt", "edits": {"oldText": "b", "newText": "B"}}),
        )
        .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(fx.read_file("a.txt"), "a B");
}

#[tokio::test]
async fn a_model_can_supply_one_top_level_replacement() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "a b");
    let out = fx
        .call(
            "edit",
            json!({"path": "a.txt", "oldText": "a", "newText": "A"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(fx.read_file("a.txt"), "A b");
}

#[tokio::test]
async fn crlf_line_endings_survive() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "one\r\ntwo\r\nthree\r\n");
    let out = fx
        .call(
            "edit",
            json!({"path": "a.txt", "edits": [{"oldText": "two", "newText": "2a\n2b"}]}),
        )
        .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(fx.read_file("a.txt"), "one\r\n2a\r\n2b\r\nthree\r\n");
}

#[tokio::test]
async fn a_byte_order_mark_is_kept() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "\u{FEFF}first\nsecond\n");
    let out = fx
        .call(
            "edit",
            json!({"path": "a.txt", "edits": [{"oldText": "first", "newText": "1st"}]}),
        )
        .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(fx.read_file("a.txt"), "\u{FEFF}1st\nsecond\n");
}

#[tokio::test]
async fn concurrent_edits_of_one_file_all_land() {
    let fx = Arc::new(Fixture::new());
    let markers = 24;
    fx.write_file(
        "a.txt",
        &(0..markers)
            .map(|n| format!("slot-{n:02}\n"))
            .collect::<String>(),
    );
    let tool = fx.tool("edit");
    let mut tasks = Vec::new();
    for n in 0..markers {
        let tool = tool.clone();
        tasks.push(tokio::spawn(async move {
            tool.call(
                "c",
                json!({"path": "a.txt", "edits": [{"oldText": format!("slot-{n:02}"), "newText": format!("done-{n:02}")}]}),
                CancellationToken::new(),
            )
            .await
        }));
    }
    for task in tasks {
        assert!(!task.await.unwrap().is_error);
    }
    let expected: String = (0..markers).map(|n| format!("done-{n:02}\n")).collect();
    assert_eq!(fx.read_file("a.txt"), expected);
}
