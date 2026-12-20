//! Visible parts of received cards. Callback payloads and attachment metadata are opaque.

use std::collections::HashSet;

use serde_json::Value;

use crate::content::{Body, image};

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 4096;

pub(crate) fn read_card(message_id: &str, raw: &str) -> Option<Body> {
    let envelope: Value = serde_json::from_str(raw).ok()?;
    let decoded;
    let card = match envelope.get("json_card") {
        Some(Value::String(json)) => {
            decoded = serde_json::from_str(json).ok()?;
            &decoded
        }
        Some(card) => card,
        None => &envelope,
    };
    let mut reader = Reader {
        message_id,
        body: Body::default(),
        remaining: MAX_NODES,
        truncated: false,
    };
    let header = props(&card["header"]);
    let title = header.get("title").unwrap_or(&card["title"]);
    let elements = props(&card["body"])
        .get("elements")
        .unwrap_or(&card["elements"]);
    let mut lines = Vec::new();
    for part in [title, &header["subtitle"], elements] {
        let text = reader.node(part, 0);
        if !text.trim().is_empty() {
            lines.push(text.trim().to_owned());
        }
    }
    if lines.is_empty() {
        return None;
    }
    if reader.truncated {
        lines.push("[卡片内容已截断]".into());
    }
    reader.body.text = format!("[卡片消息]\n{}", lines.join("\n"));
    Some(reader.body)
}

fn props(node: &Value) -> &Value {
    node.get("property").unwrap_or(node)
}

struct Reader<'a> {
    message_id: &'a str,
    body: Body,
    remaining: usize,
    truncated: bool,
}

impl Reader<'_> {
    fn node(&mut self, node: &Value, depth: usize) -> String {
        if self.remaining == 0 || depth > MAX_DEPTH {
            self.truncated = true;
            return String::new();
        }
        self.remaining -= 1;
        match node {
            Value::Null => return String::new(),
            Value::Bool(_) | Value::Number(_) => return node.to_string(),
            Value::String(text) => return text.clone(),
            Value::Array(_) => return self.children(node, depth, "\n"),
            Value::Object(_) => {}
        }
        let p = props(node);
        let tag = node["tag"].as_str().unwrap_or_default();
        match tag {
            "br" => return "\n".into(),
            "hr" => return "---".into(),
            "table" => return self.table(p, depth),
            "img" | "image" => {
                if let Some(key) = ["image_key", "img_key", "imgKey", "imageKey"]
                    .iter()
                    .find_map(|k| p[k].as_str())
                    .filter(|s| !s.is_empty())
                {
                    self.body
                        .attachments
                        .push(image(self.message_id, key.to_owned()));
                }
                return format!("[图片]{}", self.node(&p["alt"], depth + 1));
            }
            _ => {}
        }
        let mut parts = Vec::new();
        if let Some(label) = p.get("content").or_else(|| p.get("text")) {
            parts.push(self.node(label, depth + 1));
        } else if let Some(title) = p.get("title") {
            parts.push(self.node(title, depth + 1));
        }
        for field in ["fields", "columns", "elements", "actions"] {
            if p[field].is_array() && !(field == "elements" && p["content"].is_string()) {
                let sep = if matches!(tag, "markdown" | "paragraph" | "lark_md" | "plain_text") {
                    ""
                } else {
                    "\n"
                };
                parts.push(self.children(&p[field], depth, sep));
            }
        }
        let label = parts.join("\n");
        match tag {
            "code_span" => format!("`{label}`"),
            "link" | "a" | "button" => {
                let url = p["url"]
                    .as_str()
                    .or_else(|| p["url"]["url"].as_str())
                    .or_else(|| p["href"].as_str())
                    .or_else(|| p["multi_url"]["url"].as_str())
                    .or_else(|| {
                        p["behaviors"].as_array()?.iter().find_map(|action| {
                            (action["type"] == "open_url")
                                .then(|| action["default_url"].as_str())
                                .flatten()
                        })
                    });
                match url.filter(|url| url.starts_with("https://") || url.starts_with("http://")) {
                    Some(url) if label.is_empty() || label == url => url.to_owned(),
                    Some(url) => format!("[{label}]({url})"),
                    None => label,
                }
            }
            _ => label,
        }
    }

    fn children(&mut self, nodes: &Value, depth: usize, separator: &str) -> String {
        let mut parts = Vec::new();
        for child in nodes.as_array().into_iter().flatten() {
            let text = self.node(child, depth + 1);
            if !text.is_empty() {
                parts.push(text);
            }
            if self.truncated {
                break;
            }
        }
        parts.join(separator)
    }

    fn table(&mut self, table: &Value, depth: usize) -> String {
        let Some(columns) = table["columns"].as_array().filter(|cols| !cols.is_empty()) else {
            return "[表格无法读取]".into();
        };
        let mut keys = Vec::new();
        let mut headers = Vec::new();
        let mut seen = HashSet::new();
        for column in columns {
            let Some(key) = column["name"]
                .as_str()
                .filter(|k| !k.is_empty() && seen.insert(*k))
            else {
                return "[表格无法读取]".into();
            };
            let title = column
                .get("displayName")
                .or_else(|| column.get("display_name"))
                .unwrap_or(&column["name"]);
            keys.push(key);
            headers.push(self.node(title, depth + 1));
            if self.truncated {
                return String::new();
            }
        }
        let mut lines = vec![row(headers), row(vec!["---".into(); keys.len()])];
        for record in table["rows"].as_array().into_iter().flatten() {
            let mut cells = Vec::new();
            for key in &keys {
                let cell = &record[*key];
                cells.push(self.node(cell.get("data").unwrap_or(cell), depth + 1));
                if self.truncated {
                    return lines.join("\n");
                }
            }
            lines.push(row(cells));
        }
        lines.join("\n")
    }
}

