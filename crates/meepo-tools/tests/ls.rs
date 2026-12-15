//! The `ls` tool.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use serde_json::json;
use support::Fixture;

#[tokio::test]
async fn entries_are_sorted_ignoring_case_with_directories_marked() {
    let fx = Fixture::new();
    fx.write_file("banana.txt", "");
    fx.write_file("Apple.txt", "");
    fx.write_file(".hidden", "");
    fx.write_file("cherry/x", "");
    let out = fx.call("ls", json!({})).await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(out.text, ".hidden\nApple.txt\nbanana.txt\ncherry/");
}

#[tokio::test]
async fn a_symlink_to_a_directory_is_marked_and_a_dangling_one_is_left_out() {
    let fx = Fixture::new();
    fx.write_file("real/x", "");
    std::os::unix::fs::symlink(fx.root().join("real"), fx.root().join("link")).unwrap();
    std::os::unix::fs::symlink(fx.root().join("gone"), fx.root().join("dangling")).unwrap();
    let out = fx.call("ls", json!({})).await;
    assert_eq!(out.text, "link/\nreal/");
}

#[tokio::test]
async fn an_empty_directory_says_so() {
    let fx = Fixture::new();
    std::fs::create_dir(fx.root().join("e")).unwrap();
    let out = fx.call("ls", json!({"path": "e"})).await;
    assert_eq!(out.text, "(empty directory)");
}

#[tokio::test]
async fn the_entry_limit_cuts_and_says_how_to_get_more() {
    let fx = Fixture::new();
    for n in 0..4 {
        fx.write_file(&format!("f{n}"), "");
    }
    let out = fx.call("ls", json!({"limit": 2})).await;
    assert_eq!(
        out.text,
        "f0\nf1\n\n[2 entries limit reached. Use limit=4 for more]"
    );
}

#[tokio::test]
async fn bad_paths_are_errors() {
    let fx = Fixture::new();
    fx.write_file("f", "");
    let missing = fx.call("ls", json!({"path": "nope"})).await;
    assert!(missing.is_error);
    assert!(missing.text.starts_with("Path not found: "));
    let file = fx.call("ls", json!({"path": "f"})).await;
    assert!(file.is_error);
    assert!(file.text.starts_with("Not a directory: "));
}
