//! Authenticated identities, public delivery and private evidence over real worker sockets.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;

use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use support::{
    chat::{chat, prompt},
    eventually,
    feishu::{FakeFeishu, Say},
    models::{ScriptedModels, call, gated, reply, text},
};
use tokio::sync::Notify;

#[tokio::test]
async fn a_member_can_search_and_read_conversations_but_cannot_manage_the_space() {
    let c = chat(&["oc_one", "oc_two"]).await;
    let models = ScriptedModels::new(vec![
        reply(vec![text("Final date Friday")]),
        reply(vec![call(
            "first",
            "session_search",
            json!({"query":"Friday"}),
        )]),
        reply(vec![text("Nothing here")]),
        reply(vec![call(
            "next",
            "session_search",
            json!({"scope":"space","query":"Friday"}),
        )]),
        reply(vec![text("Friday")]),
    ]);
    let worker = c.worker(&models);
    worker.connected().await;
    c.feishu
        .say(&Say::mention("om_one", "oc_one", "Pick a date"))
        .await;
    c.settled_cards(1).await;
    c.feishu
        .say(&Say::mention("om_two", "oc_two", "Find it"))
        .await;
    c.settled_cards(2).await;
    assert!(!prompt(&models, 2).contains("Final date Friday"));
    let path = format!("/api/spaces/{}/retrieval", c.space.id);
    let people = c.stack.console.get(&path).await;
    let result = c
        .stack
        .console
        .post(
            &path,
            json!({"action":"link","person":people["people"][0]["id"]}),
        )
        .await;
    let reader = c
        .stack
        .console
        .as_user(result["people"][0]["member"].as_str().unwrap());
    assert_eq!(reader.get("/api/spaces").await[0]["id"], c.space.id);
    assert_eq!(
        reader
            .get(&format!("/api/sessions/{}", c.space.session_id))
            .await["spaceId"],
        c.space.id
    );
    for route in [path, format!("/api/spaces/{}/overview", c.space.id)] {
        assert_eq!(
            reader
                .attempt(reqwest::Method::GET, &route, Value::Null)
                .await
                .0,
            401
        );
    }
    assert_eq!(
        reader
            .attempt(
                reqwest::Method::POST,
                "/api/enrollments",
                json!({"spaceIds":[c.space.id],"label":"test"})
            )
            .await
            .0,
        401
    );
    c.feishu
        .say(&Say::mention("om_three", "oc_two", "Search all groups"))
        .await;
    c.settled_cards(3).await;
    assert!(prompt(&models, 4).contains("Final date Friday"));
    worker.stop().await;
}

