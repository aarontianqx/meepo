//! Chat events the server accepted and did not finish handling survive a restart.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use support::chat::{Chat, chat, prompt};
use support::feishu::{Say, message_event};
use support::models::{ScriptedModels, reply, text};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Stores `event` in the channel's inbox as if the server had died right after acknowledging it.
async fn leave_in_inbox(
    db: &sqlx::PgPool,
    channel_id: &str,
    message_id: &str,
    event: &str,
    received_at: i64,
) {
    sqlx::query("INSERT INTO inbound_inbox(channel_id,message_id,event,received_at,window_key,urgent,sent_at,expires_at)
 VALUES ($1,$2,$3::jsonb,$4,$2,false,$4,$4+86400000)").bind(channel_id).bind(message_id).bind(event).bind(received_at).execute(db).await.unwrap();
}
async fn inbox_rows(db: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM inbound_inbox WHERE event IS NOT NULL")
        .fetch_one(db)
        .await
        .unwrap()
}

async fn channel_id(chat: &Chat) -> String {
    let channels = chat.stack.console.get("/api/channels").await;
    channels[0]["id"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_event_left_by_a_crash_is_answered_after_the_restart() {
    let chat = chat(&[]).await;
    let channel = channel_id(&chat).await;
    let Chat {
        stack,
        feishu,
        space,
    } = chat;
    let event = message_event(&Say::dm("om_crash", "are you there?")).to_string();

    feishu.forget_connection();
    let stack = stack
        .restart_after(async |db, _| {
            leave_in_inbox(db, &channel, "om_crash", &event, 1_000_000).await
        })
        .await;
    feishu.connected().await;

    let models = ScriptedModels::new(vec![reply(vec![text("yes, still here")])]);
    let worker = support::TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    support::eventually("the replayed message to be answered", || async {
        feishu
            .cards()
            .values()
            .any(|card| card.streaming_off && card.text().contains("yes, still here"))
    })
    .await;
    assert!(prompt(&models, 0).contains("are you there?"));
    worker.stop().await;

    // Handled: nothing is left to replay on the next start.
    feishu.forget_connection();
    stack
        .restart_after(async |db, _| assert_eq!(inbox_rows(db).await, 0))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_event_too_old_to_replay_is_dropped() {
    let chat = chat(&[]).await;
    let channel = channel_id(&chat).await;
    let Chat { stack, feishu, .. } = chat;
    let event = message_event(&Say::dm("om_old", "ancient")).to_string();

    feishu.forget_connection();
    let stack = stack
        .restart_after(async |db, _| {
            leave_in_inbox(db, &channel, "om_old", &event, 1_000_000 - 2 * DAY_MS).await
        })
        .await;
    feishu.connected().await;
    // Opening the socket and replaying the inbox are concurrent startup tasks.
    support::eventually("the expired entry to be discarded", || async {
        inbox_rows(&stack.db.pool).await == 0
    })
    .await;
    feishu.forget_connection();
    stack
        .restart_after(async |db, _| assert_eq!(inbox_rows(db).await, 0))
        .await;
    assert!(feishu.cards().is_empty());
    assert!(feishu.reply_texts().iter().any(|t| t.contains("过期")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_handled_live_leaves_no_body() {
    let Chat {
        stack,
        feishu,
        space,
    } = chat(&[]).await;
    let models = ScriptedModels::new(vec![reply(vec![text("hello")])]);
    let worker = support::TestWorker::start(
        format!("ws://{}", stack.addr()),
        &space.token,
        models.provider(),
    );
    worker.connected().await;
    feishu.say(&Say::dm("om_live", "hi")).await;
    support::eventually("the answer to settle", || async {
        feishu.cards().values().any(|card| card.streaming_off)
    })
    .await;
    worker.stop().await;

    feishu.forget_connection();
    stack
        .restart_after(async |db, _| assert_eq!(inbox_rows(db).await, 0))
        .await;
}
