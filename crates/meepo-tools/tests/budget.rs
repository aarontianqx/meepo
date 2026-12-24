//! The output budget guard around any tool.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use meepo_tools::Budgeted;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct Fixed {
    text: String,
    is_error: bool,
}

#[async_trait]
impl Tool for Fixed {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "fixed".to_owned(),
            description: String::new(),
            parameters: json!({"type": "object"}),
        }
    }

    async fn call(&self, _: &str, _: Value, _: CancellationToken) -> ToolOutput {
        ToolOutput {
            public_bytes: None,
            text: self.text.clone(),
            is_error: self.is_error,
            images: vec![],
        }
    }
}

async fn guarded(text: String, is_error: bool) -> (tempfile::TempDir, ToolOutput) {
    let dir = tempfile::tempdir().unwrap();
    let tool = Budgeted::new(Arc::new(Fixed { text, is_error }), dir.path());
    let out = tool.call("c", json!({}), CancellationToken::new()).await;
    (dir, out)
}

#[tokio::test]
async fn a_result_at_the_limit_passes_intact() {
    let text = "a".repeat(64 * 1024);
    let (dir, out) = guarded(text.clone(), false).await;
    assert_eq!(out.text, text);
    assert!(!dir.path().join(".tool-output").exists());
}

#[tokio::test]
async fn a_larger_result_is_saved_and_previewed() {
    let text = format!("HEAD{}TAIL", "m".repeat(100_000));
    let (dir, out) = guarded(text.clone(), false).await;
    assert!(!out.is_error);
    assert!(out.text.contains("HEAD") && out.text.contains("TAIL"));
    assert!(out.text.len() < 9_000, "{}", out.text.len());
    assert!(out.text.contains("bytes omitted"));

    let entries: Vec<_> = std::fs::read_dir(dir.path().join(".tool-output"))
        .unwrap()
        .collect();
    assert_eq!(entries.len(), 1);
    let path = entries[0].as_ref().unwrap().path();
    assert!(out.text.contains(path.to_str().unwrap()));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(saved["text"], text);
    assert_eq!(saved["isError"], false);
}

#[tokio::test]
async fn an_oversized_error_keeps_being_an_error() {
    let (_dir, out) = guarded("e".repeat(70_000), true).await;
    assert!(out.is_error);
    assert!(out.text.contains("Full result: "));
}

#[tokio::test]
async fn the_preview_never_splits_a_character() {
    let (_dir, out) = guarded("é".repeat(60_000), false).await;
    assert!(out.text.contains("bytes omitted"));
}

#[tokio::test]
async fn a_result_that_cannot_be_saved_is_still_cut() {
    let dir = tempfile::tempdir().unwrap();
    // A file where the artifact directory should be.
    std::fs::write(dir.path().join(".tool-output"), "x").unwrap();
    let tool = Budgeted::new(
        Arc::new(Fixed {
            text: "z".repeat(70_000),
            is_error: false,
        }),
        dir.path(),
    );
    let out = tool.call("c", json!({}), CancellationToken::new()).await;
    assert!(out.text.contains("could not be saved"));
    assert!(out.text.len() < 9_000);
}
