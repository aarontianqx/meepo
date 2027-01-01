//! The model registry through the console API: what it hides, what it refuses, and how a space
//! picks its model.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test helpers, not #[test] items

mod support;

use reqwest::Method;
use serde_json::{Value, json};
use support::Stack;

async fn provider(stack: &Stack, id: &str) -> Value {
    stack
        .console
        .put(
            "/api/providers",
            json!({"id": id, "name": id, "kind": "anthropic",
                "baseUrl": "https://api.example.com"}),
        )
        .await
}

#[tokio::test]
async fn no_listing_ever_shows_a_key_or_an_endpoint_of_a_model() {
    let stack = Stack::start().await;
    let created = provider(&stack, "prov").await;
    assert!(created.get("hasApiKey").is_none());
    let space = stack
        .console
        .post("/api/spaces", json!({"name":"one"}))
        .await;
    let path = format!("/api/spaces/{}/providers", space["id"].as_str().unwrap());
    let key = format!("{path}/prov/key");
    let body =
        json!({"kind":"anthropic","baseUrl":"https://api.example.com","apiKey":"sk-very-secret"});
    assert_eq!(stack.console.get(&path).await[0]["hasApiKey"], false);
    stack.console.put(&key, body).await;
    let scoped = stack.console.get(&path).await;
    assert_eq!(scoped[0]["hasApiKey"], true);
    assert!(!scoped.to_string().contains("sk-very-secret"));
    stack
        .console
        .put(
            "/api/models",
            json!({"id": "mod", "providerId": "prov", "model": "claude-example"}),
        )
        .await;

    for path in ["/api/providers", "/api/models", "/api/model-options"] {
        let listing = stack.console.get(path).await.to_string();
        assert!(!listing.contains("sk-very-secret"), "{path}");
    }
    let options = stack.console.get("/api/model-options").await;
    assert!(!options.to_string().contains("api.example.com"));
    assert_eq!(options[0]["providerName"], "prov");
    assert_eq!(
        options[0]["isDefault"], true,
        "the first model is the default"
    );
}

#[tokio::test]
async fn bad_registry_requests_are_refused_with_the_documented_status() {
    let stack = Stack::start().await;
    provider(&stack, "prov").await;
    let status = |method, path: &'static str, body| {
        let console = &stack.console;
        async move { console.attempt(method, path, body).await.0 }
    };

    let global_key = json!({"id": "x", "name": "x", "kind": "openai", "baseUrl": "https://a.example","apiKey":"k"});
    assert_eq!(status(Method::PUT, "/api/providers", global_key).await, 400);
    let bad_url = json!({"id": "x", "name": "x", "kind": "openai", "baseUrl": "ftp://a"});
    assert_eq!(status(Method::PUT, "/api/providers", bad_url).await, 400);
    let orphan = json!({"id": "m", "providerId": "nope", "model": "m"});
    assert_eq!(status(Method::PUT, "/api/models", orphan).await, 400);
    let stray = json!({"id": "m", "providerId": "prov", "model": "m", "apiKey": "sneaky"});
    assert_eq!(
        status(Method::PUT, "/api/models", stray).await,
        400,
        "unknown field"
    );

    let model = json!({"id": "m", "providerId": "prov", "model": "m"});
    assert_eq!(status(Method::PUT, "/api/models", model).await, 200);
    assert_eq!(
        status(Method::DELETE, "/api/providers/prov", json!({})).await,
        409
    );
    assert_eq!(
        status(Method::DELETE, "/api/providers/ghost", json!({})).await,
        404
    );
    assert_eq!(
        status(Method::DELETE, "/api/models/ghost", json!({})).await,
        404
    );
}

#[tokio::test]
async fn a_space_picks_a_model_and_a_level_or_goes_back_to_the_default() {
    let stack = Stack::start().await;
    provider(&stack, "prov").await;
    stack
        .console
        .put(
            "/api/models",
            json!({"id": "deep", "providerId": "prov", "model": "kimi-k3-example"}),
        )
        .await;
    let space = stack
        .console
        .post("/api/spaces", json!({"name": "s"}))
        .await;
    let path = format!("/api/spaces/{}/model", space["id"].as_str().unwrap());

    let chosen = stack
        .console
        .put(
            &path,
            json!({"model": {"modelId": "deep", "thinkingLevel": "high"}}),
        )
        .await;
    assert_eq!(
        chosen["model"],
        json!({"modelId": "deep", "thinkingLevel": "high"})
    );

    let only_level = stack
        .console
        .put(&path, json!({"model": {"thinkingLevel": "low"}}))
        .await;
    assert_eq!(only_level["model"], json!({"thinkingLevel": "low"}));

    let cleared = stack.console.put(&path, json!({})).await;
    assert!(cleared["model"].is_null());

    let (status, _) = stack
        .console
        .attempt(Method::PUT, &path, json!({"model": {}}))
        .await;
    assert_eq!(status, 400, "an empty choice names nothing");
    let (status, _) = stack
        .console
        .attempt(Method::PUT, &path, json!({"model": {"modelId": "ghost"}}))
        .await;
    assert_eq!(status, 400);
    let (status, _) = stack
        .console
        .attempt(
            Method::PUT,
            &path,
            json!({"model": {"thinkingLevel": "extreme"}}),
        )
        .await;
    assert_eq!(status, 400, "only low, high or max");

    // A model a space selects cannot be deleted from under it.
    stack
        .console
        .put(&path, json!({"model": {"modelId": "deep"}}))
        .await;
    let (status, _) = stack
        .console
        .attempt(Method::DELETE, "/api/models/deep", json!({}))
        .await;
    assert_eq!(status, 409);
}
