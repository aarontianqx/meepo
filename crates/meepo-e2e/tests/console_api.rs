//! The console REST API over real sockets: authorization, membership, enrollment, sessions,
//! the live stream and the served SPA.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use futures::StreamExt;
use reqwest::Method;
use serde_json::{Value, json};
use support::models::ScriptedModels;
use support::{Stack, TestWorker};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

async fn status(console: &support::Console, method: Method, path: &str, body: Value) -> u16 {
    console.attempt(method, path, body).await.0
}

#[tokio::test]
async fn private_work_stays_with_its_member_across_removal_and_reentry() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let admin = &stack.console;
    let bob = admin.as_user("bob");
    let member = format!("/api/spaces/{}/members/bob", space.id);
    admin.post(&member, json!({"action":"member"})).await;
    let private = bob
        .post("/api/sessions", json!({"spaceId":space.id,"private":true}))
        .await;
    let id = private["id"].as_str().unwrap();
    let path = format!("/api/sessions/{id}");
    let note = bob
        .post(
            &format!("{path}/mailbox"),
            json!({"content":"private item"}),
        )
        .await;
    let run = format!("/api/runs/{}", note["run"]["id"].as_str().unwrap());
    let list = format!("/api/sessions?spaceId={}&source=mine", space.id);
    assert_eq!(bob.get(&list).await["items"][0]["id"], id);
    assert_eq!(admin.get(&list).await["items"], json!([]));
    for uri in [
        path.clone(),
        format!("{path}/events"),
        format!("{path}/runs"),
        run.clone(),
        format!("{run}/events"),
        format!("{run}/activity"),
    ] {
        assert_eq!(
            status(admin, Method::GET, &uri, Value::Null).await,
            401,
            "{uri}"
        );
    }
    assert_eq!(
        status(
            admin,
            Method::POST,
            &format!("{path}/stream-token"),
            json!({})
        )
        .await,
        401
    );
    let old = bob.post(&format!("{path}/stream-token"), json!({})).await;
    for action in ["remove", "suspend", "restore"] {
        admin.post(&member, json!({"action":action})).await;
        assert_eq!(status(&bob, Method::GET, &path, Value::Null).await, 401);
    }
    admin.post(&member, json!({"action":"member"})).await;
    assert_eq!(bob.get(&path).await["id"], id);
    let url = format!(
        "ws://{}/ws/console/{}",
        stack.addr(),
        old["token"].as_str().unwrap()
    );
    let (mut socket, _) = connect_async(url).await.unwrap();
    assert!(
        matches!(socket.next().await,Some(Ok(Message::Close(Some(frame)))) if u16::from(frame.code)==1008)
    );
}

mod membership {
    use super::*;

    #[tokio::test]
    async fn a_space_is_visible_only_to_its_members_and_the_owner_alone_manages_them() {
        let stack = Stack::start().await;
        let alice = stack.console.as_user("alice");
        let bob = stack.console.as_user("bob");
        assert_eq!(
            status(
                &alice,
                Method::POST,
                "/api/spaces",
                json!({"name":"denied"})
            )
            .await,
            401
        );
        let space = stack
            .console
            .post("/api/spaces", json!({"ownerId":"alice","name": "team"}))
            .await;
        let path = format!("/api/spaces/{}", space["id"].as_str().unwrap());

        assert_eq!(status(&bob, Method::GET, &path, json!(null)).await, 401);
        assert_eq!(bob.get("/api/spaces").await, json!([]));

        alice
            .post(&format!("{path}/members"), json!({"userId": "bob"}))
            .await;
        assert_eq!(bob.get(&path).await["name"], "team");
        assert_eq!(bob.get("/api/spaces").await.as_array().unwrap().len(), 1);

        // An operator manages the space's settings, not its membership or existence.
        bob.patch(&path, json!({"description": "ours"})).await;
        let carol = json!({"userId": "carol"});
        assert_eq!(
            status(
                &bob,
                Method::DELETE,
                &format!("{path}/members/alice"),
                json!(null)
            )
            .await,
            401
        );
        assert_eq!(status(&bob, Method::DELETE, &path, json!(null)).await, 401);
        assert_eq!(
            status(&bob, Method::POST, &format!("{path}/owner"), carol).await,
            401
        );

        // The owner cannot be removed; ownership moves first.
        assert_eq!(
            status(
                &alice,
                Method::DELETE,
                &format!("{path}/members/alice"),
                json!(null)
            )
            .await,
            409
        );
        alice
            .post(&format!("{path}/owner"), json!({"userId": "bob"}))
            .await;
        let members = bob.get(&format!("{path}/members")).await;
        assert_eq!(members[0]["userId"], "bob");
        assert_eq!(members[0]["role"], "owner");
        assert_eq!(
            status(
                &alice,
                Method::POST,
                &format!("{path}/members"),
                json!({"userId":"mallory"})
            )
            .await,
            401
        );
        assert_eq!(
            status(
                &alice,
                Method::POST,
                &format!("{path}/owner"),
                json!({"userId": "alice"})
            )
            .await,
            401
        );
        bob.attempt(
            Method::DELETE,
            &format!("{path}/members/alice"),
            json!(null),
        )
        .await;
        assert_eq!(status(&alice, Method::GET, &path, json!(null)).await, 401);
    }

