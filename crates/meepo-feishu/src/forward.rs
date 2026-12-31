//! A single message lookup can contain a whole tree of forwarded messages.
//! Only the outer message belongs to the destination chat.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use futures::{StreamExt, stream};
use meepo_core::format_time;
use meepo_protocol::dispatch::Attachment;
use meepo_server_domain::shorten;
use serde_json::Value;

use crate::api::FeishuApi;
use crate::card_content::read_card;
use crate::content::history_text;
use crate::listing::{ListedMessage, ListedSender};

const MAX_DEPTH: usize = 5;
const MAX_MESSAGES: usize = 100;
pub(crate) const REFERENCE_CHARS: usize = 12_000;

pub(crate) struct MessageDetail {
    pub root: ListedMessage,
    children: HashMap<String, Vec<ListedMessage>>,
    incomplete: bool,
    capped: bool,
}

impl MessageDetail {
    pub fn from_items(id: &str, items: &[Value]) -> Option<Self> {
        let root = ListedMessage::from_item(items.iter().find(|item| item["message_id"] == id)?)?;
        let mut detail = Self {
            root,
            children: HashMap::new(),
            incomplete: false,
            capped: false,
        };
        if detail.root.message_type != "merge_forward" {
            return Some(detail);
        }
        let mut seen = HashSet::from([id]);
        for item in items.iter().filter(|item| item["message_id"] != id) {
            let Some(child_id) = item["message_id"].as_str().filter(|s| !s.is_empty()) else {
                detail.incomplete = true;
                continue;
            };
            if !seen.insert(child_id) {
                continue;
            }
            if seen.len() > MAX_MESSAGES + 1 {
                detail.capped = true;
                break;
            }
            // The platform may omit the parent on a direct child of the outer container.
            let parent = item["upper_message_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            if let Some(child) = ListedMessage::from_item(item) {
                detail
                    .children
                    .entry(parent.into())
                    .or_default()
                    .push(child);
            } else {
                detail.incomplete = true;
            }
        }
        Some(detail)
    }

    pub async fn read(&self, api: &FeishuApi) -> Option<(String, Vec<Attachment>)> {
        if self.root.message_type == "interactive" {
            let card = read_card(&self.root.message_id, &self.root.content)?;
            return Some((card.text, card.attachments));
        }
        if self.root.message_type != "merge_forward" {
            return Some(self.root.read());
        }
        let mut entries = Vec::new();
        self.visit(&self.root.message_id, 1, &mut entries);
        if entries.is_empty() {
            return None;
        }
        let names = sender_names(api, &entries).await;
        let mut output = String::from("[合并转发]");
        let mut attachments = Vec::new();
        let mut remaining = REFERENCE_CHARS - output.chars().count();
        let mut truncated = false;
        let depth_limited = entries.iter().any(|(depth, child)| {
            *depth == MAX_DEPTH
                && !child.deleted
                && child.message_type == "merge_forward"
                && self.children.contains_key(&child.message_id)
        });
        let mut missing = self.incomplete
            || (!depth_limited && entries.len() < self.children.values().map(Vec::len).sum());
        let mut aliases = HashMap::new();
        for (depth, child) in &entries {
            let sender = match &child.sender {
                ListedSender::User { open_id } => names
                    .get(open_id)
                    .cloned()
                    .unwrap_or_else(|| alias(&mut aliases, "用户", open_id)),
                ListedSender::App { app_id } => alias(&mut aliases, "机器人", app_id),
                ListedSender::Other => "未知发送者".into(),
            };
            let time = if child.created_at > 0 {
                format!(" {}", format_time(child.created_at, "UTC"))
            } else {
                String::new()
            };
            let (text, media) = if child.deleted {
                ("[消息已撤回]".into(), vec![])
            } else if child.message_type == "merge_forward"
                && !self.children.contains_key(&child.message_id)
            {
                missing = true;
                ("[合并转发内容不可用]".into(), vec![])
            } else {
                // Even nested media are resources of the outermost forward on Feishu.
                history_text(
                    &self.root.message_id,
                    &child.message_type,
                    &child.content,
                    &child.mentions,
                )
            };
            // Later siblings can still contain downloadable resources after text runs out.
            attachments.extend(media);
            if truncated {
                continue;
            }
            let prefix = "> ".repeat(*depth);
            let entry = format!(
                "\n{prefix}{sender}{time}\n{prefix}{}",
                text.replace('\n', &format!("\n{prefix}"))
            );
            let size = entry.chars().count();
            if size > remaining {
                output.push_str(&shorten(&entry, remaining));
                truncated = true;
                continue;
            }
            remaining -= size;
            output.push_str(&entry);
        }
        let mut notices = String::new();
        if missing {
            notices.push_str("\n[部分转发内容缺失或无法关联]");
        }
        if self.capped {
            notices.push_str("\n[转发遍历已达 100 条上限]");
        }
        if depth_limited {
            notices.push_str("\n[转发遍历已达 5 层上限]");
        }
        if truncated || output.chars().count() + notices.chars().count() > REFERENCE_CHARS {
            notices.push_str("\n[转发正文已截断，可按最外层消息 ID 补读]");
            output = shorten(&output, REFERENCE_CHARS - notices.chars().count() - 1);
        }
        output.push_str(&notices);
        Some((output, attachments))
    }

