//! The tools an agent in a chat uses to reach people: `im_send` posts a message on its own
//! initiative, `ask_user_question` puts a question card in the chat and wakes the agent with the
//! answer.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::chat::{Chat, chat, prompt};
use support::eventually;
use support::feishu::{FakeFeishu, Say};
use support::models::{ScriptedModels, call, reply, text};

mod im_send {
    use super::*;

    #[tokio::test]
    async fn uploads_send_native_messages_only_to_authorized_windows() {
        let chat = chat(&["oc_group"]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![call(
                "w",
                "write",
                json!({"path":"out/a.txt","content":"unique payload"}),
            )]),
            reply(vec![call(
                "no",
                "im_send",
                json!({"filePath":"out/a.txt","targetChatId":"oc_stranger"}),
            )]),
            reply(vec![call(
                "yes",
                "im_send",
                json!({"filePath":"out/a.txt"}),
            )]),
            reply(vec![call(
                "pic",
                "im_send",
                json!({"filePath":"out/a.txt","asImage":true}),
            )]),
            reply(vec![text("done")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;
        chat.feishu
            .say(&Say::mention("om_a", "oc_group", "send"))
            .await;
        chat.settled_cards(1).await;
        assert!(
            prompt(&models, 2).contains("not permitted"),
            "{}",
            prompt(&models, 2)
        );
        for (kind, key) in [("file", "file_uploaded"), ("image", "img_uploaded")] {
            let requests = chat.feishu.calls("POST", &format!("/im/v1/{kind}s"));
            assert_eq!(requests.len(), 1);
            let form = requests[0].body.as_str().unwrap();
            assert!(form.contains("unique payload") && form.contains("filename=\"a.txt\""));
            let replies = chat.feishu.replies();
            let (anchor, body) = replies
                .iter()
                .find(|(_, body)| body["msg_type"] == kind)
                .unwrap();
            assert_eq!(anchor, "om_a");
            assert_eq!(body["reply_in_thread"], true);
            assert_eq!(
                body["content"],
                json!({(format!("{kind}_key")):key}).to_string()
            );
        }
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_message_lands_in_the_conversation_the_agent_is_in() {
        let chat = chat(&["oc_group"]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![call("c1", "im_send", json!({"text": "heads up"}))]),
            reply(vec![text("done")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;

        chat.feishu
            .say(&Say::mention("om_g1", "oc_group", "notify"))
            .await;
        chat.settled_cards(1).await;

        assert!(
            chat.feishu
                .reply_texts()
                .iter()
                .any(|text| text == "heads up"),
            "{:?}",
            chat.feishu.reply_texts()
        );
        // The model learns where the message went.
        assert!(prompt(&models, 1).contains("messageId"));
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_chat_that_is_not_bound_is_refused() {
        let chat = chat(&["oc_group"]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![call(
                "c1",
                "im_send",
                json!({"text": "psst", "targetChatId": "oc_stranger"}),
            )]),
            reply(vec![text("done")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;

        chat.feishu
            .say(&Say::mention("om_g1", "oc_group", "notify"))
            .await;
        chat.settled_cards(1).await;

        assert!(prompt(&models, 1).contains("not permitted"));
        assert!(chat.feishu.sent_texts().is_empty());
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_post_into_another_group_is_read_by_the_session_that_opens_there_later() {
        let chat = chat(&["oc_group", "oc_other"]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![call(
                "c1",
                "im_send",
                json!({"text": "release is out", "targetChatId": "oc_other"}),
            )]),
            reply(vec![text("posted")]),
            reply(vec![text("I saw it")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;

        chat.feishu
            .say(&Say::mention("om_g1", "oc_group", "announce"))
            .await;
        chat.settled_cards(1).await;
        assert_eq!(
            chat.feishu.sent_texts(),
            vec![("oc_other".to_owned(), "release is out".to_owned())]
        );

        chat.feishu
            .say(&Say::mention("om_o1", "oc_other", "what was posted?"))
            .await;
        chat.settled_cards(2).await;

        let seen = prompt(&models, 2);
        assert!(seen.contains("release is out"), "{seen}");
        assert!(seen.contains("(bot)"), "{seen}");
        worker.stop().await;
    }
}

mod ask_user_question {
    use super::*;

    fn ask(label_a: &str, label_b: &str) -> Value {
        json!({
            "question": "Which database?",
            "options": [{"label": label_a}, {"label": label_b, "description": "embedded"}],
        })
    }

    /// The first card of the chat that carries answer buttons.
    async fn question_card(feishu: &FakeFeishu) -> (String, Vec<Value>) {
        let find = || {
            feishu.cards().into_iter().find_map(|(id, card)| {
                let values = FakeFeishu::callback_values(&card);
                (!values.is_empty()).then_some((id, values))
            })
        };
        eventually("the question card", || async { find().is_some() }).await;
        find().unwrap()
    }

    async fn toast(answer: Option<Value>) -> String {
        answer.unwrap()["toast"]["content"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// Puts a message into the private chat and waits for the card the agent answers with.
    async fn asked(chat: &Chat) -> (String, Vec<Value>) {
        chat.feishu.say(&Say::dm("om_1", "decide for me")).await;
        question_card(&chat.feishu).await
    }

    #[tokio::test]
    async fn an_answer_settles_the_card_and_wakes_the_agent() {
        let chat = chat(&[]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![call(
                "c1",
                "ask_user_question",
                ask("Postgres", "SQLite"),
            )]),
            reply(vec![text("asked")]),
            reply(vec![text("going with Postgres")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;

        let (card_id, buttons) = asked(&chat).await;
        assert_eq!(buttons.len(), 2);
        let answer = chat.feishu.press("ou_ann", buttons[0].clone(), None).await;
        assert_eq!(toast(answer).await, "已提交");

        eventually("the agent to be woken", || async {
            models.seen.lock().unwrap().len() == 3
        })
        .await;
        let seen = prompt(&models, 2);
        assert!(seen.contains("Answer to your question"), "{seen}");
        assert!(seen.contains("Selected: Postgres"), "{seen}");
        eventually("the card to settle", || async {
            let cards = chat.feishu.cards();
            let card = &cards[&card_id];
            card.text().contains("已回答") && card.text().contains("Postgres")
        })
        .await;

        // A second press finds the question over.
        let late = chat.feishu.press("ou_bob", buttons[1].clone(), None).await;
        assert_eq!(toast(late).await, "该问题已结束");
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_person_writing_in_the_conversation_withdraws_the_question() {
        let chat = chat(&[]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![call(
                "c1",
                "ask_user_question",
                ask("Postgres", "SQLite"),
            )]),
            reply(vec![text("asked")]),
            reply(vec![text("ok, skipping it")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;

        let (card_id, buttons) = asked(&chat).await;
        chat.settled_cards(1).await;
        chat.feishu.say(&Say::dm("om_2", "never mind")).await;

        eventually("the card to say it was withdrawn", || async {
            chat.feishu.cards()[&card_id]
                .text()
                .contains("已被新的消息取代")
        })
        .await;
        eventually("the agent to read the message", || async {
            models.seen.lock().unwrap().len() == 3
        })
        .await;
        // The agent read the message, not an answer.
        let seen = prompt(&models, 2);
        assert!(seen.contains("never mind"), "{seen}");
        assert!(!seen.contains("Answer to your question"), "{seen}");
        let late = chat.feishu.press("ou_ann", buttons[0].clone(), None).await;
        assert_eq!(toast(late).await, "该问题已结束");
        worker.stop().await;
    }

    #[tokio::test]
    async fn an_unanswered_question_expires_and_tells_the_agent() {
        let chat = chat(&[]).await;
        let mut args = ask("Postgres", "SQLite");
        args["timeoutMinutes"] = json!(1);
        let models = ScriptedModels::new(vec![
            reply(vec![call("c1", "ask_user_question", args)]),
            reply(vec![text("asked")]),
            reply(vec![text("deciding myself")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;

        let (card_id, _) = asked(&chat).await;
        chat.settled_cards(1).await;
        chat.stack.clock.advance(Duration::from_secs(120));

        eventually("the card to say it expired", || async {
            chat.feishu.cards()[&card_id].text().contains("已过期")
        })
        .await;
        eventually("the agent to be told", || async {
            models.seen.lock().unwrap().len() == 3
        })
        .await;
        assert!(prompt(&models, 2).contains("timed out"));
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_form_takes_several_choices_and_free_text() {
        let chat = chat(&[]).await;
        let mut args = ask("Postgres", "SQLite");
        args["multiSelect"] = json!(true);
        args["allowOther"] = json!(true);
        let models = ScriptedModels::new(vec![
            reply(vec![call("c1", "ask_user_question", args)]),
            reply(vec![text("asked")]),
            reply(vec![text("noted")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;

        let (_, buttons) = asked(&chat).await;
        assert_eq!(buttons.len(), 1, "one submit button, not one per option");
        let rejected = chat
            .feishu
            .press("ou_ann", buttons[0].clone(), Some(json!({"choice": []})))
            .await;
        assert_eq!(toast(rejected).await, "请先选择一个选项或填写答案");

        let accepted = chat
            .feishu
            .press(
                "ou_ann",
                buttons[0].clone(),
                Some(json!({"choice": ["0", "1"], "other": "or maybe Redis"})),
            )
            .await;
        assert_eq!(toast(accepted).await, "已提交");
        eventually("the agent to be woken", || async {
            models.seen.lock().unwrap().len() == 3
        })
        .await;
        let seen = prompt(&models, 2);
        assert!(seen.contains("Selected: Postgres, SQLite"), "{seen}");
        assert!(seen.contains("Other: or maybe Redis"), "{seen}");
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_press_before_the_question_is_recorded_waits_for_it() {
        let chat = chat(&[]).await;
        chat.feishu.slow_card_lookup(Duration::from_millis(600));
        let models = ScriptedModels::new(vec![
            reply(vec![call(
                "c1",
                "ask_user_question",
                ask("Postgres", "SQLite"),
            )]),
            reply(vec![text("asked")]),
            reply(vec![text("going with Postgres")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;

        // The card is on screen while the server still waits for the platform.
        let (_, buttons) = asked(&chat).await;
        let answer = chat.feishu.press("ou_ann", buttons[0].clone(), None).await;
        assert_eq!(toast(answer).await, "已提交");
        eventually("the agent to be woken", || async {
            models.seen.lock().unwrap().len() == 3
        })
        .await;
        worker.stop().await;
    }

    #[tokio::test]
    async fn a_question_with_too_few_options_is_refused_to_the_model() {
        let chat = chat(&[]).await;
        let models = ScriptedModels::new(vec![
            reply(vec![call(
                "c1",
                "ask_user_question",
                json!({"question": "Sure?", "options": [{"label": "yes"}]}),
            )]),
            reply(vec![text("fine")]),
        ]);
        let worker = chat.worker(&models);
        worker.connected().await;

        chat.feishu.say(&Say::dm("om_1", "ask me")).await;
        chat.settled_cards(1).await;

        assert!(prompt(&models, 1).contains("options"));
        assert!(
            chat.feishu
                .cards()
                .values()
                .all(|card| FakeFeishu::callback_values(card).is_empty())
        );
        worker.stop().await;
    }
}
