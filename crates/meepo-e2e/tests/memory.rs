//! Space memory through the console API and the agent's tools, over real sockets.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use reqwest::Method;
use serde_json::{Value, json};
use support::models::{ScriptedModels, call, reply, text};
use support::{Stack, TestWorker};

fn entry(description: &str, content: &str, expected: u64) -> Value {
    json!({"description": description, "content": content, "keywords": ["retry"],
           "pinned": false, "expected_revision": expected})
}

mod console {
    use super::*;

    #[tokio::test]
    async fn entries_are_written_read_searched_and_deleted_by_members_only() {
        let stack = Stack::start().await;
        let alice = stack.console.as_user("alice");
        let space = stack
            .console
            .post("/api/spaces", json!({"ownerId":"alice","name": "team"}))
            .await;
        let id = space["id"].as_str().unwrap();
        let url = |tail: &str| format!("/api/memory{tail}spaceId={id}");

        let written = alice
            .put(
                &url("/payments/retry?"),
                entry("How retries work", "Retry twice, then 重试策略 applies.", 0),
            )
            .await;
        assert_eq!(written["revision"], 1);
        assert_eq!(
            written["updatedBy"],
            json!({"kind": "console", "userId": "alice"})
        );

        let read = alice.get(&url("/payments/retry?")).await;
        assert_eq!(read["content"], "Retry twice, then 重试策略 applies.");
        assert_eq!(read["nextOffset"], read["totalBytes"]);

        // Multi-character queries match CJK text without word segmentation.
        for query in ["重试策略", "重试", "RETRY"] {
            let hits = alice.get(&url(&format!("/search?q={query}&"))).await;
            assert_eq!(hits.as_array().unwrap().len(), 1, "{query}");
        }
        let hits = alice.get(&url("/search?q=twice&")).await;
        assert_eq!(hits[0]["matched_fields"], json!(["content"]));
        assert_eq!(hits[0]["snippets"].as_array().unwrap().len(), 1);

        let list = alice.get(&url("?prefix=payments&")).await;
        assert_eq!(list[0]["path"], "payments/retry");
        assert!(list[0].get("content").is_none());

        let bob = stack.console.as_user("bob");
        let (denied, _) = bob.attempt(Method::GET, &url("?"), Value::Null).await;
        assert_eq!(denied, 401);

        let (status, body) = alice
            .attempt(
                Method::DELETE,
                &url("/payments/retry?expected_revision=1&"),
                Value::Null,
            )
            .await;
        assert_eq!((status, &body["revision"]), (200, &json!(2)));
        let (gone, _) = alice
            .attempt(Method::GET, &url("/payments/retry?"), Value::Null)
            .await;
        assert_eq!(gone, 404);
    }

    #[tokio::test]
    async fn a_stale_revision_is_refused_with_the_current_one_and_tombstones_keep_counting() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let url = format!("/api/memory/ops/runbook?spaceId={}", space.id);
        let console = &stack.console;

        console.put(&url, entry("Runbook", "v1", 0)).await;
        let (status, body) = console
            .attempt(Method::PUT, &url, entry("Runbook", "stale", 0))
            .await;
        assert_eq!(status, 409);
        assert_eq!(body["error"]["code"], "revision_conflict");
        assert_eq!(body["error"]["currentRevision"], 1);

        let updated = console.put(&url, entry("Runbook", "v2", 1)).await;
        assert_eq!(updated["revision"], 2);
        // Omitting keywords and pinned keeps what is stored.
        let kept = console
            .put(
                &url,
                json!({"description": "Runbook", "content": "v3", "expected_revision": 2}),
            )
            .await;
        assert_eq!(kept["keywords"], json!(["retry"]));

