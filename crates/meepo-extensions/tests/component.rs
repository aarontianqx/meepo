//! Built separately so ordinary native tests require no guest toolchain.
use meepo_extensions::Config;
use serde_json::json;
use std::path::Path;
use tokio_util::sync::CancellationToken;

const EXAMPLE: &str = r#"
[plugins.sample]
path="sdk/target/wasm32-wasip2/release/examples/echo.wasm"
spaces=["example"]
exports=["echo"]
[plugins.sample.aliases]
echo="repeat_text"
"#;

#[tokio::test]
#[ignore = "build the SDK echo example for wasm32-wasip2 first"]
async fn one_component_works_on_both_hosts_without_ambient_network() {
    for server in [false, true] {
        let config = Config::parse(EXAMPLE).unwrap();
        let exports = config
            .load(Path::new(env!("CARGO_MANIFEST_DIR")), server)
            .await
            .unwrap();
        let echo = &exports[0];
        assert_eq!(echo.spec.name, "repeat_text");
        let invoke = |args, cancel| echo.invoke("id", args, None, cancel);
        let data = json!({"text":"hello"});
        assert_eq!(
            invoke(data.clone(), CancellationToken::new())
                .await
                .unwrap(),
            data
        );
        assert_eq!(
            invoke(json!({"remote":true}), CancellationToken::new()).await,
            Err("plugin_error")
        );
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(invoke(data.clone(), cancel).await, Err("cancelled"));
        assert_eq!(
            invoke(json!({"value":"a".repeat(64500)}), CancellationToken::new()).await,
            Err("oversize")
        );
        echo.revoke.cancel();
        assert_eq!(invoke(data, CancellationToken::new()).await, Err("revoked"));
    }
}
#[tokio::test]
async fn invalid_ids_and_digest_mismatches_are_rejected_before_instantiation() {
    for id in ["bad-id", "bad__id", "", "9abc"] {
        let mut c = Config::parse(EXAMPLE).unwrap();
        let entry = c.plugins.remove("sample").unwrap();
        c.plugins.insert(id.into(), entry);
        assert!(matches!(
            c.load(Path::new("."), true).await,
            Err(meepo_extensions::Error::Policy)
        ));
    }
    let mut c = Config::parse(EXAMPLE).unwrap();
    let entry = c.plugins.get_mut("sample").unwrap();
    entry.path = "Cargo.toml".into();
    entry.sha256 = Some("wrong".into());
    assert!(
        c.load(Path::new(env!("CARGO_MANIFEST_DIR")), false)
            .await
            .is_err()
    );
}
