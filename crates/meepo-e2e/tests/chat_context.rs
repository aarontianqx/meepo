//! What the agent learns about its chat besides the message addressed to it: quoted messages,
//! the history of a thread it joins, the main stream around its trigger, other bots' messages,
//! the limits of offline recovery, and images.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use std::io::Cursor;

use serde_json::json;
use support::chat::{Chat, bind, chat, prompt};
use support::feishu::{APP_ID, BOT_OPEN_ID, DEFAULT_SENT_AT_MS, FakeFeishu, Say, Seed, Sender};
use support::models::{ScriptedModels, reply, text};
use support::{Stack, TestWorker, eventually};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

fn bot_mention() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![("@_user_1", "Meepo", BOT_OPEN_ID)]
}

mod quoted_messages {
    use super::*;

    #[tokio::test]
    async fn the_quoted_message_travels_with_the_turn() {
        let chat = chat(&[]).await;
        chat.feishu.seed(&Seed::user(
            "om_parent",
            "oc_dm",
            "ou_other",
            "the original question",
        ));
        let models = ScriptedModels::new(vec![reply(vec![text("answer")])]);
        let worker = chat.worker(&models);
        worker.connected().await;

        let mut say = Say::dm("om_1", "what about this?");
        say.parent_id = Some("om_parent");
        chat.feishu.say(&say).await;
        chat.settled_cards(1).await;

        let seen = prompt(&models, 0);
        assert!(seen.contains("quoted_message"), "{seen}");
        assert!(seen.contains("the original question"), "{seen}");
        assert!(seen.contains("User ou_other"), "{seen}");
        assert!(seen.contains("what about this?"), "{seen}");
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_quote_from_another_chat_is_left_out() {
        let chat = chat(&[]).await;
        chat.feishu.seed(&Seed::user(
            "om_parent",
            "oc_elsewhere",
            "ou_other",
            "private words",
        ));
        let models = ScriptedModels::new(vec![reply(vec![text("answer")])]);
        let worker = chat.worker(&models);
        worker.connected().await;

        let mut say = Say::dm("om_1", "hello");
        say.parent_id = Some("om_parent");
        chat.feishu.say(&say).await;
        chat.settled_cards(1).await;

        let seen = prompt(&models, 0);
        assert!(!seen.contains("private words"), "{seen}");
        assert!(seen.contains("hello"), "{seen}");
        worker.stop().await;
    }
}

mod thread_history {
    use super::*;

    #[tokio::test]
    async fn a_session_joining_a_thread_reads_what_was_said_there() {
        let chat = chat(&["oc_group"]).await;
        let earlier = DEFAULT_SENT_AT_MS - 10 * MINUTE_MS;
        for (id, sender, body, at) in [
            ("om_t1", Sender::User("ou_ann"), "earlier question", earlier),
            (
                "om_t2",
                Sender::App(APP_ID),
                "earlier answer",
                earlier + MINUTE_MS,
            ),
            (
                "om_t3",
                Sender::App("cli_other"),
                "build finished",
                earlier + 2 * MINUTE_MS,
            ),
        ] {
            chat.feishu.seed(&Seed {
                sender,
                at_ms: at,
                thread_id: Some("omt_t"),
                root_id: Some("om_root"),
                ..Seed::user(id, "oc_group", "", body)
            });
        }
        let models = ScriptedModels::new(vec![reply(vec![text("joined")])]);
        let worker = chat.worker(&models);
        worker.connected().await;

        let mut say = Say::mention("om_t4", "oc_group", "and now?");
        say.thread_id = Some("omt_t");
        chat.feishu.say(&say).await;
        chat.settled_cards(1).await;

        let seen = prompt(&models, 0);
        assert!(seen.contains("earlier question"), "{seen}");
        assert!(seen.contains("User ou_ann"), "{seen}");
        // The agent's own words come back as its own.
        assert!(
            seen.contains("assistant_message") && seen.contains("earlier answer"),
            "{seen}"
        );
        assert!(
            seen.contains("build finished") && seen.contains("cli_other (bot)"),
            "{seen}"
        );
        assert!(seen.contains("and now?"), "{seen}");
        worker.stop().await;
    }
}

mod main_stream {
    use super::*;