        let delete = format!("{url}&expected_revision=3");
        console.attempt(Method::DELETE, &delete, Value::Null).await;
        // A delayed writer holding the pre-deletion revision cannot clobber the recreated entry.
        let (stale, _) = console
            .attempt(Method::PUT, &url, entry("Runbook", "late", 3))
            .await;
        assert_eq!(stale, 409);
        let recreated = console.put(&url, entry("Runbook", "again", 0)).await;
        assert_eq!(recreated["revision"], 5);
    }

    #[tokio::test]
    async fn invalid_input_is_rejected_with_its_code() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let at = |path: &str| format!("/api/memory/{path}?spaceId={}", space.id);
        let (status, body) = stack
            .console
            .attempt(Method::PUT, &at("Bad_Path"), entry("d", "c", 0))
            .await;
        assert_eq!(
            (status, &body["error"]["code"]),
            (400, &json!("invalid_path"))
        );
        let (status, body) = stack
            .console
            .attempt(
                Method::PUT,
                &at("ok/path"),
                entry("d", &"x".repeat(1_048_577), 0),
            )
            .await;
        assert_eq!(
            (status, &body["error"]["code"]),
            (400, &json!("content_too_large"))
        );
        let (status, body) = stack
            .console
            .attempt(
                Method::GET,
                &format!("/api/memory?prefix=Bad&spaceId={}", space.id),
                Value::Null,
            )
            .await;
        assert_eq!(
            (status, &body["error"]["code"]),
            (400, &json!("invalid_prefix"))
        );
    }

    #[tokio::test]
    async fn a_read_window_moves_on_character_boundaries() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let url = format!("/api/memory/notes/cjk?spaceId={}", space.id);
        stack.console.put(&url, entry("CJK", "重试策略", 0)).await;
        let first = stack.console.get(&format!("{url}&limit=4")).await;
        assert_eq!(first["content"], "重");
        assert_eq!(first["nextOffset"], 3);
        let tail = stack.console.get(&format!("{url}&tail=4")).await;
        assert_eq!(tail["content"], "略");
        let narrow = stack.console.get(&format!("{url}&tail=1")).await;
        assert_eq!(narrow["content"], "略");
        assert_eq!(narrow["offset"], 9);
        assert_eq!(narrow["nextOffset"], 12);
    }
}

mod agent {
    use super::*;