    #[tokio::test]
    async fn registries_are_for_administrators_and_secrets_never_come_back() {
        let stack = Stack::start().await;
        let alice = stack.console.as_user("alice");
        for path in [
            "/api/providers",
            "/api/models",
            "/api/settings/instructions",
        ] {
            assert_eq!(
                status(&alice, Method::GET, path, json!(null)).await,
                401,
                "{path}"
            );
        }
        assert_eq!(
            status(&alice, Method::GET, "/api/model-options", json!(null)).await,
            200
        );
        assert_eq!(alice.get("/api/me").await["isAdmin"], false);
        assert_eq!(stack.console.get("/api/me").await["isAdmin"], true);

        let space = stack
            .console
            .post("/api/spaces", json!({"ownerId":"alice","name": "s"}))
            .await;
        let input = json!({"type": "feishu", "name": "bot", "appId": "cli_a", "appSecret": "shh",
            "spaceId": space["id"], "allowedOpenIds": [], "boundChatIds": []});
        assert_eq!(
            status(&stack.console, Method::POST, "/api/channels", input.clone()).await,
            401
        );
        let channel = alice.post("/api/channels", input.clone()).await;
        assert_eq!(stack.console.get("/api/channels").await, json!([]));
        assert!(!channel.to_string().contains("shh"));
        assert_eq!(
            status(&alice, Method::POST, "/api/channels", input).await,
            409
        );

        // A patch without a secret keeps the stored one; chats show up on the space.
        let id = channel["id"].as_str().unwrap();
        let channel_path = format!("/api/channels/{id}");
        assert_eq!(
            status(&stack.console, Method::DELETE, &channel_path, json!({})).await,
            401
        );
        assert_eq!(
            status(
                &alice,
                Method::PATCH,
                &channel_path,
                json!({"spaceId":"another"})
            )
            .await,
            400
        );
        alice
            .patch(
                &format!("/api/channels/{id}"),
                json!({"boundChatIds": ["oc_1"]}),
            )
            .await;
        let path = format!("/api/spaces/{}", space["id"].as_str().unwrap());
        assert_eq!(alice.get(&path).await["boundChatIds"], json!(["oc_1"]));
        assert_eq!(
            alice.get(&format!("{path}/channels")).await[0]["appId"],
            "cli_a"
        );
        alice
            .put(
                &format!("{path}/channels/{id}/chats"),
                json!({"chatIds": []}),
            )
            .await;
        assert_eq!(alice.get(&path).await["boundChatIds"], json!([]));

        stack
            .console
            .put(
                "/api/settings/instructions",
                json!({"instructions": " be kind "}),
            )
            .await;
        let got = stack.console.get("/api/settings/instructions").await;
        assert_eq!(got["instructions"], "be kind");
    }
}

mod workers {
    use super::*;

