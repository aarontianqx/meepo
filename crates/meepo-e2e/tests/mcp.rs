//! The worker's MCP host over real processes: tools, environment, idempotency keys and reload.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use meepo_worker::{LiveConfig, WorkerFile, settings_of, watch_config};
use serde_json::{Value, json};
use support::models::{ScriptedModels, call, reply, text};
use support::{Stack, TestWorker, eventually};
use tokio_util::sync::CancellationToken;

const FIXTURE: &str = env!("CARGO_BIN_EXE_mcp-fixture");
const POLL: Duration = Duration::from_millis(50);

/// A configuration file with the fixture server named `names`, all passing `FIXTURE_FLAG=on`.
fn config_with(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| {
            format!(
                "[mcp.{name}]\nallowTickets = true\ncommand = \"{FIXTURE}\"\n[mcp.{name}.env]\nFIXTURE_FLAG = \"on\"\n"
            )
        })
        .collect()
}

/// A worker whose live settings come from, and follow, the file at `path`.
fn start_worker(
    stack: &Stack,
    token: &str,
    models: &Arc<ScriptedModels>,
    path: &Path,
) -> (TestWorker, CancellationToken) {
    let file = WorkerFile::read(path).unwrap();
    let live = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(LiveConfig::connect(
            settings_of(&file, None),
            Duration::from_secs(3600),
        ))
    })
    .unwrap();
    let live = Arc::new(live);
    let stop = CancellationToken::new();
    tokio::spawn(watch_config(
        live.clone(),
        PathBuf::from(path),
        None,
        POLL,
        stop.clone(),
    ));
    let worker = TestWorker::start_configured(
        format!("ws://{}", stack.addr()),
        token,
        models.provider(),
        |config| config.live = live,
    );
    (worker, stop)
}

fn results(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event["event"]["type"] == "tool_result")
        .map(|event| event["event"]["result"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_calls_mcp_tools_and_the_server_never_sees_worker_variables() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("worker.toml");
    std::fs::write(&path, config_with(&["fixture"])).unwrap();
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "c1",
            "mcp__fixture__echo",
            json!({"text": "ping"}),
        )]),
        reply(vec![call("c2", "mcp__fixture__env", json!({}))]),
        reply(vec![text("done")]),
    ]);
    let (worker, stop) = start_worker(&stack, &space.token, &models, &path);
    worker.connected().await;

    let run_id = stack.console.send(&space.session_id, "use the tools").await;
    stack.console.wait_for_status(&run_id, "completed").await;

    let results = results(&stack.console.events(&run_id).await);
    assert!(results[0].contains("ping"), "{}", results[0]);
    assert!(
        results[1].contains("secret=absent flag=on"),
        "{}",
        results[1]
    );
    assert!(models.declarations.lock().unwrap()[0].iter().any(|tool| {
        tool.name == "mcp__fixture__echo" && tool.description == "Returns the `text` argument."
    }));
    stop.cancel();
    worker.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ticket_attempt_passes_its_idempotency_key_to_the_server() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("worker.toml");
    std::fs::write(&path, config_with(&["fixture"])).unwrap();
    let models = ScriptedModels::new(vec![
        reply(vec![call("c1", "mcp__fixture__key", json!({}))]),
        reply(vec![text("all done")]),
    ]);
    let (worker, stop) = start_worker(&stack, &space.token, &models, &path);
    worker.connected().await;

    let created = stack
        .console
        .post(
            "/api/tickets",
            json!({"spaceId": space.id, "title": "t", "objective": "call the key tool"}),
        )
        .await;
    let id = created["id"].as_str().unwrap().to_owned();
    eventually("the ticket to complete", || async {
        stack.console.get(&format!("/api/tickets/{id}")).await["status"] == "completed"
    })
    .await;

    let attempts = stack.console.get(&format!("/api/tickets/{id}/runs")).await;
    let key = attempts[0]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["type"] == "tool_result")
        .unwrap()["payload"]["result"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(key.contains(&format!("{id}-1")), "{key}");
    stop.cancel();
    worker.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edited_file_reaches_both_warm_and_cold_sessions() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("worker.toml");
    std::fs::write(&path, config_with(&["first"])).unwrap();
    let models = ScriptedModels::new(vec![]);
    let (worker, stop) = start_worker(&stack, &space.token, &models, &path);
    worker.connected().await;

    let run = stack.console.send(&space.session_id, "one").await;
    stack.console.wait_for_status(&run, "completed").await;
    assert!(
        models.declarations.lock().unwrap()[0]
            .iter()
            .any(|tool| tool.name == "mcp__first__echo")
    );

    // A file that adds a server that cannot start changes nothing.
    std::fs::write(
        &path,
        format!(
            "{}[mcp.broken]\ncommand = \"/nonexistent/meepo-test\"\n",
            config_with(&["first"])
        ),
    )
    .unwrap();
    tokio::time::sleep(POLL * 8).await;

    std::fs::write(&path, config_with(&["first", "second"])).unwrap();
    let has_second =
        |tools: &[meepo_agent::ToolSpec]| tools.iter().any(|tool| tool.name == "mcp__second__echo");
    // The reload is complete once a ticket, which always takes the latest, lists the new server.
    eventually("the second server to be offered", || async {
        let ticket = stack
            .console
            .post(
                "/api/tickets",
                json!({"spaceId": space.id, "title": "t", "objective": "look"}),
            )
            .await;
        let id = ticket["id"].as_str().unwrap().to_owned();
        eventually("the ticket to finish", || async {
            stack.console.get(&format!("/api/tickets/{id}")).await["status"] == "completed"
        })
        .await;
        has_second(models.declarations.lock().unwrap().last().unwrap())
    })
    .await;

    let warm = stack.console.send(&space.session_id, "two").await;
    stack.console.wait_for_status(&warm, "completed").await;
    let cold = stack.console.open_session(&space.id).await;
    let cold = cold["id"].as_str().unwrap().to_owned();
    let fresh = stack.console.send(&cold, "three").await;
    stack.console.wait_for_status(&fresh, "completed").await;

    {
        let requests = models.declarations.lock().unwrap();
        assert!(
            has_second(&requests[requests.len() - 2]),
            "the warm session missed the new tools"
        );
        assert!(
            has_second(&requests[requests.len() - 1]),
            "the cold session missed the new tools"
        );
    }
    stop.cancel();
    worker.stop().await;
}

