//! The `write` tool.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use serde_json::json;
use support::Fixture;

#[tokio::test]
async fn a_new_file_is_created_with_its_parent_directories() {
    let fx = Fixture::new();
    let out = fx
        .call("write", json!({"path": "a/b/c.txt", "content": "hello"}))
        .await;
    assert!(!out.is_error);
    assert_eq!(out.text, "Successfully wrote to a/b/c.txt");
    assert_eq!(fx.read_file("a/b/c.txt"), "hello");
}

#[tokio::test]
async fn an_existing_file_is_overwritten() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "old old old");
    fx.call("write", json!({"path": "a.txt", "content": "new"}))
        .await;
    assert_eq!(fx.read_file("a.txt"), "new");
}

#[tokio::test]
async fn an_absolute_path_is_used_as_it_is() {
    let fx = Fixture::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("x.txt");
    let out = fx
        .call(
            "write",
            json!({"path": target.to_str().unwrap(), "content": "z"}),
        )
        .await;
    assert!(!out.is_error);
    assert_eq!(std::fs::read_to_string(target).unwrap(), "z");
}

#[tokio::test]
async fn writing_where_a_file_is_the_parent_fails() {
    let fx = Fixture::new();
    fx.write_file("f", "x");
    let out = fx
        .call("write", json!({"path": "f/inner.txt", "content": "z"}))
        .await;
    assert!(out.is_error);
}