    #[tokio::test]
    async fn the_agent_writes_reads_and_a_new_session_has_no_implicit_map() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let models = ScriptedModels::new(vec![
            reply(vec![call(
                "c0",
                "memory_read",
                json!({"path": "ops/oncall"}),
            )]),
            reply(vec![call(
                "c1",
                "memory_write",
                json!({"path": "ops/oncall", "description": "Who is on call",
                       "content": "Alice this week", "keywords": ["pager"], "expected_revision": 0}),
            )]),
            reply(vec![call("c2", "memory_search", json!({"query": "alice"}))]),
            reply(vec![call(
                "read",
                "memory_read",
                json!({"path":"ops/oncall","limit":32768,"offset":0}),
            )]),
            reply(vec![call(
                "tail",
                "memory_read",
                json!({"path":"ops/oncall","tail":128}),
            )]),
            reply(vec![call(
                "too_long",
                "memory_read",
                json!({"path":"ops/oncall","limit":32769}),
            )]),
            reply(vec![call(
                "mixed",
                "memory_read",
                json!({"path":"ops/oncall","offset":0,"tail":9}),
            )]),
            reply(vec![call(
                "empty",
                "memory_read",
                json!({"path":"ops/oncall","limit":0}),
            )]),
            reply(vec![call("list", "memory_list", json!({"limit":51}))]),
            reply(vec![text("noted")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        let run = stack
            .console
            .send(&space.session_id, "remember the pager")
            .await;
        stack.console.wait_for_status(&run, "completed").await;

        // A missing entry is an ordinary answer, not a failed tool call.
        let events = stack.console.events(&run).await;
        let results: Vec<&Value> = events
            .iter()
            .filter(|e| e["event"]["type"] == "tool_result")
            .map(|e| &e["event"])
            .collect();
        assert_eq!(results.len(), 9);
        for row in &results[3..5] {
            assert!(row["result"].as_str().unwrap().contains("Alice this week"));
        }
        assert!(results[5..].iter().all(|row| row["isError"] == true));
        assert!(
            results[0]["result"]
                .as_str()
                .unwrap()
                .contains("\"found\":false")
        );
        assert!(
            results[..5].iter().all(|r| r["isError"] != json!(true)),
            "{results:?}"
        );

        let stored = stack
            .console
            .get(&format!("/api/memory/ops/oncall?spaceId={}", space.id))
            .await;
        assert_eq!(stored["content"], "Alice this week");
        assert_eq!(stored["updatedBy"]["kind"], "agent");
        assert_eq!(stored["updatedBy"]["sessionId"], space.session_id);
        assert_eq!(stored["updatedBy"]["authorId"], "admin");

        let fresh = stack.console.open_session(&space.id).await;
        let second = stack
            .console
            .send(fresh["id"].as_str().unwrap(), "hi")
            .await;
        stack.console.wait_for_status(&second, "completed").await;
        let systems = models.systems.lock().unwrap().clone();
        for system in &systems {
            assert!(!system.contains("ops/") && !system.contains("Alice this week"));
        }
        worker.stop().await;
    }
}

#[tokio::test]
async fn only_explicit_space_notes_refresh_and_only_as_local_data() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let c = &stack.console;
    let url = |path: &str| format!("/api/memory/{path}?spaceId={}", space.id);
    let other = c
        .post("/api/spaces", json!({"ownerId":"admin","name":"other"}))
        .await;
    c.put(
        &format!(
            "/api/memory/team/missing?spaceId={}",
            other["id"].as_str().unwrap()
        ),
        entry("foreign", "OTHER-SPACE", 0),
    )
    .await;
    c.put(
        &url("team/long"),
        entry("large", &"OVERSIZED".repeat(2048), 0),
    )
    .await;
    c.patch(
        &format!("/api/spaces/{}", space.id),
        json!({"instructions":"Use @memory(team/index) and @memory(team/missing) @memory(team/long)"}),
    )
    .await;
    c.put(
        &url("team/index"),
        entry("index", "FIRST @memory(team/other)", 0),
    )
    .await;
    c.put(&url("team/other"), entry("other", "NEVER-IMPLICIT", 0))
        .await;
    let models = ScriptedModels::new(vec![]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    for i in 0..5 {
        match i {
            2 => {
                c.put(&url("team/index"), entry("index", "SECOND", 1)).await;
            }
            3 => {
                assert_eq!(
                    c.attempt(
                        Method::DELETE,
                        &format!("{}&expected_revision=2", url("team/index")),
                        Value::Null
                    )
                    .await
                    .0,
                    200
                );
            }
            4 => {
                c.put(&url("team/index"), entry("index", "THIRD", 0)).await;
            }
            _ => {}
        }
        let run = c.send(&space.session_id, "check @memory(team/other)").await;
        c.wait_for_status(&run, "completed").await;
        let seen = models.seen.lock().unwrap();
        let prompt = serde_json::to_string(&seen.last().unwrap().last().unwrap()).unwrap();
        for excluded in ["NEVER-IMPLICIT", "OTHER-SPACE", "OVERSIZED"] {
            assert!(!prompt.contains(excluded));
        }
        assert_eq!(prompt.contains("too_large"), i == 0);
        assert_eq!(prompt.contains("FIRST"), i == 0);
        assert_eq!(prompt.contains("SECOND"), i == 2);
        assert_eq!(prompt.contains("THIRD"), i == 4);
        assert_eq!(prompt.contains("missing"), i == 0 || i == 3);
    }
    let systems = models.systems.lock().unwrap().clone();
    assert!(
        systems
            .iter()
            .all(|s| s == &systems[0] && !s.contains("FIRST"))
    );
    worker.stop().await;
}
