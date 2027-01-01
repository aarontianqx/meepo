//! The Feishu channel against a fake platform: messages in, turns, streaming cards out.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use std::sync::Arc;

use serde_json::json;
use support::feishu::{APP_ID, FakeFeishu, Say};
use support::models::{ScriptedModels, gated, reply, text};
use support::{Stack, TestWorker, eventually};
use tokio::sync::Notify;

/// A server with one space and a Feishu channel bound to `chats`; the long connection is up.
async fn channel_stack(chats: &[&str]) -> (Stack, FakeFeishu, support::Space, String) {
    let feishu = FakeFeishu::start().await;
    let stack = Stack::start_with_feishu(feishu.base_url()).await;
    let space = stack.space().await;
    let channel = stack
        .console
        .post(
            "/api/channels",
            json!({"type": "feishu", "name": "bot", "appId": APP_ID, "appSecret": "shh",
                "spaceId": space.id, "allowedOpenIds": [], "boundChatIds": chats}),
        )
        .await;
    // These channel tests also inspect the participant's own conversation via the Console.
    sqlx::query("INSERT INTO external_identities(issuer,subject,principal,proof) VALUES($1,'ou_user','admin','fixture')")
        .bind(format!("im/feishu/{APP_ID}")).execute(&stack.db.pool).await.unwrap();
    feishu.connected().await;
    let channel_id = channel["id"].as_str().unwrap().to_owned();
    (stack, feishu, space, channel_id)
}

mod private_chat {
    use super::*;

