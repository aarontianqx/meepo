//! A Feishu channel on a real server with a fake platform, the setup the chat tests share.
#![allow(dead_code)] // each test file uses a different subset
#![allow(clippy::unwrap_used, clippy::expect_used)] // test support, not a #[test] item

use std::sync::Arc;

use serde_json::json;

use super::feishu::{APP_ID, FakeFeishu};
use super::models::ScriptedModels;
use super::{Space, Stack, TestWorker, eventually};

pub struct Chat {
    pub stack: Stack,
    pub feishu: FakeFeishu,
    pub space: Space,
}

/// A server whose Feishu channel is bound to `chats`, with its long connection up, over a space
/// whose model accepts images.
pub async fn chat(chats: &[&str]) -> Chat {
    let feishu = FakeFeishu::start().await;
    let stack = Stack::start_with_feishu(feishu.base_url()).await;
    let space = stack.space_with_image_input().await;
    bind(&stack, &feishu, &space, chats).await;
    Chat {
        stack,
        feishu,
        space,
    }
}

/// Creates the space's Feishu channel and waits for its long connection.
pub async fn bind(stack: &Stack, feishu: &FakeFeishu, space: &Space, chats: &[&str]) {
    stack
        .console
        .post(
            "/api/channels",
            json!({"type": "feishu", "name": "bot", "appId": APP_ID, "appSecret": "shh",
                "spaceId": space.id, "allowedOpenIds": [], "boundChatIds": chats}),
        )
        .await;
    feishu.connected().await;
}

impl Chat {
    pub fn worker(&self, models: &Arc<ScriptedModels>) -> TestWorker {
        TestWorker::start(
            format!("ws://{}", self.stack.addr()),
            &self.space.token,
            models.provider(),
        )
    }

    /// Waits until `count` answer cards have settled.
    pub async fn settled_cards(&self, count: usize) {
        eventually("the answers to settle", || async {
            self.feishu
                .cards()
                .values()
                .filter(|card| card.streaming_off)
                .count()
                >= count
        })
        .await;
    }
}

/// What the model saw in its `n`th request, flattened for substring checks.
pub fn prompt(models: &ScriptedModels, n: usize) -> String {
    format!("{:?}", models.seen.lock().unwrap()[n])
}
