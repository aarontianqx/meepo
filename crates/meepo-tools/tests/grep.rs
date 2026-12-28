//! The `grep` tool.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use serde_json::json;
use support::Fixture;

#[tokio::test]
async fn matches_are_listed_with_relative_paths_in_sorted_order() {
    let fx = Fixture::new();
    fx.write_file("b.txt", "nothing\nfoo two\n");
    fx.write_file("a.txt", "foo one\n");
    fx.write_file("sub/c.txt", "x\nfoo three\n");
    let out = fx.call("grep", json!({"pattern": "foo"})).await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(
        out.text,
        "a.txt:1: foo one\nb.txt:2: foo two\nsub/c.txt:2: foo three"
    );
}

#[tokio::test]
async fn no_match_says_so() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "hello\n");
    let out = fx.call("grep", json!({"pattern": "zzz"})).await;
    assert!(!out.is_error);
    assert_eq!(out.text, "No matches found");
}

#[tokio::test]
async fn case_and_literal_options_apply() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "Hello\nabc\na.c\n");
    let plain = fx.call("grep", json!({"pattern": "hello"})).await;
    assert_eq!(plain.text, "No matches found");
    let folded = fx
        .call("grep", json!({"pattern": "hello", "ignoreCase": true}))
        .await;
    assert_eq!(folded.text, "a.txt:1: Hello");
    let regex = fx.call("grep", json!({"pattern": "a.c"})).await;
    assert_eq!(regex.text, "a.txt:2: abc\na.txt:3: a.c");
    let literal = fx
        .call("grep", json!({"pattern": "a.c", "literal": true}))
        .await;
    assert_eq!(literal.text, "a.txt:3: a.c");
}

#[tokio::test]
async fn context_lines_use_a_dash() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "one\ntwo\nthree\nfour\nfive\n");
    let out = fx
        .call("grep", json!({"pattern": "three", "context": 1}))
        .await;
    assert_eq!(out.text, "a.txt-2- two\na.txt:3: three\na.txt-4- four");
}

#[tokio::test]
async fn the_match_limit_cuts_and_says_how_to_get_more() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "m1\nm2\nm3\n");
    let cut = fx.call("grep", json!({"pattern": "m", "limit": 2})).await;
    assert_eq!(
        cut.text,
        "a.txt:1: m1\na.txt:2: m2\n\n[2 matches limit reached. Use limit=4 for more, or refine pattern]"
    );
    let exact = fx.call("grep", json!({"pattern": "m", "limit": 3})).await;
    assert_eq!(exact.text, "a.txt:1: m1\na.txt:2: m2\na.txt:3: m3");
}

#[tokio::test]
async fn context_after_the_last_allowed_match_is_still_shown() {
    let fx = Fixture::new();
    fx.write_file("a.txt", "m1\nafter\nm2\n");
    let out = fx
        .call("grep", json!({"pattern": "m", "limit": 1, "context": 1}))
        .await;
    assert!(
        out.text
            .starts_with("a.txt:1: m1\na.txt-2- after\n\n[1 matches limit reached")
    );
}

#[tokio::test]
async fn a_glob_filters_files() {
    let fx = Fixture::new();
    fx.write_file("a.rs", "needle\n");
    fx.write_file("deep/b.rs", "needle\n");
    fx.write_file("c.txt", "needle\n");
    let names = fx
        .call("grep", json!({"pattern": "needle", "glob": "*.rs"}))
        .await;
    assert_eq!(names.text, "a.rs:1: needle\ndeep/b.rs:1: needle");
    let rooted = fx
        .call("grep", json!({"pattern": "needle", "glob": "./deep/*.rs"}))
        .await;
    assert_eq!(rooted.text, "deep/b.rs:1: needle");
}

#[tokio::test]
async fn hidden_files_are_searched_but_ignored_and_git_files_are_not() {
    let fx = Fixture::new();
    fx.write_file(".hidden.txt", "needle\n");
    fx.write_file("ignored.txt", "needle\n");
    fx.write_file(".gitignore", "ignored.txt\n");
    fx.write_file(".git/config", "needle\n");
    fx.write_file("kept.txt", "needle\n");
    let out = fx.call("grep", json!({"pattern": "needle"})).await;
    assert_eq!(out.text, ".hidden.txt:1: needle\nkept.txt:1: needle");
}

#[tokio::test]
async fn a_single_file_is_labelled_by_its_name() {
    let fx = Fixture::new();
    fx.write_file("dir/a.txt", "hit\n");
    let out = fx
        .call("grep", json!({"pattern": "hit", "path": "dir/a.txt"}))
        .await;
    assert_eq!(out.text, "a.txt:1: hit");
}

#[tokio::test]
async fn long_lines_are_cut_and_the_notice_says_so() {
    let fx = Fixture::new();
    fx.write_file("a.txt", &format!("{}\n", "y".repeat(800)));
    let out = fx.call("grep", json!({"pattern": "y"})).await;
    assert!(
        out.text
            .starts_with(&format!("a.txt:1: {}... [truncated]", "y".repeat(500)))
    );
    assert!(
        out.text
            .ends_with("[Some lines truncated to 500 chars. Use read tool to see full lines]")
    );
}

#[tokio::test]
async fn binary_files_are_not_searched_past_their_first_nul() {
    let fx = Fixture::new();
    std::fs::write(fx.root().join("bin.dat"), b"\0needle\n").unwrap();
    let out = fx.call("grep", json!({"pattern": "needle"})).await;
    assert_eq!(out.text, "No matches found");
}

#[tokio::test]
async fn a_missing_path_and_a_bad_pattern_are_errors() {
    let fx = Fixture::new();
    let missing = fx
        .call("grep", json!({"pattern": "x", "path": "nope"}))
        .await;
    assert!(missing.is_error);
    assert_eq!(
        missing.text,
        format!("Path not found: {}", fx.root().join("nope").display())
    );
    let bad = fx.call("grep", json!({"pattern": "("})).await;
    assert!(bad.is_error);
    assert!(bad.text.contains("regex parse error"), "{}", bad.text);
}

#[tokio::test]
async fn a_late_match_is_visible_on_a_long_multibyte_line() {
    let fx = Fixture::new();
    fx.write_file(
        "log.jsonl",
        &format!("{}needle{}\n", "数".repeat(950), "🔭".repeat(800)),
    );
    let out = fx.call("grep", json!({"pattern":"needle"})).await;
    assert!(out.text.starts_with("log.jsonl:1: … "));
    assert!(out.text.contains("needle"));
    assert!(out.text.contains("truncated"));
}
