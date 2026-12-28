use super::*;
use crate::{InstructionLedger, Workspace};
use meepo_agent::Tool;
use serde_json::{Value, json};
use std::collections::HashMap;
type Tools = HashMap<String, Arc<dyn Tool>>;
fn scope() -> Scope {
    Scope {
        manager: Manager::new(Limits {
            output_bytes: 16,
            page_bytes: 6,
            foreground_seconds: 1,
            per_session: 1,
            ..Default::default()
        }),
        space: "space".into(),
        session: Some("session".into()),
        generation: 0,
        run: "first".into(),
        pending: None,
        allow_notify: true,
    }
}
fn tools(scope: &Scope, root: &Path) -> Tools {
    let mut set = Tools::new();
    scope.install(
        &mut set,
        Workspace::new(root.into()),
        vec![],
        InstructionLedger::new(Default::default()),
    );
    set
}
async fn launch(set: &Tools, args: Value) -> String {
    let result = set["bash"]
        .call("call", args, CancellationToken::new())
        .await;
    assert!(!result.is_error, "{}", result.text);
    serde_json::from_str::<Value>(&result.text).unwrap()["processId"]
        .as_str()
        .unwrap()
        .to_string()
}
#[tokio::test]
async fn bounded_output_has_absolute_offsets_and_a_terminal_read_consumes_the_notice() {
    let tmp = tempfile::tempdir().unwrap();
    let s = scope();
    let set = tools(&s, tmp.path());
    let id = launch(
        &set,
        json!({"command":"printf 0123456789abcdefghijkl; exit 7","background":true}),
    )
    .await;
    let result = set["process_output"]
        .call(
            "read",
            json!({"processId":id,"wait":true}),
            CancellationToken::new(),
        )
        .await;
    assert!(result.is_error);
    let (header, body) = result.text.split_once('\n').unwrap();
    let h: Value = serde_json::from_str(header).unwrap();
    assert_eq!(h["discardedBytes"], 6);
    assert_eq!(h["nextOffset"], 12);
    assert_eq!(h["exitCode"], 7);
    assert_eq!(body, "6789ab");
    assert_eq!(result.public_bytes, Some(header.len()));
    assert!(s.take_notices().is_empty());
    let more = set["process_output"]
        .call(
            "next",
            json!({"processId":id,"offset":12}),
            CancellationToken::new(),
        )
        .await;
    assert!(more.text.ends_with("cdefgh"));
    assert!(!tmp.path().join(".tool-output").exists());
}
#[tokio::test]
async fn promotion_does_not_restart_and_deadlines_survive_a_yield() {
    let tmp = tempfile::tempdir().unwrap();
    let s = scope();
    let set = tools(&s, tmp.path());
    let id = launch(
        &set,
        json!({"command":"echo once >> marker; sleep 8","timeout":1.5}),
    )
    .await;
    let job = s.manager.entries().get(&id).unwrap().clone();
    tokio::time::timeout(Duration::from_secs(2), job.done.cancelled())
        .await
        .unwrap();
    assert_eq!(job.lock().meta.status, Status::TimedOut);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("marker")).unwrap(),
        "once\n"
    );
    assert_eq!(s.take_notices().len(), 1);
    assert!(s.take_notices().is_empty());
}
#[tokio::test]
async fn ownership_and_capacity_survive_turns_and_stopping_kills_descendants() {
    let tmp = tempfile::tempdir().unwrap();
    let s = scope();
    let set = tools(&s, tmp.path());
    let id = launch(
        &set,
        json!({"command":"(sleep 0.5; touch leaked) & wait","background":true}),
    )
    .await;
    let other = Scope {
        generation: 1,
        ..s.clone()
    };
    let stop = json!({"processId":id});
    assert!(
        tools(&other, tmp.path())["process_stop"]
            .call("stop", stop.clone(), CancellationToken::new())
            .await
            .is_error
    );
    let next = Scope {
        run: "next".into(),
        ..s.clone()
    };
    let next_tools = tools(&next, tmp.path());
    assert!(
        next_tools["bash"]
            .call(
                "full",
                json!({"command":"touch leaked","background":true}),
                CancellationToken::new()
            )
            .await
            .is_error
    );
    s.manager.retire(|p| p.run_id == "next");
    let result = next_tools["process_stop"]
        .call("stop", stop, CancellationToken::new())
        .await;
    assert!(result.text.contains("stopped"));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!tmp.path().join("leaked").exists());
    assert!(s.take_notices().is_empty());
}

#[tokio::test]
async fn successful_shell_exit_does_not_abandon_redirected_descendants() {
    let tmp = tempfile::tempdir().unwrap();
    let s = scope();
    let set = tools(&s, tmp.path());
    let id = launch(
        &set,
        json!({"command":"(sleep 0.4; touch leaked) >/dev/null 2>&1 & echo ready","background":true}),
    ).await;
    let result = set["process_output"]
        .call(
            "read",
            json!({"processId":id,"wait":true}),
            CancellationToken::new(),
        )
        .await;
    assert!(result.text.contains("completed"));
    assert!(result.text.ends_with("ready\n"));
    tokio::time::sleep(Duration::from_millis(550)).await;
    assert!(!tmp.path().join("leaked").exists());
}