    #[tokio::test]
    async fn direct_replies_quote_their_input_and_scheduled_cards_have_no_parent() {
        let (stack, feishu, space, _) = channel_stack(&[]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![text("greeting")]),
            reply(vec![support::models::call(
                "c1",
                "schedule_followup",
                json!({
                    "instruction":"report", "scope":"window", "maxFires":1,
                    "timing":{"kind":"at","at":"1970-01-01T01:00:00+00:00"}
                }),
            )]),
            reply(vec![text("scheduled")]),
            reply(vec![text("weekly summary")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        for (id, message, answer) in [
            ("om_start", "hello", "greeting"),
            ("om_request", "remind me", "scheduled"),
        ] {
            feishu.say(&Say::dm(id, message)).await;
            eventually(answer, || async {
                feishu
                    .cards()
                    .values()
                    .any(|c| c.streaming_off && c.text().contains(answer))
            })
            .await;
        }
        stack.clock.advance(std::time::Duration::from_secs(2601));
        eventually("scheduled delivery", || async {
            feishu
                .cards()
                .values()
                .any(|c| c.streaming_off && c.text().contains("weekly summary"))
        })
        .await;
        assert_eq!(
            feishu
                .card_replies()
                .into_iter()
                .map(|(_, id, _)| id)
                .collect::<Vec<_>>(),
            ["om_start", "om_request"]
        );
        let sent: Vec<_> = feishu
            .calls("POST", "/open-apis/im/v1/messages")
            .into_iter()
            .filter(|c| !c.path.contains("/reply") && c.body["msg_type"] == "interactive")
            .collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].body["receive_id"], "oc_dm");
        let body: serde_json::Value =
            serde_json::from_str(sent[0].body["content"].as_str().unwrap()).unwrap();
        assert!(
            feishu.cards()[body["data"]["card_id"].as_str().unwrap()]
                .text()
                .contains("weekly summary")
        );
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_message_becomes_a_turn_and_its_answer_streams_into_a_card() {
        let (stack, feishu, space, _) = channel_stack(&[]).await;
        let models = ScriptedModels::new(vec![reply(vec![text("hello feishu")])]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        feishu.say(&Say::dm("om_1", "hi there")).await;

        eventually("the answer card to settle", || async {
            feishu
                .cards()
                .values()
                .any(|card| card.streaming_off && card.text().contains("hello feishu"))
        })
        .await;
        let replies = feishu.card_replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].1, "om_1");
        assert_eq!(replies[0].2["reply_in_thread"], false);
        let card = &feishu.cards()[&replies[0].0];
        assert!(!card.has_stop_button());
        assert!(card.sequences.windows(2).all(|pair| pair[0] < pair[1]));
        // The prompt carries who said it and where.
        let prompt = format!("{:?}", models.seen.lock().unwrap()[0]);
        assert!(prompt.contains("User ou_user"), "{prompt}");
        assert!(prompt.contains("hi there"), "{prompt}");
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_long_queue_and_restart_do_not_reset_delivery_or_repeat_a_reply() {
        for expire in [false, true] {
            let (stack, feishu, space, _) = channel_stack(&[]).await;
            let retry = feishu.reject_next_update("*");
            feishu.say(&Say::dm("om_wait", "wait for worker")).await;
            eventually("queued notice", || async {
                !feishu.reply_texts().is_empty()
            })
            .await;
            stack
                .clock
                .advance(std::time::Duration::from_secs(25 * 3600));
            let models = ScriptedModels::new(vec![reply(vec![text("delayed")])]);
            let worker = TestWorker::start(
                format!("ws://{}", stack.addr()),
                &space.token,
                models.provider(),
            );
            eventually("the original reply", || async {
                feishu.card_replies().len() == 1
            })
            .await;
            let list = stack
                .console
                .get(&format!(
                    "/api/sessions?spaceId={}&source=private",
                    space.id
                ))
                .await;
            let path = format!(
                "/api/sessions/{}/runs",
                list["items"][0]["id"].as_str().unwrap()
            );
            retry.notify_one();
            eventually("durable retry", || async {
                let runs = stack.console.get(&path).await;
                runs[0]["deliveryError"] == "platform_unavailable"
                    && runs[0]["status"] == "completed"
            })
            .await;
            worker.stop().await;
            feishu.forget_connection();
            stack
                .clock
                .advance(std::time::Duration::from_secs(if expire {
                    72 * 3600
                } else {
                    10
                }));
            let stack = stack.restart_after(async |_, _| {}).await;
            feishu.connected().await;
            eventually("delivery result", || async {
                let runs = stack.console.get(&path).await;
                if expire {
                    runs[0]["delivery"] == "failed" && runs[0]["deliveryError"] == "expired"
                } else {
                    runs[0]["delivery"] == "delivered"
                }
            })
            .await;
            assert_eq!(feishu.card_replies().len(), 1);
            assert_eq!(models.seen.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn the_same_message_delivered_twice_runs_once() {
        let (stack, feishu, space, _) = channel_stack(&[]).await;
        let models = ScriptedModels::new(vec![]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        feishu.say(&Say::dm("om_1", "once")).await;
        feishu.say(&Say::dm("om_1", "once")).await;
        eventually("the card to settle", || async {
            feishu.cards().values().any(|card| card.streaming_off)
        })
        .await;

        assert_eq!(models.seen.lock().unwrap().len(), 1);
        assert_eq!(feishu.card_replies().len(), 1);
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_message_with_no_worker_online_is_queued_and_the_chat_is_told() {
        let (stack, feishu, space, _) = channel_stack(&[]).await;

        feishu.say(&Say::dm("om_1", "anyone?")).await;
        eventually("the notice", || async {
            feishu
                .reply_texts()
                .iter()
                .any(|text| text.contains("没有可接收任务的 Worker"))
        })
        .await;

        let models = ScriptedModels::new(vec![reply(vec![text("late answer")])]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        eventually("the queued message to be answered", || async {
            feishu
                .cards()
                .values()
                .any(|card| card.streaming_off && card.text().contains("late answer"))
        })
        .await;
        worker.stop().await;
    }

    #[tokio::test]
    async fn new_ends_the_context_and_the_next_message_starts_clean() {
        let (stack, feishu, space, _) = channel_stack(&[]).await;
        let models = ScriptedModels::new(vec![]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        feishu.say(&Say::dm("om_1", "remember the number 42")).await;
        eventually("the first answer", || async {
            feishu.cards().values().any(|card| card.streaming_off)
        })
        .await;
        feishu.say(&Say::dm("om_2", "/new")).await;
        eventually("the confirmation", || async {
            feishu
                .reply_texts()
                .iter()
                .any(|text| text.contains("已关闭当前会话"))
        })
        .await;
        feishu.say(&Say::dm("om_3", "what number?")).await;
        eventually("the second answer", || async {
            feishu.card_replies().len() == 2
        })
        .await;

        let second = format!("{:?}", models.seen.lock().unwrap()[1]);
        assert!(
            !second.contains("42"),
            "the new session still sees the old one: {second}"
        );
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_type_nobody_can_read_gets_a_notice_instead_of_a_turn() {
        let (_stack, feishu, _space, _) = channel_stack(&[]).await;
        let mut sticker = Say::dm("om_1", "");
        sticker.message_type = "sticker";
        sticker.content = Some("{}".to_owned());
        feishu.say(&sticker).await;
        eventually("the notice", || async {
            feishu
                .reply_texts()
                .iter()
                .any(|text| text.contains("暂不支持「sticker」"))
        })
        .await;
    }
}

mod group_chat {
    use super::*;

    #[tokio::test]
    async fn console_chooses_delivery_per_turn_and_only_publishes_the_final_answer() {
        let (stack, feishu, space, _) = channel_stack(&["oc_group"]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![text("starting point")]),
            reply(vec![text("internal observation")]),
            reply(vec![
                text("private draft"),
                support::models::call("c1", "ls", json!({"path":"."})),
            ]),
            reply(vec![text("published answer")]),
            reply(vec![text("another local answer")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        feishu
            .say(&Say::mention("om_root", "oc_group", "start"))
            .await;
        eventually("thread", || async {
            feishu.cards().values().any(|c| c.streaming_off)
        })
        .await;
        let page = stack
            .console
            .get(&format!("/api/sessions?spaceId={}&source=thread", space.id))
            .await;
        let session = page["items"][0]["id"].as_str().unwrap();
        let url = format!("/api/sessions/{session}/mailbox");
        for body in [
            json!({"content":"check first"}),
            json!({"content":"share","syncReply":true}),
            json!({"content":"continue"}),
        ] {
            let posted = stack.console.post(&url, body.clone()).await;
            let run = posted["run"]["id"].as_str().unwrap();
            stack.console.wait_for_status(run, "completed").await;
            if body["syncReply"] == true {
                eventually("published once", || async {
                    stack.console.run(run).await["delivery"] == "delivered"
                })
                .await;
            } else {
                assert!(stack.console.run(run).await["delivery"].is_null());
            }
        }
        let replies = feishu.card_replies();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[1].1, "om_root");
        assert_eq!(replies[1].2["reply_in_thread"], true);
        let cards = feishu.cards();
        let answer = cards[&replies[1].0].text();
        assert!(answer.contains("published answer"), "{answer}");
        assert!(!answer.contains("private draft"));
        assert_eq!(cards.len(), 2);
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_mention_opens_a_thread_whose_first_card_is_the_answer() {
        let (stack, feishu, space, _) = channel_stack(&["oc_group"]).await;
        let models = ScriptedModels::new(vec![reply(vec![text("thread answer")])]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        feishu
            .say(&Say::mention("om_g1", "oc_group", "summarize"))
            .await;

        eventually("the thread card to carry the answer", || async {
            feishu
                .cards()
                .values()
                .any(|card| card.streaming_off && card.text().contains("thread answer"))
        })
        .await;
        // One card in the chat: the "processing" card that opened the thread became the answer.
        let replies = feishu.card_replies();
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(replies[0].1, "om_g1");
        assert_eq!(replies[0].2["reply_in_thread"], true);
        // The mention itself is not in the prompt.
        let prompt = format!("{:?}", models.seen.lock().unwrap()[0]);
        assert!(
            prompt.contains("summarize") && !prompt.contains("@Meepo"),
            "{prompt}"
        );
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_group_that_is_not_bound_is_ignored() {
        let (_stack, feishu, _space, _) = channel_stack(&["oc_other"]).await;
        feishu
            .say(&Say::mention("om_g1", "oc_group", "hello"))
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert!(feishu.replies().is_empty());
        assert!(feishu.cards().is_empty());
    }

    #[tokio::test]
    async fn mute_and_short_compaction_preserve_background_without_extra_model_requests() {
        let (stack, feishu, space, _) = channel_stack(&["oc_group"]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![text("first")]),
            reply(vec![text("resumed")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        feishu
            .say(&Say::mention("om_g1", "oc_group", "start"))
            .await;
        eventually("initial card", || async {
            feishu.cards().values().any(|card| card.streaming_off)
        })
        .await;
        for (id, body) in [
            ("om_g2", "/mute"),
            ("om_g3", "passive evidence"),
            ("om_g4", "/compact keep decisions"),
        ] {
            let mut m = Say::mention(id, "oc_group", body);
            m.mention_bot = false;
            m.thread_id = Some("omt_om_g1");
            feishu.say(&m).await;
        }
        eventually("short history notice", || async {
            feishu
                .cards()
                .values()
                .any(|c| c.streaming_off && c.text().contains("没有需要压缩"))
        })
        .await;
        assert_eq!(models.seen.lock().unwrap().len(), 1);
        let mut ask = Say::mention("om_g5", "oc_group", "current question");
        ask.thread_id = Some("omt_om_g1");
        feishu.say(&ask).await;
        eventually("explicit wake", || async {
            feishu
                .cards()
                .values()
                .any(|c| c.streaming_off && c.text().contains("resumed"))
        })
        .await;
        let request = format!("{:?}", models.seen.lock().unwrap()[1].last());
        assert_eq!(request.matches("passive evidence").count(), 1);
        assert!(request.contains("current question"));
        assert!(!request.contains("keep decisions"));
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_follow_up_in_the_thread_needs_no_mention() {
        let (stack, feishu, space, _) = channel_stack(&["oc_group"]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![text("first")]),
            reply(vec![text("second")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        feishu
            .say(&Say::mention("om_g1", "oc_group", "start"))
            .await;
        eventually("the first answer", || async {
            feishu.cards().values().any(|card| card.streaming_off)
        })
        .await;
        let mut follow_up = Say::mention("om_g2", "oc_group", "and then");
        follow_up.mention_bot = false;
        follow_up.sender = "ou_other";
        follow_up.thread_id = Some("omt_om_g1");
        feishu.say(&follow_up).await;

        eventually("the follow-up answer", || async {
            feishu
                .cards()
                .values()
                .any(|card| card.streaming_off && card.text().contains("second"))
        })
        .await;
        {
            let systems = models.systems.lock().unwrap();
            assert_eq!(systems[0], systems[1]);
            assert!(systems[1].contains(r#""anchor_message_id":"om_g1""#));
            let seen = models.seen.lock().unwrap();
            let Some(meepo_agent::Message::User { parts }) = seen[1].last() else {
                panic!("missing follow-up")
            };
            assert!(matches!(&parts[0], meepo_agent::Part::Text {text}
                if text.contains(r#"open_id="ou_other" message_id="om_g2""#) && !text.contains("om_g1")));
        }
        worker.stop().await;
    }
}

mod stop_button {
    use super::*;

    #[tokio::test]
    async fn a_group_participant_stops_the_window_and_a_stale_button_cannot_stop_new_work() {
        let (stack, feishu, space, _) = channel_stack(&["oc_group"]).await;
        let gate = Arc::new(Notify::new());
        let models = ScriptedModels::new(vec![
            gated(&Arc::new(Notify::new()), vec![text("never shown")]),
            gated(&gate, vec![text("fresh")]),
        ]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;
        feishu
            .say(&Say::mention("om_start", "oc_group", "start"))
            .await;
        eventually("active thread", || async {
            models.seen.lock().unwrap().len() == 1
        })
        .await;
        let sessions = stack
            .console
            .get(&format!("/api/sessions?spaceId={}&source=thread", space.id))
            .await;
        let session = sessions["items"][0]["id"].as_str().unwrap();
        let path = format!("/api/sessions/{session}/runs");
        let first = stack.console.get(&path).await[0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        eventually("a stop button before the model emits any text", || async {
            feishu.card_replies().len() == 1
                && feishu
                    .cards()
                    .values()
                    .any(|card| card.has_stop_button() && card.text().contains("正在处理"))
        })
        .await;
        let stop = feishu.stop_button(&first);
        let follow = |id, time| Say {
            thread_id: Some("omt_om_start"),
            sender: "ou_other",
            at_ms: time,
            ..Say::mention(id, "oc_group", "more")
        };
        feishu.say(&follow("om_queued", 999_900)).await;
        eventually("second user's queued run", || async {
            stack.console.get(&path).await.as_array().unwrap().len() == 2
        })
        .await;
        feishu
            .press_stop_in(&stop, "ou_other", "oc_elsewhere")
            .await;
        assert_eq!(stack.console.status(&first).await, "running");
        feishu.press_stop_in(&stop, "ou_other", "oc_group").await;
        eventually("both cancelled", || async {
            stack
                .console
                .get(&path)
                .await
                .as_array()
                .unwrap()
                .iter()
                .all(|r| {
                    if r["id"] == first {
                        r["status"] == "failed"
                    } else {
                        r["status"] == "dropped"
                    }
                })
        })
        .await;
        feishu.say(&follow("om_fresh", 1_000_100)).await;
        eventually("fresh work", || async {
            models.seen.lock().unwrap().len() == 2
        })
        .await;
        feishu.press_stop_in(&stop, "ou_other", "oc_group").await;
        gate.notify_one();
        eventually("fresh card settles", || async {
            feishu
                .cards()
                .values()
                .any(|card| card.streaming_off && card.text().contains("fresh"))
        })
        .await;
        worker.stop().await;
    }

    #[tokio::test]
    async fn only_the_owner_of_a_private_window_can_stop_its_run() {
        let (stack, feishu, space, _) = channel_stack(&[]).await;
        let gate = Arc::new(Notify::new());
        let models = ScriptedModels::new(vec![gated(&gate, vec![text("never shown")])]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        feishu.say(&Say::dm("om_1", "long task")).await;
        eventually("the run to start", || async {
            models.seen.lock().unwrap().len() == 1
        })
        .await;
        let sessions = stack
            .console
            .get(&format!("/api/sessions?spaceId={}", space.id))
            .await;
        let run_id = {
            let session = sessions["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|session| session["channelId"].is_string())
                .unwrap();
            let transcript = stack
                .console
                .transcript(session["id"].as_str().unwrap())
                .await;
            transcript
                .iter()
                .find_map(|event| event["runId"].as_str().map(str::to_owned))
                .unwrap()
        };

        eventually("a stop button before the model emits any text", || async {
            feishu.card_replies().len() == 1
                && feishu
                    .cards()
                    .values()
                    .any(|card| card.has_stop_button() && card.text().contains("正在处理"))
        })
        .await;
        let stop = feishu.stop_button(&run_id);
        feishu.press_stop_in(&stop, "ou_stranger", "oc_dm").await;
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert_eq!(stack.console.status(&run_id).await, "running");

        feishu.press_stop_in(&stop, "ou_user", "oc_dm").await;
        stack.console.wait_for_status(&run_id, "failed").await;
        eventually("the card to say it stopped", || async {
            feishu.cards().values().any(|card| {
                card.streaming_off && !card.has_stop_button() && card.text().contains("已停止")
            })
        })
        .await;
        worker.stop().await;
    }
}

#[tokio::test]
async fn a_topic_post_activates_only_for_a_linked_manager_and_controls_stay_out_of_the_model() {
    let c = support::chat::chat(&[]).await;
    let models = ScriptedModels::new(vec![reply(vec![text("ready")]), reply(vec![text("hello")])]);
    let worker = c.worker(&models);
    worker.connected().await;
    c.feishu.say(&Say::dm("om_dm", "hello")).await;
    c.settled_cards(1).await;

    let post = |id, cmd| {
        let mut m = Say::mention(id, "oc_group", "");
        m.thread_id = Some("omt_topic");
        m.message_type = "post";
        m.content = Some(
            json!({"title":"","content":[[
                {"tag":"at","user_id":"@_user_1"},{"tag":"text","text":cmd}
            ]]})
            .to_string(),
        );
        m
    };
    c.feishu.say(&post("om_denied", " /activate")).await;
    eventually("denied activation", || async {
        c.feishu
            .reply_texts()
            .iter()
            .any(|s| s.contains("未能启用"))
    })
    .await;
    let console = &c.stack.console;
    let path = format!("/api/spaces/{}", c.space.id);
    let members = console.get(&format!("{path}/members")).await;
    let link = format!("{path}/retrieval");
    let people = console.get(&link).await;
    console.post(&link,json!({"action":"link","person":people["people"][0]["id"],"member":members[0]["userId"]})).await;
    for (index, (id, cmd, answer)) in [
        ("om_allow", " /activate", "本群已启用"),
        ("om_repeat", " /activate", "本群已启用"),
        ("om_new", " /new", "话题内不支持"),
        ("om_info", " /info", "当前窗口没有"),
        ("om_stop", " /stop", "当前没有执行中"),
    ]
    .into_iter()
    .enumerate()
    {
        c.feishu.say(&post(id, cmd)).await;
        eventually("command response", || async {
            c.feishu
                .reply_texts()
                .get(index + 1)
                .is_some_and(|s| s.contains(answer))
        })
        .await;
    }
    assert_eq!(
        console.get("/api/channels").await[0]["boundChatIds"],
        json!(["oc_group"])
    );
    assert_eq!(models.seen.lock().unwrap().len(), 1);
    assert!(
        c.feishu
            .replies()
            .iter()
            .filter(|(_, body)| body["msg_type"] == "text")
            .all(|(_, body)| body["reply_in_thread"] == true)
    );
    c.feishu.say(&post("om_ask", " hello")).await;
    c.settled_cards(2).await;
    assert_eq!(models.seen.lock().unwrap().len(), 2);
    worker.stop().await;
}
