//! Review the exact model boundary using only ephemeral fixtures, with no configured provider.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};
use support::{
    chat::chat,
    eventually,
    feishu::Say,
    models::{ScriptedModels, call, gated, reply, text},
};
use tokio::sync::Notify;

fn capture(models: &ScriptedModels, index: usize, root: &Path, name: &str) {
    let system = models.systems.lock().unwrap()[index].clone();
    let messages = models.seen.lock().unwrap()[index].clone();
    let tools = models.declarations.lock().unwrap()[index].clone();
    let mode = std::env::var("MEEPO_PROMPT_PREVIEW").unwrap_or_default();
    let input = messages
        .iter()
        .map(|m| {
            use meepo_agent::{Message, Part};
            let (role, parts) = match m {
                Message::User { parts } => ("User", parts),
                Message::Assistant { parts, .. } => ("Assistant", parts),
                Message::ToolResult { parts, .. } => ("Tool", parts),
            };
            let text = parts
                .iter()
                .map(|p| match p {
                    Part::Text { text } => text.clone(),
                    Part::ToolCall { name, args, .. } => format!("{name} {args}"),
                    _ => "[non-text]".into(),
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("### {role}\n{text}")
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let raw = format!("## System\n{system}\n\n## Input\n{input}\n\n## Tools\n")
        .replace(root.to_str().unwrap(), "<worker>");
    let ids = regex::Regex::new(r"\b([a-z]+)_[a-f0-9-]{16,}\b").unwrap();
    let mut snapshot = ids.replace_all(&raw, "${1}_example").into_owned();
    let full = mode == name || mode == "all";
    let mut tool_bytes = 0;
    if full {
        println!("\n# {name}\n{snapshot}");
    }
    for tool in tools {
        let spec = json!({"description":tool.description,"parameters":tool.parameters});
        let encoded = serde_json::to_string(&spec).unwrap();
        tool_bytes += encoded.len();
        snapshot.push_str(&format!(
            "{} {} bytes {:x}\n",
            tool.name,
            encoded.len(),
            Sha256::digest(encoded.as_bytes())
        ));
        if full {
            println!(
                "{}\n{}",
                tool.name,
                serde_json::to_string_pretty(&spec).unwrap()
            );
        }
    }
    if full {
        println!(
            "Bytes before normalization: system={}, messages with role headings={}, tool definitions={tool_bytes}",
            system.len(),
            input.len()
        );
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/prompts");
    let path = dir.join(format!("{name}.txt"));
    if mode == "--update" {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(path, snapshot).unwrap();
    } else if mode.is_empty() {
        assert_eq!(
            std::fs::read_to_string(path).unwrap().replace("\r\n", "\n"),
            snapshot,
            "review pnpm prompt:preview {name}, then pnpm prompt:preview --update"
        );
    }
}

#[tokio::test]
async fn model_boundary() {
    let chat = chat(&["oc_group"]).await;
    let gate = Arc::new(Notify::new());
    let other = Arc::new(Notify::new());
    let models = ScriptedModels::new(vec![
        reply(vec![call(
            "inspect",
            "spawn_agent",
            json!({"task":"Inspect the sample","profile":"explore","activity":"Inspecting sample"}),
        )]),
        gated(&gate, vec![text("done")]),
        gated(&other, vec![text("done")]),
    ]);
    let worker = chat.worker(&models);
    worker.connected().await;
    chat.feishu
        .say(&Say::mention("om_sample", "oc_group", "Inspect the sample"))
        .await;
    eventually("parent and child requests", || async {
        models.seen.lock().unwrap().len() >= 3
    })
    .await;
    let child = models
        .systems
        .lock()
        .unwrap()
        .iter()
        .position(|s| s.contains("delegated explore"))
        .unwrap();
    gate.notify_one();
    other.notify_one();
    chat.settled_cards(1).await;
    capture(&models, 0, worker.data_dir(), "feishu-thread");
    capture(&models, child, worker.data_dir(), "explore");
    let offset = models.seen.lock().unwrap().len();
    chat.stack
        .console
        .post(
            "/api/tickets",
            json!({"spaceId":chat.space.id,"title":"Audit","objective":"Inspect the sample"}),
        )
        .await;
    eventually("ticket request", || async {
        models.seen.lock().unwrap().len() > offset
    })
    .await;
    capture(&models, offset, worker.data_dir(), "ticket");
    worker.stop().await;
}

#[tokio::test]
async fn conversation_boundary() {
    use std::time::Duration;
    let chat = chat(&["oc_group"]).await;
    let models = ScriptedModels::new(vec![
        reply(vec![text("The sample is ready.")]),
        reply(vec![text("There are three items.")]),
        reply(vec![text("The first item is green.")]),
    ]);
    let worker = chat.worker(&models);
    worker.connected().await;
    let root = worker.data_dir();
    for (index, (id, body, sent)) in [
        ("om_root", "Inspect the sample.", 1_000_000),
        ("om_second", "How many items?", 1_010_000),
        ("om_third", "What color is the first?", 1_020_000),
    ]
    .into_iter()
    .enumerate()
    {
        let mut say = Say::mention(id, "oc_group", body);
        say.at_ms = sent;
        if index > 0 {
            say.mention_bot = false;
            say.thread_id = Some("omt_om_root");
            chat.stack
                .clock
                .advance(Duration::from_secs(if index == 1 { 10 } else { 75 }));
        }
        chat.feishu.say(&say).await;
        chat.settled_cards(index + 1).await;
    }
    capture(&models, 2, root, "multi-turn");
    let sessions = chat
        .stack
        .console
        .get(&format!(
            "/api/sessions?spaceId={}&source=thread",
            chat.space.id
        ))
        .await;
    let session = &sessions["items"][0]["id"];
    assert!(session.is_string(), "{sessions}");
    let schedule = json!({
        "spaceId": chat.space.id,
        "timing": {"kind": "at", "at": 1_090_000},
        "action": {"kind": "resume_session", "sessionId": session, "prompt": "Report only a color change."},
        "policy": {"notification": "when_needed"}
    });
    chat.stack.console.post("/api/schedules", schedule).await;
    chat.stack.clock.advance(Duration::from_secs(6));
    chat.settled_cards(4).await;
    capture(&models, 3, root, "schedule");
    {
        let systems = models.systems.lock().unwrap();
        assert!(systems[..4].iter().all(|s| s == &systems[0]));
    }
    let mut dm = Say::dm("om_dm", "Hello.");
    dm.at_ms = 1_091_000;
    chat.feishu.say(&dm).await;
    chat.settled_cards(5).await;
    capture(&models, 4, root, "feishu-dm");
    worker.stop().await;
}
