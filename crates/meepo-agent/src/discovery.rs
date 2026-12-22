//! Optional per-run discovery. A search can add declarations only at the next step boundary.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{Tool, ToolOutput, ToolSpec};

type Tools = HashMap<String, Arc<dyn Tool>>;

pub struct Discovery {
    initial: BTreeSet<String>,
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
            initial: tools.keys().cloned().collect(),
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
                "Call tools already listed directly. Search by capability or exact tool name."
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
        // A description may mention a different tool, including a native one.
        if self.initial.contains(&query) {
            return ToolOutput {
                text: json!({"enabled":[],"alreadyAvailable":[query]}).to_string(),
                ..Default::default()
            };
        }
        let exact = self.available.contains_key(&query);
        let mut selected = self.selected.lock().unwrap_or_else(PoisonError::into_inner);
        let matches: Vec<_> = self
            .available
            .iter()
            .filter(|(name, t)| {
                if exact {
                    name.as_str() == query
                } else {
                    name.contains(&query)
                        || t.spec().description.to_ascii_lowercase().contains(&query)
                }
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
            initial: BTreeSet::new(),
            available: BTreeMap::new(),
            selected: Mutex::default(),
        });
        tools.insert("lookup".into(), tool.clone());
        tools.insert("capability".into(), tool);
        let search = Discovery::defer(&mut tools, ["lookup".into(), "absent".into()]).unwrap();
        assert!(!tools.contains_key("lookup"));
        let call = |q| search.call("id", json!({"query":q}), CancellationToken::new());
        assert!(call("").await.is_error);
        assert_eq!(call("absent").await.text, r#"{"enabled":[]}"#);
        let native = call("CAPABILITY").await;
        assert_eq!(
            serde_json::from_str::<Value>(&native.text).unwrap(),
            json!({"enabled":[],"alreadyAvailable":["capability"]})
        );
        assert!(search.selected.lock().unwrap().is_empty());
        call("lookup").await;
        assert!(!tools.contains_key("lookup"));
        let mut specs = vec![];
        search.expand(&mut tools, &mut specs);
        search.expand(&mut tools, &mut specs);
        assert!(tools.contains_key("lookup"));
        assert_eq!(specs.len(), 1);
    }
}