    #[tokio::test]
    async fn an_enrollment_covers_several_spaces_and_the_first_worker_becomes_their_worker() {
        let stack = Stack::start().await;
        let alice = stack.console.as_user("alice");
        let a = stack
            .console
            .post("/api/spaces", json!({"ownerId":"alice","name": "a"}))
            .await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let b = stack
            .console
            .post("/api/spaces", json!({"ownerId":"alice","name": "b"}))
            .await["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let issued = alice
            .post(
                "/api/enrollments",
                json!({"spaceIds": [a], "label": "laptop"}),
            )
            .await;
        let token = issued["token"].as_str().unwrap().to_owned();
        assert_eq!(issued["issuedByUserId"], "alice");

        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &token,
            ScriptedModels::new(vec![]).provider(),
        );
        worker.connected().await;
        let worker_id = worker.worker.worker_id().to_owned();
        assert_eq!(
            alice.get(&format!("/api/spaces/{a}")).await["boundWorkerId"],
            worker_id.as_str()
        );

        // Extending the token to a second space needs no restart and binds that space too.
        let id = issued["id"].as_str().unwrap();
        let extended = alice
            .post(
                &format!("/api/enrollments/{id}/spaces"),
                json!({"spaceId": b}),
            )
            .await;
        assert_eq!(extended["spaceIds"], json!([a, b]));
        assert_eq!(
            alice.get(&format!("/api/spaces/{b}")).await["boundWorkerId"],
            worker_id.as_str()
        );

        let listed = alice.get(&format!("/api/workers?spaceId={a}")).await;
        assert_eq!(listed[0]["id"], worker_id.as_str());
        assert_eq!(listed[0]["status"], "online");
        assert_eq!(listed[0]["spaceIds"], json!([a, b]));
        // Another user sees neither the worker nor the token.
        let bob = stack.console.as_user("bob");
        assert_eq!(bob.get("/api/workers").await, json!([]));
        assert_eq!(
            status(
                &bob,
                Method::GET,
                &format!("/api/workers/{worker_id}"),
                json!(null)
            )
            .await,
            401
        );
        assert_eq!(bob.get("/api/enrollments").await, json!([]));

        // Silence long enough and the worker shows offline.
        stack.clock.advance(std::time::Duration::from_secs(60));
        assert_eq!(
            alice.get(&format!("/api/workers/{worker_id}")).await["status"],
            "offline"
        );

        // A revoked token cannot sign in again.
        alice
            .post(&format!("/api/enrollments/{id}/revoke"), json!({}))
            .await;
        assert!(alice.get("/api/enrollments").await[0]["revokedAt"].is_number());
        worker.stop().await;
    }

    #[tokio::test]
    async fn rebinding_needs_an_enrolled_worker_and_moves_the_space() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let model = ScriptedModels::new(vec![]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            model.provider(),
        );
        worker.connected().await;

        let path = format!("/api/spaces/{}/binding", space.id);
        assert_eq!(
            status(
                &stack.console,
                Method::POST,
                &path,
                json!({"workerId": "ghost"})
            )
            .await,
            400
        );
        let worker_id = worker.worker.worker_id().to_owned();
        let moved = stack
            .console
            .post(&path, json!({"workerId": worker_id}))
            .await;
        assert_eq!(moved["boundWorkerId"], worker_id.as_str());
        worker.stop().await;
    }
}

mod sessions {
    use super::*;

