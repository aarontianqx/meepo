//! Tickets, schedules, webhooks and the agent's orchestration tools over real sockets.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};
use support::models::{ScriptedModels, call, gated, reply, text};
use support::proxy::Proxy;
use support::{Stack, TestWorker, eventually};
use tokio::sync::Notify;

async fn ticket(stack: &Stack, space_id: &str, extra: Value) -> String {
    let mut body = json!({"spaceId": space_id, "title": "t", "objective": "audit the build"});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let created = stack.console.post("/api/tickets", body).await;
    created["id"].as_str().unwrap().to_owned()
}

async fn status_of(stack: &Stack, ticket_id: &str) -> String {
    stack
        .console
        .get(&format!("/api/tickets/{ticket_id}"))
        .await["status"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn wait_for(stack: &Stack, ticket_id: &str, status: &str) {
    eventually(&format!("ticket {ticket_id} to be {status}"), || async {
        status_of(stack, ticket_id).await == status
    })
    .await;
}

mod attempts {
    use super::*;

    #[tokio::test]
    async fn a_ticket_runs_in_its_own_directory_and_reports_to_its_origin_session() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let models = ScriptedModels::new(vec![reply(vec![text("the build is green")])]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        let id = ticket(
            &stack,
            &space.id,
            json!({"contextSummary": "main branch", "originSessionId": space.session_id}),
        )
        .await;
        wait_for(&stack, &id, "completed").await;

        let done = stack.console.get(&format!("/api/tickets/{id}")).await;
        assert_eq!(done["result"]["summary"], "the build is green");
        assert_eq!(done["attempt"], 1);

        let attempts = stack.console.get(&format!("/api/tickets/{id}/runs")).await;
        assert_eq!(attempts.as_array().unwrap().len(), 1);
        assert_eq!(attempts[0]["status"], "completed");
        let types: Vec<&str> = attempts[0]["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect();
        assert_eq!(types.first(), Some(&"run_started"));
        assert_eq!(types.last(), Some(&"run_completed"));

        // The attempt's directory is neutral and numbered; the prompt says nobody is chatting.
        assert!(
            worker
                .data_dir()
                .join("tickets")
                .join(&id)
                .join("attempt-1")
                .is_dir()
        );
        let system = models.systems.lock().unwrap()[0].clone();
        assert!(system.contains("background ticket"));
        let declarations = models.declarations.lock().unwrap()[0].clone();
        assert!(declarations.iter().any(|tool| tool.name == "read"));
        assert!(
            !declarations
                .iter()
                .any(|tool| tool.name == "schedule_followup")
        );
        let first = models.seen.lock().unwrap()[0].clone();
        let meepo_agent::Message::User { parts } = &first[0] else {
            panic!("the attempt does not open with the objective");
        };
        let meepo_agent::Part::Text { text: input } = &parts[0] else {
            panic!("the objective is not text");
        };
        assert!(input.contains("# Objective\naudit the build"));
        assert!(input.contains(&format!("MEEPO_IDEMPOTENCY_KEY={id}-1")));
        assert!(input.contains("# Context\nmain branch"));

        // The origin session is woken with the receipt.
        eventually("the receipt turn to run in the origin session", || async {
            let transcript = stack.console.transcript(&space.session_id).await;
            transcript.iter().any(|event| {
                event["payload"]["content"].as_str().is_some_and(|p| {
                    p.contains("<ticket-result") && p.contains("the build is green")
                })
            })
        })
        .await;
    }

    #[tokio::test]
    async fn cancelling_a_running_ticket_stops_the_attempt() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let gate = Arc::new(Notify::new());
        let models = ScriptedModels::new(vec![gated(&gate, vec![text("never reported")])]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        let id = ticket(&stack, &space.id, json!({})).await;
        wait_for(&stack, &id, "running").await;
        let cancelled = stack
            .console
            .post(&format!("/api/tickets/{id}/cancel"), json!({}))
            .await;
        assert_eq!(cancelled["status"], "cancelled");
        assert_eq!(cancelled["terminalReason"], "cancelled");

        let attempts = stack.console.get(&format!("/api/tickets/{id}/runs")).await;
        assert_eq!(attempts[0]["status"], "failed");
        assert_eq!(attempts[0]["terminalReason"], "cancelled");

        // The late model answer changes nothing.
        gate.notify_one();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(status_of(&stack, &id).await, "cancelled");

        let (again, _) = stack
            .console
            .attempt(
                Method::POST,
                &format!("/api/tickets/{id}/cancel"),
                json!({}),
            )
            .await;
        assert_eq!(again, 200);
    }

    #[tokio::test]
    async fn a_lost_attempt_is_retried_on_another_worker_with_a_fresh_directory() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let proxy = Proxy::start(stack.addr()).await;
        let gate = Arc::new(Notify::new());
        let stuck = ScriptedModels::new(vec![gated(&gate, vec![text("too late")])]);
        let first = TestWorker::start(
            format!("ws://{}", proxy.addr),
            &space.token,
            stuck.provider(),
        );
        first.connected().await;
        let id = ticket(&stack, &space.id, json!({})).await;
        wait_for(&stack, &id, "running").await;

        // The worker drops off the network; the attempt had no side effects, so it is retried.
        proxy.accept(false);
        proxy.cut();
        stack.clock.advance(Duration::from_secs(610));
        wait_for(&stack, &id, "pending").await;

        let models = ScriptedModels::new(vec![reply(vec![text("second time lucky")])]);
        let token = stack.worker_token(&space.id).await;
        let second = TestWorker::start(format!("ws://{}", stack.addr()), &token, models.provider());
        second.connected().await;
        wait_for(&stack, &id, "completed").await;

        let done = stack.console.get(&format!("/api/tickets/{id}")).await;
        assert_eq!(
            (done["attempt"].as_u64(), done["result"]["summary"].as_str()),
            (Some(2), Some("second time lucky"))
        );
        let attempts = stack.console.get(&format!("/api/tickets/{id}/runs")).await;
        assert_eq!(attempts.as_array().unwrap().len(), 2);
        assert_eq!(attempts[0]["terminalReason"], "lease_lost");
        assert!(
            second
                .data_dir()
                .join("tickets")
                .join(&id)
                .join("attempt-2")
                .is_dir()
        );
        gate.notify_one();
        first.stop().await;
    }

    #[tokio::test]
    async fn a_ticket_needing_tags_no_worker_has_stays_pending() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let id = ticket(&stack, &space.id, json!({"requiredTags": ["gpu"]})).await;
        let models = ScriptedModels::new(vec![]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert_eq!(status_of(&stack, &id).await, "pending");
    }
}

mod webhooks {
    use super::*;

    async fn post(
        stack: &Stack,
        space_id: &str,
        token: &str,
        key: Option<&str>,
        body: Value,
    ) -> reqwest::Response {
        let mut request = reqwest::Client::new()
            .post(format!(
                "http://{}/api/webhooks/{space_id}/tickets",
                stack.addr()
            ))
            .bearer_auth(token)
            .json(&body);
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        request.send().await.unwrap()
    }

    #[tokio::test]
    async fn a_token_creates_tickets_once_per_key_and_never_after_revocation() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let path = format!("/api/spaces/{}/webhook-token", space.id);
        let token = stack.console.post(&path, json!({})).await["token"]
            .as_str()
            .unwrap()
            .to_owned();

        let first = post(
            &stack,
            &space.id,
            &token,
            Some("evt-1"),
            json!({"objective": "x"}),
        )
        .await;
        assert_eq!(first.status(), 200);
        let first: Value = first.json().await.unwrap();
        assert_eq!(first["title"], "Webhook event");
        let again = post(
            &stack,
            &space.id,
            &token,
            Some("evt-1"),
            json!({"objective": "x"}),
        )
        .await;
        assert_eq!(again.json::<Value>().await.unwrap()["id"], first["id"]);
        let changed = post(
            &stack,
            &space.id,
            &token,
            Some("evt-1"),
            json!({"objective": "y"}),
        )
        .await;
        assert_eq!(changed.status(), 409);
        let bad_key = post(
            &stack,
            &space.id,
            &token,
            Some("has space"),
            json!({"objective": "x"}),
        )
        .await;
        assert_eq!(bad_key.status(), 400);
        let wrong = post(
            &stack,
            &space.id,
            "mwh_wrong",
            None,
            json!({"objective": "x"}),
        )
        .await;
        assert_eq!(wrong.status(), 401);

        // A rotated token replaces the old one; a revoked one stops working.
        let rotated = stack.console.post(&path, json!({})).await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let old = post(&stack, &space.id, &token, None, json!({"objective": "x"})).await;
        assert_eq!(old.status(), 401);
        let (status, body) = stack
            .console
            .attempt(Method::DELETE, &path, Value::Null)
            .await;
        assert_eq!((status, &body["revoked"]), (200, &json!(true)));
        let revoked = post(&stack, &space.id, &rotated, None, json!({"objective": "x"})).await;
        assert_eq!(revoked.status(), 401);

        let tickets = stack
            .console
            .get(&format!("/api/tickets?spaceId={}", space.id))
            .await;
        assert_eq!(tickets.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_sixty_first_request_in_a_minute_is_rate_limited() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let token = stack
            .console
            .post(
                &format!("/api/spaces/{}/webhook-token", space.id),
                json!({}),
            )
            .await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        for n in 0..60 {
            let ok = post(&stack, &space.id, &token, None, json!({"objective": "x"})).await;
            assert_eq!(ok.status(), 200, "request {n}");
        }
        let limited = post(&stack, &space.id, &token, None, json!({"objective": "x"})).await;
        assert_eq!(limited.status(), 429);
        assert!(limited.headers().contains_key("retry-after"));
        stack.clock.advance(Duration::from_secs(61));
        let later = post(&stack, &space.id, &token, None, json!({"objective": "x"})).await;
        assert_eq!(later.status(), 200);
    }

    #[tokio::test]
    async fn a_member_may_post_without_a_token_and_a_stranger_may_not() {
        let stack = Stack::start().await;
        let space = stack
            .console
            .post("/api/spaces", json!({"ownerId":"alice","name": "team"}))
            .await;
        let id = space["id"].as_str().unwrap();
        let url = format!("http://{}/api/webhooks/{id}/tickets", stack.addr());
        let client = reqwest::Client::new();
        let member = client
            .post(&url)
            .header("x-meepo-user-id", "alice")
            .json(&json!({"objective": "x"}))
            .send()
            .await
            .unwrap();
        assert_eq!(member.status(), 200);
        let stranger = client
            .post(&url)
            .header("x-meepo-user-id", "bob")
            .json(&json!({"objective": "x"}))
            .send()
            .await
            .unwrap();
        assert_eq!(stranger.status(), 401);
    }
}

mod schedules {
    use super::*;

    #[tokio::test]
    async fn a_one_shot_schedule_creates_its_ticket_when_its_time_comes() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let now = 1_000_000;
        let created = stack
            .console
            .post(
                "/api/schedules",
                json!({"spaceId": space.id, "timing": {"kind": "at", "at": now + 60_000},
                       "action": {"kind": "create_ticket", "objective": "nightly audit"}}),
            )
            .await;
        let schedule_id = created["id"].as_str().unwrap();
        let listed = stack
            .console
            .get(&format!("/api/schedules?spaceId={}", space.id))
            .await;
        assert_eq!(listed[0]["nextFireAt"], now + 60_000);

        stack.clock.advance(Duration::from_secs(61));
        eventually("the schedule to create its ticket", || async {
            let tickets = stack
                .console
                .get(&format!("/api/tickets?spaceId={}", space.id))
                .await;
            tickets.as_array().unwrap().len() == 1
        })
        .await;
        let listed = stack
            .console
            .get(&format!("/api/schedules?spaceId={}", space.id))
            .await;
        assert_eq!(listed[0]["id"], schedule_id);
        assert_eq!(listed[0]["status"], "done");
        let tickets = stack
            .console
            .get(&format!("/api/tickets?spaceId={}", space.id))
            .await;
        assert_eq!(tickets[0]["objective"], "nightly audit");
    }

    #[tokio::test]
    async fn a_cancelled_schedule_never_fires() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let created = stack
            .console
            .post(
                "/api/schedules",
                json!({"spaceId": space.id, "timing": {"kind": "cron", "expression": "* * * * *"},
                       "action": {"kind": "create_ticket", "objective": "tick"}}),
            )
            .await;
        let id = created["id"].as_str().unwrap();
        let cancelled = stack
            .console
            .post(&format!("/api/schedules/{id}/cancel"), json!({}))
            .await;
        assert_eq!(cancelled["status"], "deleted");
        stack.clock.advance(Duration::from_secs(300));
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let tickets = stack
            .console
            .get(&format!("/api/tickets?spaceId={}", space.id))
            .await;
        assert!(tickets.as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_malformed_schedule_is_refused() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        for timing in [
            json!({"kind": "cron", "expression": "61 * * * *"}),
            json!({"kind": "cron", "expression": "* * * * *", "timezone": "Mars/Base"}),
        ] {
            let (status, _) = stack
                .console
                .attempt(
                    Method::POST,
                    "/api/schedules",
                    json!({"spaceId": space.id, "timing": timing,
                           "action": {"kind": "create_ticket", "objective": "x"}}),
                )
                .await;
            assert_eq!(status, 400);
        }
    }
}

mod agent_tools {
    use super::*;

    #[tokio::test]
    async fn a_session_schedules_its_own_wakeup_and_creates_a_ticket_through_tools() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let models = ScriptedModels::new(vec![
            reply(vec![call(
                "c1",
                "schedule_followup",
                json!({"instruction": "check the deploy", "maxFires":1,
                       "timing": {"kind": "at", "at": "1970-01-01T01:00:00+00:00"}}),
            )]),
            reply(vec![call(
                "c2",
                "create_background_task",
                json!({"objective": "write the report","timing":{"kind":"now"}}),
            )]),
            reply(vec![call("c3", "schedule_list", json!({}))]),
            reply(vec![text("scheduled")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        let run = stack.console.send(&space.session_id, "plan it").await;
        stack.console.wait_for_status(&run, "completed").await;

        let schedules = stack
            .console
            .get(&format!("/api/schedules?spaceId={}", space.id))
            .await;
        assert_eq!(schedules.as_array().unwrap().len(), 1);
        assert_eq!(schedules[0]["action"]["kind"], "resume_session");
        assert_eq!(schedules[0]["action"]["sessionId"], space.session_id);
        assert_eq!(schedules[0]["nextFireAt"], 3_600_000);
        assert_eq!(schedules[0]["policy"]["maxFires"], 1);

        let tickets = stack
            .console
            .get(&format!("/api/tickets?spaceId={}", space.id))
            .await;
        assert_eq!(tickets[0]["originSessionId"], space.session_id);

        // The list the model read carries the local rendering of the fire time.
        let last = models.seen.lock().unwrap().last().unwrap().clone();
        let dump = serde_json::to_string(&last).unwrap();
        assert!(dump.contains("nextFireAtLocal"));
        assert!(dump.contains("check the deploy"));
    }

    #[tokio::test]
    async fn a_past_time_is_refused_with_the_server_time() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let models = ScriptedModels::new(vec![
            reply(vec![call(
                "c1",
                "schedule_followup",
                json!({"instruction": "late", "timing": {"kind": "at", "at": "1969-12-31T00:00:00Z"}}),
            )]),
            reply(vec![text("noted")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        let run = stack.console.send(&space.session_id, "go").await;
        stack.console.wait_for_status(&run, "completed").await;
        let result = serde_json::to_string(models.seen.lock().unwrap().last().unwrap()).unwrap();
        assert!(result.contains("not in the future"));
        assert!(result.contains("epoch ms"));
        let schedules = stack
            .console
            .get(&format!("/api/schedules?spaceId={}", space.id))
            .await;
        assert!(schedules.as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_wakeup_resumes_the_session_when_it_fires() {
        let stack = Stack::start().await;
        let space = stack.space().await;
        let models = ScriptedModels::new(vec![]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        stack
            .console
            .post(
                "/api/schedules",
                json!({"spaceId": space.id, "timing": {"kind": "at", "at": 1_030_000},
                       "action": {"kind": "resume_session", "sessionId": space.session_id,
                                  "prompt": "stand-up time"}}),
            )
            .await;
        stack.clock.advance(Duration::from_secs(31));
        eventually("the session to run the wake-up turn", || async {
            let transcript = stack.console.transcript(&space.session_id).await;
            let fired = transcript.iter().position(|event| {
                event["payload"]["content"]
                    .as_str()
                    .is_some_and(|p| p.contains("<schedule-fire") && p.contains("stand-up time"))
            });
            fired.is_some_and(|at| {
                transcript[at..]
                    .iter()
                    .any(|event| event["type"] == "run_completed")
            })
        })
        .await;
    }
}

#[tokio::test]
async fn a_manager_can_edit_team_work_across_sessions_and_it_can_finish_quietly() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let c = &stack.console;
    let list = format!("/api/schedules?spaceId={}", space.id);
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "schedule",
            "create_background_task",
            json!({"objective":"Check service","notification":"when_needed","timing":{"kind":"interval","seconds":60},"maxFires":1}),
        )]),
        reply(vec![text("scheduled")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    let run = c.send(&space.session_id, "set a check").await;
    c.wait_for_status(&run, "completed").await;
    let rule = c.get(&list).await[0].clone();
    let id = rule["id"].as_str().unwrap();
    assert_eq!(rule["ownerSessionId"], space.session_id);
    let url = format!("/api/schedules/{id}");
    let pause = json!({"revision":0,"change":{"kind":"pause"}});
    assert_eq!(c.patch(&url, pause.clone()).await["status"], "paused");
    assert_eq!(c.attempt(Method::PATCH, &url, pause).await.0, 409);
    stack.clock.advance(Duration::from_secs(180));
    assert_eq!(c.get(&list).await[0]["nextFireAt"], Value::Null);
    models.extend(vec![
        reply(vec![call(
            "manager",
            "schedule_update",
            json!({"scheduleId":id,"instruction":"Check across windows"}),
        )]),
        reply(vec![text("updated")]),
        reply(vec![call(
            "edit",
            "schedule_update",
            json!({"scheduleId":id,"instruction":"Check status"}),
        )]),
        reply(vec![call(
            "resume",
            "schedule_resume",
            json!({"scheduleId":id}),
        )]),
        reply(vec![text("ready")]),
        reply(vec![call(
            "quiet",
            "finish_silently",
            json!({"summary":"unchanged"}),
        )]),
    ]);
    let other = c.open_session(&space.id).await;
    let run = c
        .send(other["id"].as_str().unwrap(), "change the team check")
        .await;
    c.wait_for_status(&run, "completed").await;
    assert_eq!(c.get(&list).await[0]["status"], "paused");
    assert_eq!(
        c.get(&list).await[0]["action"]["objective"],
        "Check across windows"
    );
    let run = c.send(&space.session_id, "edit and resume").await;
    c.wait_for_status(&run, "completed").await;
    let edited = c.get(&list).await[0].clone();
    assert_eq!(edited["action"]["objective"], "Check status");
    assert_eq!(edited["nextFireAt"], 1_240_000);
    let before = c.transcript(&space.session_id).await;
    stack.clock.advance(Duration::from_secs(61));
    eventually("silent ticket", || async {
        c.get(&format!("/api/tickets?spaceId={}", space.id)).await[0]["status"] == "completed"
    })
    .await;
    assert_eq!(c.get(&list).await[0]["status"], "done");
    assert_eq!(c.transcript(&space.session_id).await, before);
    assert_eq!(models.seen.lock().unwrap().len(), 8);
}

#[tokio::test]
async fn a_silent_finish_must_be_alone_and_never_swallows_a_later_turn() {
    let stack = Stack::start().await;
    let space = stack.space().await;
    let c = &stack.console;
    let models = ScriptedModels::new(vec![
        reply(vec![
            call("quiet", "finish_silently", json!({"summary":"unchanged"})),
            call(
                "extra",
                "create_background_task",
                json!({"objective":"must not run","timing":{"kind":"now"}}),
            ),
        ]),
        reply(vec![call(
            "empty",
            "finish_silently",
            json!({"summary":" "}),
        )]),
        reply(vec![call(
            "valid",
            "finish_silently",
            json!({"summary":"unchanged"}),
        )]),
        reply(vec![text("still here")]),
    ]);
    let worker = TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    let rule = c
        .post(
            "/api/schedules",
            json!({
                "spaceId":space.id,"timing":{"kind":"at","at":1_030_000},
                "policy":{"notification":"when_needed"},
                "action":{"kind":"resume_session","sessionId":space.session_id,"prompt":"check"}
            }),
        )
        .await;
    assert_eq!(rule["ownerSessionId"], Value::Null);
    stack.clock.advance(Duration::from_secs(31));
    eventually("conditional turn settlement", || async {
        c.transcript(&space.session_id)
            .await
            .iter()
            .any(|e| e["type"] == "run_completed")
    })
    .await;
    assert_eq!(models.seen.lock().unwrap().len(), 3);
    assert_eq!(
        c.get(&format!("/api/tickets?spaceId={}", space.id)).await,
        json!([])
    );
    let run = c.send(&space.session_id, "hello").await;
    c.wait_for_status(&run, "completed").await;
    let declarations = models.declarations.lock().unwrap();
    assert!(
        declarations[0]
            .iter()
            .any(|tool| tool.name == "finish_silently")
    );
    assert!(
        !declarations[3]
            .iter()
            .any(|tool| tool.name == "finish_silently")
    );
}
