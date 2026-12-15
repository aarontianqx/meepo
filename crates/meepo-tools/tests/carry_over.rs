//! What the instruction ledger adds to a compaction note, and the active-project note.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use meepo_agent::{CarryOver, Message};
use meepo_tools::InstructionLimits;
use serde_json::json;
use support::Fixture;

fn two_projects(fx: &Fixture) {
    for (name, rules) in [("a", "rules of a"), ("b", "rules of b")] {
        fx.write_file(&format!("{name}/.git/HEAD"), "");
        fx.write_file(&format!("{name}/AGENTS.md"), &format!("{rules}\n"));
        fx.write_file(
            &format!("{name}/sub/AGENTS.md"),
            &format!("{rules} (sub)\n"),
        );
        fx.write_file(&format!("{name}/sub/f.txt"), "x\n");
    }
}

async fn touch(fx: &Fixture, project: &str) -> String {
    fx.call("read", json!({"path": format!("{project}/sub/f.txt")}))
        .await
        .text
}

#[tokio::test]
async fn the_active_project_is_announced_when_it_changes() {
    let fx = Fixture::new();
    two_projects(&fx);
    assert_eq!(fx.ledger.active_project_note(), None);

    touch(&fx, "a").await;
    let note = fx.ledger.active_project_note().unwrap();
    assert_eq!(
        note,
        format!(
            "<active-project root=\"{}\"/>",
            fx.root().join("a").display()
        )
    );
    assert_eq!(fx.ledger.active_project_note(), None, "not repeated");

    touch(&fx, "b").await;
    assert!(fx.ledger.active_project_note().unwrap().contains("/b\""));

    // A compaction may have dropped the announcement.
    fx.ledger.carry_over(&[]);
    assert!(fx.ledger.active_project_note().is_some());
}

#[tokio::test]
async fn carrying_over_lists_roots_first_and_the_most_recent_project_first() {
    let fx = Fixture::new();
    two_projects(&fx);
    touch(&fx, "a").await;
    touch(&fx, "b").await;

    let carried = fx.ledger.carry_over(&[]).unwrap();
    assert!(carried.starts_with(
        "[Project instructions carried over]\nProjects worked in, most recent first: "
    ));
    let b = fx.root().join("b").display().to_string();
    let a = fx.root().join("a").display().to_string();
    assert!(carried.contains(&format!("{b}, {a}\n\n")), "{carried}");
    let order: Vec<usize> = [
        "rules of b\n",
        "rules of a\n",
        "rules of b (sub)",
        "rules of a (sub)",
    ]
    .iter()
    .map(|rules| {
        carried
            .find(rules)
            .unwrap_or_else(|| panic!("{rules} in {carried}"))
    })
    .collect();
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");
}

#[tokio::test]
async fn files_are_re_read_from_disk() {
    let fx = Fixture::new();
    two_projects(&fx);
    touch(&fx, "a").await;
    fx.write_file("a/AGENTS.md", "rules of a, revised\n");
    let carried = fx.ledger.carry_over(&[]).unwrap();
    assert!(carried.contains("rules of a, revised"));
    assert!(!carried.contains("rules of a\n"));
    // A file that is gone is skipped silently.
    std::fs::remove_file(fx.root().join("a/sub/AGENTS.md")).unwrap();
    fx.write_file("a/AGENTS.md", "rules of a\n");
    let carried = fx.ledger.carry_over(&[]).unwrap();
    assert!(!carried.contains("(sub)"));
}

#[tokio::test]
async fn a_file_the_retained_tail_still_holds_is_not_repeated() {
    let fx = Fixture::new();
    two_projects(&fx);
    let result = touch(&fx, "a").await;
    let tail = [Message::ToolResult {
        call: "c".into(),
        parts: vec![meepo_agent::Part::Text { text: result }],
        is_error: false,
    }];
    // Both of a's files are in the tail unchanged: nothing to carry.
    assert_eq!(fx.ledger.carry_over(&tail), None);
    // Nor are they sent again when touched.
    assert!(!touch(&fx, "a").await.contains("[Project instructions: "));
}

#[tokio::test]
async fn the_total_limit_stops_the_section() {
    let fx = Fixture::with_limits(InstructionLimits::new(1024, 1500).unwrap());
    for name in ["a", "b"] {
        fx.write_file(&format!("{name}/.git/HEAD"), "");
        fx.write_file(
            &format!("{name}/AGENTS.md"),
            &format!("{name}{}\n", "r".repeat(900)),
        );
        fx.write_file(&format!("{name}/f.txt"), "x\n");
    }
    fx.call("read", json!({"path": "a/f.txt"})).await;
    fx.call("read", json!({"path": "b/f.txt"})).await;
    let carried = fx.ledger.carry_over(&[]).unwrap();
    assert!(carried.contains("b"), "the most recent project comes first");
    assert_eq!(
        carried.matches("[Project instructions: ").count(),
        1,
        "{carried}"
    );

    // What did not fit is sent again on its next touch; what was carried is not.
    let a = fx.call("read", json!({"path": "a/f.txt"})).await.text;
    assert_eq!(a.matches("[Project instructions: ").count(), 1, "{a}");
    let b = fx.call("read", json!({"path": "b/f.txt"})).await.text;
    assert_eq!(b.matches("[Project instructions: ").count(), 0, "{b}");
}

#[tokio::test]
async fn a_carried_section_is_recognized_when_the_conversation_is_restored() {
    let fx = Fixture::new();
    two_projects(&fx);
    touch(&fx, "a").await;
    let carried = fx.ledger.carry_over(&[]).unwrap();
    let note = Message::user_text(&format!("<system_note>summary\n\n{carried}</system_note>"));

    fx.ledger.restore(&[note]);
    assert!(!touch(&fx, "a").await.contains("[Project instructions: "));
    assert!(fx.ledger.active_project_note().unwrap().contains("/a\""));
}

#[test]
fn limits_are_validated() {
    assert!(InstructionLimits::new(1024, 1024).is_ok());
    assert!(InstructionLimits::new(1023, 4096).is_err());
    assert!(InstructionLimits::new(2048, 1024).is_err());
    assert_eq!(InstructionLimits::default().sizes(), (16 * 1024, 32 * 1024));
}