    #[tokio::test]
    async fn session_pages_break_activity_ties_and_filter_before_limiting() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let c = &stack.console;
        for _ in 0..51 {
            c.open_session(&space.id).await;
        }
        let list = format!("/api/sessions?spaceId={}&source=console", space.id);
        let first = c.get(&list).await;
        let head = first["items"].as_array().unwrap();
        assert_eq!(head.len(), 50);
        assert_eq!(first["open"], 52);
        assert_eq!(first["more"], true);
        let cursor = &head[49];
        let page = c
            .get(&format!(
                "{list}&before={}&afterId={}",
                cursor["lastActiveAt"],
                cursor["id"].as_str().unwrap()
            ))
            .await;
        let tail = page["items"].as_array().unwrap();
        assert_eq!(tail.len(), 2);
        for item in tail {
            assert!(!head.iter().any(|row| row["id"] == item["id"]));
        }
        let id = tail[1]["id"].as_str().unwrap();
        c.send(id, "uncommon search phrase").await;
        let matches = c.get(&format!("{list}&search=UNCOMMON")).await;
        assert_eq!(matches["items"][0]["id"], id);
        c.post(&format!("/api/sessions/{id}/close"), json!({}))
            .await;
        let closed = c.get(&format!("{list}&closed=true")).await;
        assert_eq!(closed["items"][0]["id"], id);
        assert_eq!(closed["closed"], 1);
        let overview = c.get(&format!("/api/spaces/{}/overview", space.id)).await;
        assert_eq!(overview["open"], 51);
        assert_eq!(overview["firstSuccess"], false);
    }

    #[tokio::test]
    async fn a_queued_turn_can_be_aborted_and_a_closed_session_takes_no_more() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let session = &space.session_id;

        let run_id = stack
            .console
            .send(session, "  first words of a long question ")
            .await;
        let note = stack
            .console
            .post(
                &format!("/api/sessions/{session}/mailbox"),
                json!({"content": "fyi"}),
            )
            .await;
        let note_run = note["run"]["id"].as_str().unwrap().to_owned();

        let listed = stack
            .console
            .get(&format!("/api/sessions?spaceId={}", space.id))
            .await;
        assert_eq!(
            listed["items"][0]["title"],
            "first words of a long question"
        );
        assert_eq!(listed["items"][0]["status"], "active");

        let aborted = stack
            .console
            .post(
                &format!("/api/sessions/{session}/runs/{run_id}/abort"),
                json!({}),
            )
            .await;
        assert_eq!(aborted["interrupted"], true);
        assert_eq!(stack.console.status(&run_id).await, "dropped");
        let again = stack
            .console
            .post(
                &format!("/api/sessions/{session}/runs/{run_id}/abort"),
                json!({}),
            )
            .await;
        assert_eq!(again["interrupted"], false);
        // A run of another session is refused.
        let other = stack.console.open_session(&space.id).await;
        let path = format!(
            "/api/sessions/{}/runs/{run_id}/abort",
            other["id"].as_str().unwrap()
        );
        assert_eq!(
            status(&stack.console, Method::POST, &path, json!({})).await,
            400
        );

        let closed = stack
            .console
            .post(&format!("/api/sessions/{session}/close"), json!({}))
            .await;
        assert_eq!(closed["status"], "closed");
        assert_eq!(stack.console.status(&note_run).await, "dropped");
        let post = format!("/api/sessions/{session}/turns");
        assert_eq!(
            status(&stack.console, Method::POST, &post, json!({"prompt": "x"})).await,
            409
        );

        let events = stack.console.transcript(session).await;
        let kinds: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            ["user_message", "system_note", "run_dropped", "run_dropped"]
        );
        let after = stack
            .console
            .get(&format!("/api/sessions/{session}/events?afterSeq=3"))
            .await;
        assert_eq!(after.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_session_belongs_to_its_space_members_only() {
        let stack = Stack::start().await;
        let alice = stack.console.as_user("alice");
        let space = stack
            .console
            .post("/api/spaces", json!({"ownerId":"alice","name": "s"}))
            .await;
        let session = alice.open_session(space["id"].as_str().unwrap()).await;
        let path = format!("/api/sessions/{}", session["id"].as_str().unwrap());
        let bob = stack.console.as_user("bob");
        for suffix in ["", "/events", "/runs"] {
            assert_eq!(
                status(&bob, Method::GET, &format!("{path}{suffix}"), json!(null)).await,
                401
            );
        }
        assert_eq!(
            status(
                &bob,
                Method::POST,
                &format!("{path}/stream-token"),
                json!({})
            )
            .await,
            401
        );
        assert_eq!(
            status(
                &bob,
                Method::POST,
                "/api/sessions",
                json!({"spaceId": space["id"]})
            )
            .await,
            401
        );
        assert_eq!(
            status(&bob, Method::GET, "/api/sessions/ghost", json!(null)).await,
            404
        );
    }

    #[tokio::test]
    async fn the_live_stream_follows_a_run_and_its_grant_works_once() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let models = ScriptedModels::new(vec![]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        let grant = stack
            .console
            .post(
                &format!("/api/sessions/{}/stream-token", space.session_id),
                json!({}),
            )
            .await;
        let url = format!(
            "ws://{}/ws/console/{}?afterSeq=0",
            stack.addr(),
            grant["token"].as_str().unwrap()
        );
        let (mut socket, _) = connect_async(url.clone()).await.unwrap();
        let run_id = stack.console.send(&space.session_id, "hello").await;
        stack.console.wait_for_status(&run_id, "completed").await;

        let mut kinds = Vec::new();
        while kinds.last().map(String::as_str) != Some("run_completed") {
            let frame = socket.next().await.unwrap().unwrap();
            let Message::Text(text) = frame else { continue };
            let event: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(event["seq"], kinds.len() as u64 + 1);
            kinds.push(event["type"].as_str().unwrap().to_owned());
        }
        assert_eq!(
            kinds,
            [
                "user_message",
                "run_started",
                "assistant_text",
                "run_completed"
            ]
        );

        // The grant is spent: a second socket is closed with the policy code.
        let (mut again, _) = connect_async(url).await.unwrap();
        match again.next().await {
            Some(Ok(Message::Close(Some(frame)))) => assert_eq!(u16::from(frame.code), 1008),
            other => panic!("expected a policy close, got {other:?}"),
        }
        worker.stop().await;
    }
}

