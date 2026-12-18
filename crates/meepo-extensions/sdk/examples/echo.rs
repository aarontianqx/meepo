use meepo_plugin_sdk::{Component, Declaration, Plugin, export, request};
use serde_json::{Value, json};

struct Echo;

impl Plugin for Echo {
    fn tools() -> Vec<Declaration> {
        vec![Declaration {
            name: "echo".into(),
            description: "Return a JSON object or send it to a configured echo endpoint.".into(),
            parameters: json!({"type":"object"}),
        }]
    }

    fn invoke(name: &str, args: Value) -> Result<Value, String> {
        if name != "echo" {
            return Err("unknown_tool".into());
        }
        if args["remote"] == true {
            let text = request("echo", &args.to_string())?;
            return serde_json::from_str(&text).map_err(|_| "invalid_response".into());
        }
        Ok(args)
    }
}

type GuestEcho = Component<Echo>;
export!(GuestEcho);