    fn visit<'a>(&'a self, id: &str, depth: usize, entries: &mut Vec<(usize, &'a ListedMessage)>) {
        if depth > MAX_DEPTH {
            return;
        }
        for child in self.children.get(id).into_iter().flatten() {
            entries.push((depth, child));
            if child.message_type == "merge_forward" && !child.deleted {
                self.visit(&child.message_id, depth + 1, entries);
            }
        }
    }
}

fn alias(aliases: &mut HashMap<String, usize>, kind: &str, id: &str) -> String {
    let next = aliases.len() + 1;
    let n = aliases.entry(id.into()).or_insert(next);
    format!("{kind} {n}")
}

// A large forward must not turn into a long sequence of directory calls.
async fn sender_names(
    api: &FeishuApi,
    entries: &[(usize, &ListedMessage)],
) -> HashMap<String, String> {
    let mut seen = HashSet::new();
    let ids = entries
        .iter()
        .filter_map(|(_, child)| match &child.sender {
            ListedSender::User { open_id } if !child.deleted && seen.insert(open_id) => {
                Some(open_id.clone())
            }
            _ => None,
        })
        .take(8)
        .collect::<Vec<_>>();
    let mut names = HashMap::new();
    let lookups = stream::iter(ids)
        .map(|id| async move {
            let name = api.user_name(&id).await;
            (id, name)
        })
        .buffer_unordered(4);
    tokio::pin!(lookups);
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some((id, name)) = lookups.next().await {
            if name != id {
                names.insert(id, name);
            }
        }
    })
    .await;
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_unique_descendants_of_visible_containers_are_visited() {
        let mut items = vec![
            json!({"message_id":"root","msg_type":"merge_forward"}),
            json!({"message_id":"deleted","deleted":true,"msg_type":"merge_forward"}),
            json!({"message_id":"secret","upper_message_id":"deleted"}),
            json!({"message_id":"leaf","msg_type":"text"}),
            json!({"message_id":"leaf","msg_type":"text"}),
            json!({"message_id":"wrong","upper_message_id":"leaf"}),
            json!({"message_id":"cycle","upper_message_id":"cycle","msg_type":"merge_forward"}),
        ];
        for i in 1..=MAX_MESSAGES + 1 {
            let parent = if i == 1 {
                "root".to_owned()
            } else {
                (i - 1).to_string()
            };
            items.push(json!({"message_id":i.to_string(),"upper_message_id":parent,"msg_type":"merge_forward"}));
        }
        let detail = MessageDetail::from_items("root", &items).expect("detail");
        let mut entries = Vec::new();
        detail.visit("root", 1, &mut entries);
        assert!(detail.capped);
        assert_eq!(entries.len(), MAX_DEPTH + 2);
        assert_eq!(entries[0].1.message_id, "deleted");
        assert_eq!(entries[1].1.message_id, "leaf");
        assert_eq!(entries.last().expect("last").0, MAX_DEPTH);
        assert!(MessageDetail::from_items("other", &items).is_none());
    }
}
