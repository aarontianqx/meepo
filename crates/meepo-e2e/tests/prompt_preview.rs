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
        .filter_map(|m| {
            if let meepo_agent::Message::User { parts } = m {
                Some(parts)
            } else {
                None
            }
        })
        .flatten()
        .filter_map(|p| {
            if let meepo_agent::Part::Text { text } = p {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let raw = format!("## System\n{system}\n\n## Input\n{input}\n\n## Tools\n")
        .replace(root.to_str().unwrap(), "<worker>");
    let ids = regex::Regex::new(r"\b([a-z]+)_[a-f0-9-]{16,}\b").unwrap();
    let mut snapshot = ids.replace_all(&raw, "${1}_example").into_owned();
    let full = mode == name || mode == "all";
    if full {
        println!("\n# {name}\n{snapshot}");
    }
    for tool in tools {
        let spec = json!({"description":tool.description,"parameters":tool.parameters});
        let encoded = serde_json::to_string(&spec).unwrap();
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