    #[tokio::test]
    async fn a_new_session_reads_the_window_after_the_last_reset() {
        let chat = chat(&["oc_group"]).await;
        let now = DEFAULT_SENT_AT_MS;
        let said = |id, open_id, body, ago_ms: i64| Seed {
            at_ms: now - ago_ms,
            ..Seed::user(id, "oc_group", open_id, body)
        };
        chat.feishu
            .seed(&said("om_a", "ou_ann", "ancient history", 3 * HOUR_MS));
        chat.feishu
            .seed(&said("om_b", "ou_ann", "before the reset", 30 * MINUTE_MS));
        chat.feishu.seed(&Seed {
            mentions: bot_mention(),
            ..said("om_c", "ou_ann", "@_user_1 /new", 20 * MINUTE_MS)
        });
        chat.feishu
            .seed(&said("om_d", "ou_bob", "the deploy is red", 10 * MINUTE_MS));
        chat.feishu.seed(&Seed {
            thread_id: Some("omt_x"),
            root_id: Some("om_d"),
            ..said("om_e", "ou_cat", "a side thread remark", 5 * MINUTE_MS)
        });
        let models = ScriptedModels::new(vec![reply(vec![text("looking")])]);
        let worker = chat.worker(&models);
        worker.connected().await;

        chat.feishu
            .say(&Say::mention("om_t", "oc_group", "can you check?"))
            .await;
        chat.settled_cards(1).await;

        let seen = prompt(&models, 0);
        assert!(seen.contains("the deploy is red"), "{seen}");
        assert!(seen.contains("User ou_bob"), "{seen}");
        for left_out in [
            "ancient history",
            "before the reset",
            "a side thread remark",
        ] {
            assert!(!seen.contains(left_out), "{left_out} leaked: {seen}");
        }
        assert!(seen.contains("can you check?"), "{seen}");
        worker.stop().await;
    }
}

mod other_bots {
    use super::*;