#[tokio::test]
async fn confirmation_is_author_only_and_group_journal_never_sees_private_evidence() {
    let c = chat(&["oc_one"]).await;
    let answer = Arc::new(Notify::new());
    let models = ScriptedModels::new(vec![
        reply(vec![text("Noted")]),
        reply(vec![call(
            "private",
            "session_search",
            json!({"query":"launch"}),
        )]),
        gated(&answer, vec![text("Public answer")]),
    ]);
    let worker = c.worker(&models);
    worker.connected().await;
    c.feishu
        .say(&Say::dm("om_dm", "launch plan hidden-evidence"))
        .await;
    c.settled_cards(1).await;
    c.feishu
        .say(&Say::mention(
            "om_group",
            "oc_one",
            "查我的私聊中关于发布的讨论",
        ))
        .await;
    c.settled_cards(2).await;
    let (id, button) = share_button(&c.feishu).unwrap();
    let path = format!("/cards/{id}");
    let before = c.feishu.calls("PUT", &path).len();
    let release = c.feishu.reject_next_update(&id);
    let offer = c.stack.console.run(button["runId"].as_str().unwrap()).await;
    let sid = offer["work"]["turnRef"]["sessionId"].as_str().unwrap();
    for (sender, status, feedback) in [
        ("ou_other", "warning", "仅原提问者"),
        ("ou_user", "success", "正在生成"),
        ("ou_user", "warning", "无需重复点击"),
    ] {
        let toast = c.feishu.press(sender, button.clone(), None).await.unwrap();
        assert_eq!(toast["toast"]["type"], status, "{toast}");
        assert!(
            toast["toast"]["content"]
                .as_str()
                .unwrap()
                .contains(feedback)
        );
    }
    eventually("the platform to receive the edit", || async {
        c.feishu.calls("PUT", &path).len() == before + 1
    })
    .await;
    // Allow the model to answer only after the edit is in flight. The reply
    // must settle before the edit returns or its five-second timeout fires.
    answer.notify_one();
    tokio::time::timeout(Duration::from_secs(3), c.settled_cards(3))
        .await
        .unwrap();
    release.notify_one();
    assert!(share_button(&c.feishu).is_some());
    let replay = c.feishu.press("ou_user", button, None).await.unwrap();
    assert!(
        replay["toast"]["content"]
            .as_str()
            .unwrap()
            .contains("无需重复点击")
    );
    assert!(prompt(&models, 2).contains("hidden-evidence"));
    let transcript = format!("{:?}", c.stack.console.transcript(sid).await);
    assert!(transcript.contains("Public answer"));
    assert!(!transcript.contains("hidden-evidence"));
    assert!(!transcript.contains("session_search"));
    assert_eq!(models.seen.lock().unwrap().len(), 3);
    worker.stop().await;

    // Only the edit survives a restart. Even past expiry the consumed offer
    // must say confirmed, and must never enqueue a second publication.
    let stack = c.stack.restart_after(async |_, _| {}).await;
    stack.clock.advance(Duration::from_secs(901));
    eventually("the original offer to show confirmation", || async {
        c.feishu.cards()[&id].text() == "✓ 已确认分享"
    })
    .await;
    assert!(share_button(&c.feishu).is_none());
    let calls = c.feishu.calls("PUT", &path);
    assert_eq!(calls.len(), before + 2);
    assert!(calls[before + 1].body["sequence"].as_u64() > calls[before].body["sequence"].as_u64());
    assert_eq!(c.feishu.cards().len(), 3);
    assert_eq!(
        stack
            .console
            .get(&format!("/api/sessions/{sid}/runs"))
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

fn share_button(feishu: &FakeFeishu) -> Option<(String, Value)> {
    feishu.cards().into_iter().find_map(|(id, card)| {
        let data = card
            .updates
            .last()
            .map(|u| &u["card"]["data"])
            .unwrap_or(&card.created["data"]);
        let body: Value = serde_json::from_str(data.as_str()?).ok()?;
        body["body"]["elements"]
            .as_array()?
            .iter()
            .find(|e| e["value"]["action"] == "share_private")
            .map(|e| (id, e["value"].clone()))
    })
}

#[tokio::test]
async fn an_unused_offer_expires_in_place_without_a_model_request() {
    let c = chat(&["oc_one"]).await;
    let models = ScriptedModels::new(vec![]);
    let worker = c.worker(&models);
    worker.connected().await;
    c.feishu
        .say(&Say::mention("om_expire", "oc_one", "查一下我的私聊"))
        .await;
    c.settled_cards(1).await;
    let (id, button) = share_button(&c.feishu).unwrap();
    c.stack.clock.advance(Duration::from_secs(900));
    eventually("the original offer to expire", || async {
        c.feishu.cards()[&id].text().contains("已过期")
    })
    .await;
    assert!(share_button(&c.feishu).is_none());
    assert_eq!(c.feishu.cards().len(), 1);
    let replay = c.feishu.press("ou_user", button, None).await.unwrap();
    assert!(
        replay["toast"]["content"]
            .as_str()
            .unwrap()
            .contains("已超过")
    );
    assert!(models.seen.lock().unwrap().is_empty());
    worker.stop().await;
}

#[tokio::test]
async fn interleaved_senders_cannot_borrow_the_first_senders_authority() {
    let c = chat(&["oc_one"]).await;
    let gate = Arc::new(Notify::new());
    let models = ScriptedModels::new(vec![
        gated(&gate, vec![text("first")]),
        reply(vec![text("second")]),
        reply(vec![text("third")]),
    ]);
    let worker = c.worker(&models);
    worker.connected().await;
    for (id, sender) in [
        ("om_1", "ou_user"),
        ("om_2", "ou_user"),
        ("om_3", "ou_other"),
    ] {
        let mut s = Say::mention(id, "oc_one", id);
        s.thread_id = Some("thread");
        s.sender = sender;
        c.feishu.say(&s).await;
        if id == "om_1" {
            support::eventually("first request in flight", || async {
                !models.seen.lock().unwrap().is_empty()
            })
            .await;
        }
    }
    support::eventually("three inputs queued", || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM runs WHERE session_id IS NOT NULL")
            .fetch_one(&c.stack.db.pool)
            .await
            .unwrap()
            == 3
    })
    .await;
    gate.notify_one();
    c.settled_cards(2).await;
    assert!(prompt(&models, 1).contains("om_2"));
    assert!(!prompt(&models, 1).contains("om_3"));
    assert!(prompt(&models, 2).contains("om_3"));
    worker.stop().await;
}