#[tokio::test]
async fn streamable_http_search_validates_the_contract_and_prefers_structured_results() {
    use axum::{
        Json, Router,
        response::{IntoResponse, Response},
        routing::post,
    };
    async fn mcp(Json(request): Json<Value>) -> Response {
        let result = match request["method"].as_str() {
            Some("initialize") => {
                json!({"protocolVersion":request["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"example","version":"1"}})
            }
            Some("tools/list") => {
                json!({"tools":[{"name":"Search","description":"Search documents","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer"}}}}]})
            }
            Some("tools/call") => {
                assert_eq!(request["params"]["name"], "Search");
                assert_eq!(request["params"]["arguments"]["limit"], 5);
                json!({"content":[{"type":"text","text":"a second copy"}],"structuredContent":{"results":[{"title":"Example","url":"https://example.org/","snippet":"Sample"}],"truncated":false}})
            }
            _ => return axum::http::StatusCode::ACCEPTED.into_response(),
        };
        Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/mcp", post(mcp)))
            .await
            .unwrap()
    });
    let manifest = format!(
        r#"
 [mcp.docs]
 url="http://{addr}/mcp"
 exports=["Search"]
 [mcp.docs.aliases]
 Search="web_search"
 "#
    );
    let file = WorkerFile::parse(&manifest, false).unwrap();
    let live = LiveConfig::connect(settings_of(&file, None), Duration::from_secs(10))
        .await
        .unwrap();
    let snapshot = live.lease(None);
    let tool = &snapshot.generation[0];
    let invoke = |args| tool.invoke("id", args, None, CancellationToken::new());
    assert_eq!(
        invoke(json!({"query":"example","limit":0})).await,
        Err("invalid_arguments")
    );
    let result = invoke(json!({"query":"example"})).await.unwrap();
    assert_eq!(result["results"][0]["title"], "Example");
    assert!(!result.to_string().contains("second copy"));
    let conflict = WorkerFile::parse(&manifest.replace("web_search", "find"), false).unwrap();
    live.apply(settings_of(&conflict, None)).await.unwrap();
    assert!(!live.failures().is_empty());
    assert!(live.lease(None).generation.is_empty());
    live.apply(Default::default()).await.unwrap();
    assert_eq!(invoke(json!({"query":"example"})).await, Err("revoked"));
    server.abort();
}