    #[tokio::test]
    async fn what_a_bot_says_in_a_running_thread_reaches_the_next_turn() {
        let chat = chat(&["oc_group"]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![text("first")]),
            reply(vec![text("second")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;
        chat.feishu
            .say(&Say::mention("om_g1", "oc_group", "start"))
            .await;
        chat.settled_cards(1).await;

        let mut bot = Say::mention("om_b1", "oc_group", "rollout finished");
        bot.mention_bot = false;
        bot.from_bot = true;
        bot.sender = "ou_other_bot";
        bot.thread_id = Some("omt_om_g1");
        chat.feishu.say(&bot).await;
        // The bot's message alone starts nothing.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(models.seen.lock().unwrap().len(), 1);

        let mut follow_up = Say::mention("om_g2", "oc_group", "what happened?");
        follow_up.mention_bot = false;
        follow_up.thread_id = Some("omt_om_g1");
        chat.feishu.say(&follow_up).await;
        chat.settled_cards(2).await;

        let seen = prompt(&models, 1);
        assert!(seen.contains("rollout finished"), "{seen}");
        assert!(seen.contains("(bot)"), "{seen}");
        assert!(seen.contains("what happened?"), "{seen}");
        worker.stop().await;
    }
}

mod recovery {
    use super::*;

    #[tokio::test]
    async fn startup_does_not_replay_unreceived_mentions() {
        let feishu = FakeFeishu::start().await;
        let stack = Stack::start_with_feishu(feishu.base_url()).await;
        let space = stack.space().await;
        // The server's clock reads 1000 s; the message is a little older.
        feishu.seed(&Seed {
            at_ms: 990_000,
            mentions: bot_mention(),
            ..Seed::user("om_missed", "oc_group", "ou_ann", "@_user_1 missed you")
        });
        let models = ScriptedModels::new(vec![reply(vec![text("sorry for the delay")])]);
        let worker = TestWorker::start(
            format!("ws://{}", stack.addr()),
            &space.token,
            models.provider(),
        );
        worker.connected().await;

        bind(&stack, &feishu, &space, &["oc_group"]).await;

        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert!(feishu.calls("GET", "/im/v1/messages").is_empty());
        assert!(models.seen.lock().unwrap().is_empty());
        worker.stop().await;
    }
}

mod attachments {
    use super::*;

    #[tokio::test]
    async fn a_later_turn_can_download_and_reuse_a_file() {
        let feishu = FakeFeishu::start().await;
        let stack = Stack::start_with_feishu(feishu.base_url()).await;
        let space = stack.space().await;
        bind(&stack, &feishu, &space, &[]).await;
        let chat = Chat {
            stack,
            feishu,
            space,
        };
        let resource = meepo_protocol::dispatch::Attachment {
            message_id: "om_file".into(),
            file_key: "file_1".into(),
            kind: meepo_protocol::dispatch::MediaKind::File,
            file_name: None,
        };
        let fetch = |id| {
            support::models::call(
                id,
                "download_attachment",
                json!({"id":resource.reference()}),
            )
        };
        let models = ScriptedModels::new(vec![
            reply(vec![text("received")]),
            reply(vec![fetch("c1")]),
            reply(vec![fetch("c2")]),
            reply(vec![text("read")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;
        let bytes = br#"{"data":"private contents"}"#;
        chat.feishu
            .add_resource("file_1", bytes.to_vec(), "application/json");
        let mut say = Say::dm("om_file", "");
        say.message_type = "file";
        say.content = Some(json!({"file_key":"file_1","file_name":"../数据.json"}).to_string());
        chat.feishu.say(&say).await;
        chat.settled_cards(1).await;
        let seen = prompt(&models, 0);
        assert!(
            seen.contains("download_attachment id=") && seen.contains("数据.json"),
            "{seen}"
        );
        assert!(!seen.contains("private contents"));
        fn find(dir: &std::path::Path) -> Option<Vec<u8>> {
            std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    find(&path)
                } else if entry.file_name() == "数据.json" {
                    std::fs::read(path).ok()
                } else {
                    None
                }
            })
        }
        assert!(find(worker.data_dir()).is_none());
        chat.feishu
            .say(&Say::dm("om_again", "please read it"))
            .await;
        chat.settled_cards(2).await;
        assert_eq!(find(worker.data_dir()).unwrap(), bytes);
        assert_eq!(
            chat.feishu.calls("GET", "/om_file/resources/file_1").len(),
            1
        );
        worker.stop().await;
    }
    fn png() -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::RgbImage::new(4, 4)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn image_message(chat: &Chat, id: &'static str) -> Say<'static> {
        chat.feishu.add_resource("img_1", png(), "image/png");
        let mut say = Say::dm(id, "");
        say.message_type = "image";
        say.content = Some(json!({ "image_key": "img_1" }).to_string());
        say
    }

    #[tokio::test]
    async fn a_picture_reaches_a_model_that_can_see() {
        let chat = chat(&[]).await;
        let models = ScriptedModels::new(vec![reply(vec![text("nice picture")])]);
        let worker = chat.worker(&models);
        worker.connected().await;

        chat.feishu.say(&image_message(&chat, "om_img")).await;
        chat.settled_cards(1).await;

        let seen = prompt(&models, 0);
        assert!(seen.contains("Image {"), "no image part: {seen}");
        assert!(seen.contains("Image original:"), "{seen}");
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_model_without_image_input_is_told_so_instead() {
        let feishu = FakeFeishu::start().await;
        let stack = Stack::start_with_feishu(feishu.base_url()).await;
        let space = stack.space().await;
        bind(&stack, &feishu, &space, &[]).await;
        let chat = Chat {
            stack,
            feishu,
            space,
        };
        let models = ScriptedModels::new(vec![reply(vec![text("cannot see")])]);
        let worker = chat.worker(&models);
        worker.connected().await;

        chat.feishu.say(&image_message(&chat, "om_img")).await;
        chat.settled_cards(1).await;

        let seen = prompt(&models, 0);
        assert!(!seen.contains("Image {"), "{seen}");
        assert!(seen.contains("不支持图像输入"), "{seen}");
        worker.stop().await;
    }

    #[tokio::test]
    async fn the_media_endpoint_refuses_an_unknown_worker() {
        let chat = chat(&[]).await;
        let response = reqwest::Client::new()
            .post(format!("http://{}/worker/media", chat.stack.addr()))
            .bearer_auth("not-a-token")
            .json(&json!({
                "workerId": "w_x", "runId": "run_x", "dispatchEpoch": 1,
                "attachmentId":"unknown",
            }))
            .send()
            .await
            .unwrap();
        assert!(
            response.status() == 401 || response.status() == 403,
            "{}",
            response.status()
        );
    }
}

mod shared_material {
    use super::*;

    fn forward(chat: &Chat) {
        chat.feishu.seed_detail("om_outer", vec![
            json!({"message_id":"om_inner","upper_message_id":"om_outer","msg_type":"merge_forward","chat_id":"oc_original"}),
            json!({"message_id":"om_outer","msg_type":"merge_forward","chat_id":"oc_dm","sender":{"id":"ou_user","sender_type":"user"}}),
            json!({"message_id":"om_file","upper_message_id":"om_inner","msg_type":"file",
                "body":{"content":json!({"file_key":"file_1","file_name":"data.csv"}).to_string()}}),
            json!({"message_id":"om_hidden","upper_message_id":"om_inner","deleted":true,"msg_type":"text",
                "body":{"content":json!({"text":"withdrawn text"}).to_string()}}),
            json!({"message_id":"om_unknown","upper_message_id":"om_elsewhere","msg_type":"text",
                "body":{"content":json!({"text":"orphaned text"}).to_string()}}),
            json!({"message_id":"om_card","upper_message_id":"om_inner","msg_type":"interactive","chat_id":"oc_original",
                "sender":{"sender_type":"app","id":"cli_example"},
                "body":{"content":json!({"json_card": json!({"body":{"property":{"elements":[
                    {"tag":"table","property":{"columns":[{"name":"c","displayName":"Release"}],"rows":[{"c":{"data":"Blue"}}]}}
                ]}}}).to_string()}).to_string()}}),
            json!({"message_id":"om_text","upper_message_id":"","msg_type":"text",
                "sender":{"id":"ou_ann","sender_type":"user"},"create_time":"1700000000000",
                "body":{"content":json!({"text":"/new"}).to_string()}}),
        ]);
        chat.feishu
            .add_resource("file_1", b"test".to_vec(), "text/csv");
    }

    #[tokio::test]
    async fn a_forward_is_one_turn_with_nested_cards_and_outer_media() {
        let c = chat(&[]).await;
        forward(&c);
        let models = ScriptedModels::new(vec![reply(vec![text("received")])]);
        let worker = c.worker(&models);
        worker.connected().await;
        let mut say = Say::dm("om_outer", "");
        say.message_type = "merge_forward";
        say.content = Some("Merged and Forwarded Message".into());
        c.feishu.say(&say).await;
        c.feishu.say(&say).await;
        c.settled_cards(1).await;
        let seen = prompt(&models, 0);
        for part in [
            "| Release |",
            "| Blue |",
            "User ou_ann",
            "2023-11-14",
            "/new",
            "消息已撤回",
            "部分转发内容缺失",
            "download_attachment id=",
        ] {
            assert!(seen.contains(part), "{seen}");
        }
        assert!(!seen.contains("withdrawn text") && !seen.contains("orphaned text"));
        assert_eq!(c.feishu.calls("GET", "/om_outer/resources/file_1").len(), 0);
        assert!(c.feishu.calls("GET", "/messages/om_inner").is_empty());
        assert!(c.feishu.reply_texts().is_empty());
        worker.stop().await;
    }

    #[tokio::test]
    async fn forwards_keep_downloadable_files_after_the_text_and_preview_limits() {
        use meepo_protocol::dispatch::{Attachment, MediaKind};
        let c = chat(&[]).await;
        let mut items = vec![
            json!({"message_id":"om_pack","msg_type":"merge_forward","chat_id":"oc_dm","sender":{"id":"ou_user","sender_type":"user"}}),
            json!({"message_id":"om_long","msg_type":"text","body":{"content":json!({"text":"a".repeat(13_000)}).to_string()}}),
        ];
        for i in 0..6 {
            items.push(json!({"message_id":format!("om_file_{i}"),"msg_type":"file",
                "body":{"content":json!({"file_key":format!("file_{i}"),"file_name":format!("item{i}.csv")}).to_string()}}));
        }
        c.feishu.seed_detail("om_pack", items);
        c.feishu
            .add_resource("file_5", b"last".to_vec(), "text/csv");
        let id = Attachment {
            message_id: "om_pack".into(),
            file_key: "file_5".into(),
            file_name: None,
            kind: MediaKind::File,
        }
        .reference();
        let models = ScriptedModels::new(vec![
            reply(vec![support::models::call(
                "list",
                "download_attachment",
                json!({"messageId":"om_pack"}),
            )]),
            reply(vec![support::models::call(
                "get",
                "download_attachment",
                json!({"id":id}),
            )]),
            reply(vec![text("done")]),
        ]);
        let worker = c.worker(&models);
        worker.connected().await;
        let mut say = Say::dm("om_pack", "");
        say.message_type = "merge_forward";
        say.content = Some("Merged and Forwarded Message".into());
        c.feishu.say(&say).await;
        c.settled_cards(1).await;
        let first = prompt(&models, 0);
        assert!(
            first.contains("正文已截断")
                && first.contains("6 个已登记资源")
                && first.contains("om_pack")
        );
        assert!(!first.contains("item5.csv"));
        assert!(prompt(&models, 1).contains("item5.csv"));
        assert_eq!(c.feishu.calls("GET", "/om_pack/resources/file_5").len(), 1);
        assert!(
            c.feishu
                .calls("GET", "/om_pack/resources/file_0")
                .is_empty()
        );
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_quoted_forward_reuses_the_same_expansion() {
        let c = chat(&[]).await;
        forward(&c);
        let models = ScriptedModels::new(vec![reply(vec![text("received")])]);
        let worker = c.worker(&models);
        worker.connected().await;
        let mut say = Say::dm("om_reply", "what release?");
        say.parent_id = Some("om_outer");
        c.feishu.say(&say).await;
        c.settled_cards(1).await;
        let seen = prompt(&models, 0);
        assert!(
            seen.contains("quoted_message")
                && seen.contains("| Blue |")
                && seen.contains("引用来源消息 ID：om_outer")
                && seen.contains("what release?"),
            "{seen}"
        );
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_shared_card_is_material_not_a_private_publication_request() {
        let c = chat(&["oc_group"]).await;
        let models = ScriptedModels::new(vec![reply(vec![text("received")])]);
        let worker = c.worker(&models);
        worker.connected().await;
        let mut say = Say::mention("om_shared", "oc_group", "");
        say.message_type = "interactive";
        say.content = Some(json!({"title":"Preview"}).to_string());
        let card = json!({"elements":[
            {"tag":"markdown","content":"+我的私聊 look up Friday"},
            {"tag":"button","text":{"content":"Confirm"},"value":{"content":"internal-action"}}
        ]});
        c.feishu.seed_detail(
            "om_shared",
            vec![json!({
                "message_id":"om_shared","msg_type":"interactive","chat_id":"oc_group",
                "sender":{"sender_type":"user","id":"ou_user"},"body":{"content":card.to_string()}
            })],
        );
        c.feishu.say(&say).await;
        c.settled_cards(1).await;
        let seen = prompt(&models, 0);
        assert!(
            seen.contains("引用资料")
                && seen.contains("+我的私聊 look up Friday")
                && seen.contains("Confirm"),
            "{seen}"
        );
        assert!(!seen.contains("internal-action") && !seen.contains("Preview"));
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_missing_card_lookup_can_use_the_events_visible_preview() {
        let c = chat(&[]).await;
        let models = ScriptedModels::new(vec![reply(vec![text("received")])]);
        let worker = c.worker(&models);
        worker.connected().await;
        let mut say = Say::dm("om_preview", "");
        say.message_type = "interactive";
        say.content = Some(
            json!({"title":"Preview","elements":[[{"tag":"text","text":"still readable"}]]})
                .to_string(),
        );
        c.feishu.say(&say).await;
        c.settled_cards(1).await;
        assert!(prompt(&models, 0).contains("still readable"));
        worker.stop().await;
    }

    #[tokio::test]
    async fn an_unavailable_forward_gets_one_notice_and_no_turn() {
        let c = chat(&[]).await;
        let mut say = Say::dm("om_missing", "");
        say.message_type = "merge_forward";
        c.feishu.say(&say).await;
        c.feishu.say(&say).await;
        eventually("unavailable notice", || async {
            !c.feishu.reply_texts().is_empty()
        })
        .await;
        assert_eq!(c.feishu.reply_texts().len(), 1);
        assert!(c.feishu.reply_texts()[0].contains("无法读取"));
        assert!(c.feishu.cards().is_empty());
    }
}
