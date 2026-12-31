//! The directory is immutable. A search returns data and never changes provider declarations.
use crate::{Tool, ToolOutput, ToolSpec};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

type Tools = HashMap<String, Arc<dyn Tool>>;
pub struct Discovery {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}
struct Invoke(Arc<Discovery>);

fn error(text: &str) -> ToolOutput {
    ToolOutput {
        text: text.into(),
        is_error: true,
        ..Default::default()
    }
}
impl Discovery {
    pub fn defer(tools: &mut Tools, names: impl IntoIterator<Item = String>) {
        let available: BTreeMap<_, _> = names
            .into_iter()
            .filter_map(|name| tools.remove(&name).map(|t| (name, t)))
            .collect();
        if !available.is_empty() {
            let d = Arc::new(Self { tools: available });
            tools.insert("tool_search".into(), d.clone());
            tools.insert("tool_call".into(), Arc::new(Invoke(d)));
        }
    }
}
#[async_trait]
impl Tool for Discovery {
    fn spec(&self) -> ToolSpec {
        let mut description = String::from(
            "Find deferred tools before using tool_call. Match names or descriptions, or use an empty query to browse. Use directly declared tools normally. Available tools:",
        );
        for (name, t) in &self.tools {
            let hint = t.spec().description.chars().take(60).collect::<String>();
            if description.len() + hint.len() + name.len() > 2000 {
                description.push_str(" More available via search.");
                break;
            }
            description.push_str(&format!("\n{name} — {hint}"));
        }
        ToolSpec {
            name: "tool_search".into(),
            description,
            parameters: json!({"type":"object","properties":{"query":{"type":"string"},"offset":{"type":"integer","minimum":0}},"required":["query"],"additionalProperties":false}),
        }
    }
    async fn call(&self, _: &str, args: Value, _: CancellationToken) -> ToolOutput {
        let Some(q) = args["query"].as_str() else {
            return error("Expected query string");
        };
        let query = q.trim().to_lowercase();
        let offset = match args.get("offset") {
            None => 0,
            Some(v) => match v.as_u64() {
                Some(n) => n as usize,
                None => return error("Invalid offset"),
            },
        };
        let exact = self.tools.contains_key(&query);
        let mut results = vec![];
        let mut next = None;
        let mut bytes = 0;
        for (name, tool) in self
            .tools
            .iter()
            .filter(|(n, t)| {
                if exact {
                    return n.as_str() == query;
                }
                let text = format!("{} {}", n, t.spec().description.to_lowercase());
                query.is_empty() || query.split_whitespace().any(|w| text.contains(w))
            })
            .skip(offset)
        {
            let s = tool.spec();
            let item = json!({"name":name,"description":s.description,"parameters":s.parameters});
            bytes += item.to_string().len();
            if results.len() == 5 || (!results.is_empty() && bytes > 24000) {
                next = Some(offset + results.len());
                break;
            }
            results.push(item);
        }
        ToolOutput {
            text: json!({"tools":results,"nextOffset":next}).to_string(),
            ..Default::default()
        }
    }
}
#[async_trait]
impl Tool for Invoke {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name:"tool_call".into(),
            description:"Call a deferred tool by its exact name with an arguments object matching its tool_search schema.".into(),
            parameters:json!({
                "type":"object",
                "properties":{"name":{"type":"string"},"arguments":{"type":"object","additionalProperties":true}},
                "required":["name","arguments"],
                "additionalProperties":false
            }),
        }
    }
    fn exclusive(&self, args: &Value) -> Vec<String> {
        self.0
            .tools
            .get(args["name"].as_str().unwrap_or_default())
            .map(|t| t.exclusive(&args["arguments"]))
            .unwrap_or_default()
    }
    async fn call(&self, id: &str, mut args: Value, cancel: CancellationToken) -> ToolOutput {
        let Some(tool) = args["name"].as_str().and_then(|n| self.0.tools.get(n)) else {
            return error("Unknown deferred tool. Use tool_search first.");
        };
        if !args["arguments"].is_object() {
            return error("Expected arguments object");
        }
        tool.call(id, args["arguments"].take(), cancel).await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn search_pages_are_stable_and_invocation_cannot_escape_the_snapshot() {
        let mut tools = Tools::new();
        for n in 0..7 {
            tools.insert(
                format!("cmd_{n}"),
                Arc::new(Discovery {
                    tools: BTreeMap::new(),
                }),
            );
        }
        Discovery::defer(&mut tools, (0..6).map(|n| format!("cmd_{n}")));
        let search = &tools["tool_search"];
        let first = search
            .call("id", json!({"query":"cmd"}), CancellationToken::new())
            .await;
        assert_eq!(
            serde_json::from_str::<Value>(&first.text).unwrap()["nextOffset"],
            5
        );
        assert!(
            search
                .call(
                    "id",
                    json!({"query":"","offset":5}),
                    CancellationToken::new()
                )
                .await
                .text
                .contains("cmd_5")
        );
        for n in ["cmd_6", "tool_call", "bash", "unknown", "cmd_1"] {
            let out = tools["tool_call"]
                .call(
                    "call",
                    json!({"name":n,"arguments":{"query":""}}),
                    CancellationToken::new(),
                )
                .await;
            assert_eq!(out.is_error, n != "cmd_1");
        }
        assert_eq!(tools.len(), 3);
    }
}
