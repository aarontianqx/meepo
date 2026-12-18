//! Optional per-run discovery. A search can add declarations only at the next step boundary.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{Tool, ToolOutput, ToolSpec};

type Tools = HashMap<String, Arc<dyn Tool>>;

pub struct Discovery {
    available: BTreeMap<String, Arc<dyn Tool>>,
    selected: Mutex<BTreeSet<String>>,
}
impl Discovery {
    pub fn defer(tools: &mut Tools, names: impl IntoIterator<Item = String>) -> Option<Arc<Self>> {
        let available: BTreeMap<_, _> = names
            .into_iter()
            .filter_map(|name| tools.remove(&name).map(|tool| (name, tool)))
            .collect();
        if available.is_empty() {
            return None;
        }
        let search = Arc::new(Self {
            available,
            selected: Mutex::default(),
        });
        tools.insert("tool_search".into(), search.clone());
        Some(search)
    }

    pub(crate) fn expand(&self, tools: &mut Tools, specs: &mut Vec<ToolSpec>) {
        for name in self
            .selected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            if let Some(tool) = self.available.get(name)
                && !tools.contains_key(name)
            {
                tools.insert(name.clone(), tool.clone());
                specs.push(tool.spec());
            }
        }
    }
}

#[async_trait]
impl Tool for Discovery {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "tool_search".into(),
            description: concat!(
                "Find and enable additional tools for your next step. ",
                "Search by capability or tool name."
            )
            .into(),
            parameters: json!({
                "type":"object",
                "properties":{"query":{"type":"string"}},
                "required":["query"]
            }),
        }
    }
    async fn call(&self, _: &str, args: Value, _: CancellationToken) -> ToolOutput {
        let query = args["query"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let mut selected = self.selected.lock().unwrap_or_else(PoisonError::into_inner);
        let matches: Vec<_> = self
            .available
            .iter()
            .filter(|(name, t)| {
                name.contains(&query) || t.spec().description.to_ascii_lowercase().contains(&query)
            })
            .map(|(name, _)| name.clone())
            .collect();
        let additions: Vec<_> = matches.iter().filter(|n| !selected.contains(*n)).collect();
        let bytes: usize = selected
            .iter()
            .chain(additions.iter().copied())
            .filter_map(|n| self.available.get(n))
            .map(|t| {
                let s = t.spec();
                s.name.len() + s.description.len() + s.parameters.to_string().len()
            })
            .sum();
        if query.is_empty()
            || matches.len() > 5
            || selected.len() + additions.len() > 16
            || bytes > 24000
        {
            return ToolOutput {
                text: "Too many declarations. Narrow your query.".into(),
                is_error: true,
                ..Default::default()
            };
        }
        selected.extend(matches.iter().cloned());
        ToolOutput {
            text: json!({"enabled":matches}).to_string(),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn search_exposes_only_authorized_names_on_the_next_step() {
        let mut tools = Tools::new();
        let tool = Arc::new(Discovery {
            available: BTreeMap::new(),
            selected: Mutex::default(),
        });
        tools.insert("lookup".into(), tool);
        let search = Discovery::defer(&mut tools, ["lookup".into(), "absent".into()]).unwrap();
        assert!(!tools.contains_key("lookup"));
        let call = |q| search.call("id", json!({"query":q}), CancellationToken::new());
        assert!(call("").await.is_error);
        assert_eq!(call("absent").await.text, r#"{"enabled":[]}"#);
        call("lookup").await;
        assert!(!tools.contains_key("lookup"));
        let mut specs = vec![];
        search.expand(&mut tools, &mut specs);
        search.expand(&mut tools, &mut specs);
        assert!(tools.contains_key("lookup"));
        assert_eq!(specs.len(), 1);
    }
}
