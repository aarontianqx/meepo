//! The one-time import script (`scripts/import-from-ts.mjs`) moves configuration and memory from
//! one running server into a fresh one over their REST APIs.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};
use support::{ADMIN_TOKEN, Stack};

fn script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/import-from-ts.mjs")
}

/// Runs the script against the two stacks; returns its exit status and output.
async fn import(old: &Stack, new: &Stack, extra: &[&str], secrets: &Value) -> (bool, String) {
    let dir = tempfile::tempdir().unwrap();
    let secrets_path = dir.path().join("secrets.json");
    std::fs::write(&secrets_path, secrets.to_string()).unwrap();
    let mut command = Command::new("node");
    command
        .arg(script())
        .args(["--from", &format!("http://{}", old.addr())])
        .args(["--to", &format!("http://{}", new.addr())])
        .args(["--from-admin-token", ADMIN_TOKEN])
        .args(["--to-admin-token", ADMIN_TOKEN])
        .args(["--users", "alice,bob"])
        .arg("--secrets")
        .arg(&secrets_path)
        .args(extra)
        .env("NO_PROXY", "127.0.0.1,localhost");
    let output = tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

async fn populate(old: &Stack) -> String {
    let alice = old.console.as_user("alice");
    old.console
        .put(
            "/api/providers",
            json!({"id": "prov", "name": "Provider", "kind": "openai",
                   "baseUrl": "http://model.example", "apiKey": "old-key"}),
        )
        .await;
    old.console
        .put(
            "/api/models",
            json!({"id": "model", "providerId": "prov", "model": "m", "contextWindow": 50_000,
                   "maxTokens": 1000, "reasoningEfforts": [], "imageInput": true}),
        )
        .await;
    old.console
        .put(
            "/api/settings/instructions",
            json!({"instructions": "be kind"}),
        )
        .await;
    let space = alice
        .post(
            "/api/spaces",
            json!({"name": "team", "description": "d", "instructions": "i", "timezone": "UTC"}),
        )
        .await;
    let id = space["id"].as_str().unwrap().to_owned();
    alice
        .put(
            &format!("/api/spaces/{id}/model"),
            json!({"model": {"modelId": "model"}}),
        )
        .await;
    alice
        .post(
            &format!("/api/spaces/{id}/members"),
            json!({"userId": "bob"}),
        )
        .await;
    let long = "retry twice. ".repeat(4000); // more than one read window
    alice
        .put(
            &format!("/api/memory/ops/runbook?spaceId={id}"),
            json!({"description": "How retries work", "content": long, "keywords": ["retry"],
                   "pinned": true, "expected_revision": 0}),
        )
        .await;
    old.console
        .post(
            "/api/channels",
            json!({"type": "feishu", "name": "bot", "appId": "cli_a", "appSecret": "old-secret",
                   "spaceId": id, "allowedOpenIds": ["ou_1"], "boundChatIds": ["oc_1"]}),
        )
        .await;
    // A space bob owns, and one nobody listed owns.
    old.console
        .as_user("bob")
        .post("/api/spaces", json!({"name": "bobs"}))
        .await;
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn configuration_and_memory_arrive_and_secrets_come_from_the_secrets_file() {
    let (old, new) = (Stack::start().await, Stack::start().await);
    populate(&old).await;
    let secrets = json!({"providers": {"prov": "new-key"}, "channels": {}});

    // Without a provider's key nothing is written.
    let (ok, text) = import(&old, &new, &[], &json!({"providers": {}})).await;
    assert!(!ok && text.contains("needs an apiKey for: prov"), "{text}");
    assert_eq!(new.console.get("/api/providers").await, json!([]));

    // A dry run reads only.
    let (ok, text) = import(&old, &new, &["--dry-run"], &secrets).await;
    assert!(ok, "{text}");
    assert_eq!(new.console.get("/api/providers").await, json!([]));

    let (ok, text) = import(&old, &new, &[], &secrets).await;
    assert!(ok, "{text}");
    assert!(
        text.contains("channel") && text.contains("no appSecret supplied"),
        "a channel without a secret is reported, not guessed: {text}"
    );

    let providers = new.console.get("/api/providers").await;
    assert_eq!(providers[0]["id"], "prov");
    assert_eq!(providers[0]["hasApiKey"], true);
    assert_eq!(
        new.console.get("/api/models").await[0]["contextWindow"],
        50_000
    );
    assert_eq!(
        new.console.get("/api/settings/instructions").await["instructions"],
        "be kind"
    );

    let alice = new.console.as_user("alice");
    let spaces = alice.get("/api/spaces").await;
    let team = &spaces[0];
    assert_eq!(team["name"], "team");
    assert_eq!(team["model"]["modelId"], "model");
    let id = team["id"].as_str().unwrap();
    let members = alice.get(&format!("/api/spaces/{id}/members")).await;
    assert_eq!(members.as_array().unwrap().len(), 2);
    let entry = alice
        .get(&format!("/api/memory/ops/runbook?spaceId={id}&offset=0"))
        .await;
    assert_eq!(entry["description"], "How retries work");
    assert_eq!(entry["pinned"], true);
    assert_eq!(entry["totalBytes"], "retry twice. ".repeat(4000).len());
    let bobs: Vec<String> = new
        .console
        .as_user("bob")
        .get("/api/spaces")
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|space| space["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(bobs.contains(&"bobs".to_owned()) && bobs.contains(&"team".to_owned()));
    assert!(
        new.console
            .get("/api/channels")
            .await
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_channel_with_its_secret_is_imported_into_the_mapped_space() {
    let (old, new) = (Stack::start().await, Stack::start().await);
    populate(&old).await;
    let channel_id = old.console.get("/api/channels").await[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let secrets = json!({"providers": {"prov": "k"}, "channels": {channel_id: "new-secret"}});

    let (ok, text) = import(&old, &new, &[], &secrets).await;
    assert!(ok, "{text}");

    let channels = new.console.get("/api/channels").await;
    assert_eq!(channels[0]["appId"], "cli_a");
    assert_eq!(channels[0]["boundChatIds"], json!(["oc_1"]));
    let team = new.console.as_user("alice").get("/api/spaces").await;
    assert_eq!(channels[0]["spaceId"], team[0]["id"]);
    assert!(!channels.to_string().contains("new-secret"));
}