mod served_console {
    use super::*;

    #[tokio::test]
    async fn the_built_console_is_served_with_client_routes_and_json_errors_for_the_api() {
        let dist = tempfile::tempdir().unwrap();
        std::fs::write(dist.path().join("index.html"), "<html>meepo</html>").unwrap();
        std::fs::write(dist.path().join("app.js"), "console.log(1)").unwrap();
        let stack = Stack::start_with_console(dist.path().to_owned()).await;
        let base = format!("http://{}", stack.addr());
        let get = |path: &'static str| {
            let url = format!("{base}{path}");
            async move { reqwest::get(url).await.unwrap() }
        };

        assert_eq!(get("/").await.text().await.unwrap(), "<html>meepo</html>");
        assert_eq!(get("/app.js").await.text().await.unwrap(), "console.log(1)");
        let route = get("/spaces/sp_1/settings").await;
        assert_eq!(route.status(), 200);
        assert_eq!(route.text().await.unwrap(), "<html>meepo</html>");

        let health: Value = get("/healthz").await.json().await.unwrap();
        assert_eq!(health["status"], "ok");
        let unknown = get("/api/nothing").await;
        assert_eq!(unknown.status(), 404, "an unknown API path is not the page");
        let body: Value = unknown.json().await.unwrap();
        assert_eq!(body["error"]["code"], "not_found");
        assert_eq!(get("/ws/nothing").await.status(), 404);
    }
}

#[tokio::test]
async fn maintenance_is_scoped_and_never_includes_task_content() {
    let stack = Stack::start().await;
    let alice = stack.console.as_user("alice");
    let bob = stack.console.as_user("bob");
    let a = stack
        .console
        .post("/api/spaces", json!({"ownerId":"alice","name":"one"}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let b = stack
        .console
        .post("/api/spaces", json!({"ownerId":"alice","name":"two"}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    alice
        .post(&format!("/api/spaces/{a}/members"), json!({"userId":"bob"}))
        .await;
    let token = alice
        .post("/api/enrollments", json!({"spaceIds":[a,b]}))
        .await;
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        token["token"].as_str().unwrap(),
        ScriptedModels::new(vec![]).provider(),
    );
    worker.connected().await;
    let path = format!("/api/workers/{}", worker.worker.worker_id());
    let control = format!("{path}/maintenance");
    let node = bob.get(&path).await;
    assert_eq!(node["spaceIds"], json!([a]));
    assert!(!node.to_string().contains(&b));
    for body in [
        json!({"scope":"owner","action":"pause"}),
        json!({"scope":"admin","action":"pause"}),
        json!({"scope":"space","spaceId":b,"action":"pause"}),
        json!({"scope":"admin","spaceId":a,"action":"pause"}),
    ] {
        assert_eq!(status(&bob, Method::POST, &control, body).await, 401);
    }
    bob.post(
        &control,
        json!({"scope":"space","spaceId":a,"action":"pause"}),
    )
    .await;
    alice
        .post(&control, json!({"scope":"owner","action":"pause"}))
        .await;
    stack
        .console
        .post(&control, json!({"scope":"admin","action":"pause"}))
        .await;
    let node = alice
        .post(&control, json!({"scope":"owner","action":"resume"}))
        .await;
    assert_eq!(node["maintenance"]["adminPaused"], true);
    assert_eq!(node["maintenance"]["ownerPaused"], false);
    assert_eq!(node["maintenance"]["pausedSpaces"], json!([a]));
    assert_eq!(
        status(
            &bob,
            Method::POST,
            &control,
            json!({"scope":"space","action":"cancel","spaceId":a,"runId":"unknown"})
        )
        .await,
        409
    );
    worker.stop().await;
}
