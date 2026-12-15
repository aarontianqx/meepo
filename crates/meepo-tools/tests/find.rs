//! The `find` tool.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use serde_json::json;
use support::Fixture;

#[tokio::test]
async fn a_name_pattern_matches_at_any_depth() {
    let fx = Fixture::new();
    fx.write_file("a.rs", "");
    fx.write_file("src/b.rs", "");
    fx.write_file("src/deep/c.rs", "");
    fx.write_file("src/d.txt", "");
    let out = fx.call("find", json!({"pattern": "*.rs"})).await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(out.text, "a.rs\nsrc/b.rs\nsrc/deep/c.rs");
}

#[tokio::test]
async fn a_path_pattern_is_relative_to_the_search_directory() {
    let fx = Fixture::new();
    fx.write_file("src/a.rs", "");
    fx.write_file("src/deep/b.rs", "");
    fx.write_file("other/c.rs", "");
    let out = fx.call("find", json!({"pattern": "src/**/*.rs"})).await;
    assert_eq!(out.text, "src/a.rs\nsrc/deep/b.rs");
    let nested = fx
        .call("find", json!({"pattern": "deep/*.rs", "path": "src"}))
        .await;
    assert_eq!(nested.text, "deep/b.rs");
}

#[tokio::test]
async fn directories_are_listed_with_a_slash() {
    let fx = Fixture::new();
    fx.write_file("lib/x.txt", "");
    let out = fx.call("find", json!({"pattern": "lib"})).await;
    assert_eq!(out.text, "lib/");
}

#[tokio::test]
async fn a_lowercase_pattern_ignores_case_and_an_uppercase_one_does_not() {
    let fx = Fixture::new();
    fx.write_file("README.MD", "");
    let lower = fx.call("find", json!({"pattern": "*.md"})).await;
    assert_eq!(lower.text, "README.MD");
    let upper = fx
        .call("find", json!({"pattern": "*.md".to_uppercase()}))
        .await;
    assert_eq!(upper.text, "README.MD");
    let mixed = fx.call("find", json!({"pattern": "Readme.*"})).await;
    assert_eq!(mixed.text, "No files found matching pattern");
}

#[tokio::test]
async fn ignored_files_and_the_git_directory_are_skipped_but_hidden_files_are_not() {
    let fx = Fixture::new();
    fx.write_file(".gitignore", "build/\n");
    fx.write_file("build/out.txt", "");
    fx.write_file(".git/HEAD", "");
    fx.write_file(".env.txt", "");
    fx.write_file("keep.txt", "");
    let out = fx.call("find", json!({"pattern": "*.txt"})).await;
    assert_eq!(out.text, ".env.txt\nkeep.txt");
}

#[tokio::test]
async fn the_result_limit_cuts_and_says_how_to_get_more() {
    let fx = Fixture::new();
    for n in 0..5 {
        fx.write_file(&format!("f{n}.txt"), "");
    }
    let out = fx
        .call("find", json!({"pattern": "*.txt", "limit": 3}))
        .await;
    assert_eq!(
        out.text,
        "f0.txt\nf1.txt\nf2.txt\n\n[3 results limit reached. Use limit=6 for more, or refine pattern]"
    );
}

#[tokio::test]
async fn nothing_found_and_bad_paths_are_reported() {
    let fx = Fixture::new();
    let none = fx.call("find", json!({"pattern": "*.zzz"})).await;
    assert_eq!(none.text, "No files found matching pattern");
    let missing = fx
        .call("find", json!({"pattern": "*", "path": "nope"}))
        .await;
    assert!(missing.is_error);
    assert!(missing.text.starts_with("Path not found: "));
    fx.write_file("f.txt", "");
    let file = fx
        .call("find", json!({"pattern": "*", "path": "f.txt"}))
        .await;
    assert!(file.text.starts_with("Not a directory: "));
}