fn row(cells: Vec<String>) -> String {
    let mut line = String::from("|");
    for cell in cells {
        line.push(' ');
        line.push_str(&cell.replace('|', "\\|").replace(['\r', '\n'], "<br>"));
        line.push_str(" |");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn raw_tables_keep_column_order_blank_cells_and_rich_links() {
        let card = json!({
            "header":{"property":{"title":{"tag":"plain_text","property":{"content":"Report"}}}},
            "body":{"property":{"elements":[
                {"tag":"table","property":{
                    "columns":[{"name":"z","displayName":"Status"},{"name":"a","displayName":"Item"}],
                    "rows":[{"z":{"data":"A|B\nC"},"a":{"data":{"tag":"markdown","property":{"elements":[
                        {"tag":"plain_text","property":{"content":"See "}},
                        {"tag":"link","property":{"content":"list","url":{"url":"https://example.org/list"}}}
                    ]}}}},{"a":{"data":42},"extra":{"data":"private"}}]
                }},
                {"tag":"hr"},
                {"tag":"table","columns":[{"name":"num","display_name":"Count"}],"rows":[{"num":0}]}
            ]}}
        });
        let raw = json!({"json_card":card.to_string(),"json_attachment":{"content":"metadata"}})
            .to_string();
        let body = read_card("om_root", &raw).expect("card");
        assert_eq!(
            body.text,
            "[卡片消息]\nReport\n| Status | Item |\n| --- | --- |\n| A\\|B<br>C | See [list](https://example.org/list) |\n|  | 42 |\n---\n| Count |\n| --- |\n| 0 |"
        );
        assert!(body.attachments.is_empty());
    }

    #[test]
    fn only_visible_fields_and_image_resources_survive() {
        let raw = json!({"body":{"elements":[
            {"tag":"column_set","columns":[{"elements":[
                {"tag":"img","img_key":"img_demo","alt":{"content":"Diagram"}},
                {"tag":"button","text":{"content":"Details"},"behaviors":[
                    {"type":"callback","value":{"content":"ignored"}},
                    {"type":"open_url","default_url":"https://example.org"}]},
                {"tag":"button","text":{"content":"Submit"},"value":{"content":"ignored"}}
            ]}]}
        ]}, "config":{"content":"ignored"}})
        .to_string();
        let body = read_card("om_root", &raw).expect("card");
        assert_eq!(
            body.text,
            "[卡片消息]\n[图片]Diagram\n[Details](https://example.org)\nSubmit"
        );
        assert_eq!(body.attachments, vec![image("om_root", "img_demo".into())]);
        assert!(read_card("om_root", r#"{"json_card":"broken"}"#).is_none());
    }

    #[test]
    fn excessive_nesting_and_large_tables_have_a_visible_cutoff() {
        let mut node = json!({"content":"deep"});
        for _ in 0..MAX_DEPTH {
            node = json!({"elements":[node]});
        }
        let raw = json!({"title":"Header","elements":[node]}).to_string();
        let body = read_card("om_root", &raw).expect("card");
        assert!(body.text.ends_with("[卡片内容已截断]"));
        assert!(!body.text.contains("deep"));
        let raw = json!({"elements":[{"tag":"table","columns":[{"name":"n"}],"rows":vec![json!({"n":1});MAX_NODES+1]}]}).to_string();
        let body = read_card("om_root", &raw).expect("card");
        assert!(body.text.ends_with("[卡片内容已截断]"));
    }
}
