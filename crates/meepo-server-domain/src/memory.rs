//! Space memory rules: entry validation, windowed reads, ranked search and the Memory Map.

use std::collections::BTreeMap;
use std::sync::Arc;

use meepo_core::{
    Clock, DomainError, MemoryActor, MemoryEntry, MemoryMetadata, MemorySearchHit, Refusal,
};
use meepo_protocol::prompt::MemoryMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ports::{MemoryStore, MemoryWrite};

/// Active entries a space may hold.
pub const MEMORY_MAX_ENTRIES: usize = 500;
const CONTENT_MAX_BYTES: usize = 65_536;
const DESCRIPTION_MAX_CHARS: usize = 200;
const KEYWORDS_MAX: usize = 10;
const KEYWORD_MAX_CHARS: usize = 32;
const QUERY_MAX_CHARS: usize = 200;
const WINDOW_MAX_BYTES: u64 = 32_768;
const SNIPPETS_MAX: usize = 3;
const SNIPPET_CHARS: usize = 200;
const SNIPPET_LEAD_CHARS: usize = 60;
const MAP_DIRECTORIES_MAX: usize = 50;
const MAP_CHARS_MAX: usize = 950;

/// What a caller sends to create or change an entry; `path` comes from the URL or the tool.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MemoryWriteInput {
    pub description: String,
    pub content: String,
    #[serde(default)]
    pub keywords: Option<Vec<String>>,
    #[serde(default)]
    pub pinned: Option<bool>,
    pub expected_revision: u64,
}

/// A slice of an entry's body, cut on character boundaries.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryWindow {
    #[serde(flatten)]
    pub entry: MemoryEntry,
    pub offset: u64,
    pub next_offset: u64,
    pub total_bytes: u64,
}

/// Which part of the body a read returns: a byte window, or the last `tail` bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub struct ReadWindow {
    pub offset: Option<u64>,
    pub limit: Option<u64>,
    pub tail: Option<u64>,
}

/// Memory operations, shared by the console API and the agent's memory tools.
pub struct MemoryService {
    store: Arc<dyn MemoryStore>,
    clock: Arc<dyn Clock>,
}

impl MemoryService {
    pub fn new(store: Arc<dyn MemoryStore>, clock: Arc<dyn Clock>) -> MemoryService {
        MemoryService { store, clock }
    }

    pub async fn list(
        &self,
        space_id: &str,
        prefix: Option<&str>,
        limit: Option<u64>,
    ) -> Result<Vec<MemoryMetadata>, DomainError> {
        let prefix = check_prefix(prefix)?;
        let limit = bounded(limit, 100, 500)?;
        self.store.list_memory(space_id, prefix, limit).await
    }

    pub async fn search(
        &self,
        space_id: &str,
        query: &str,
        prefix: Option<&str>,
        limit: Option<u64>,
    ) -> Result<Vec<MemorySearchHit>, DomainError> {
        let query = query.trim();
        if query.is_empty() || query.chars().count() > QUERY_MAX_CHARS {
            return Err(DomainError::Validation(
                "query must have 1-200 characters".to_owned(),
            ));
        }
        let prefix = check_prefix(prefix)?;
        let limit = bounded(limit, 20, 100)? as usize;
        let found = self.store.find_memory(space_id, query, prefix).await?;
        let mut hits: Vec<MemorySearchHit> = found.into_iter().map(|e| rank(e, query)).collect();
        hits.sort_by(|a, b| {
            b.meta
                .pinned
                .cmp(&a.meta.pinned)
                .then_with(|| score(&b.matched_fields).cmp(&score(&a.matched_fields)))
                .then_with(|| a.meta.path.cmp(&b.meta.path))
        });
        hits.truncate(limit);
        Ok(hits)
    }

    pub async fn read(
        &self,
        space_id: &str,
        path: &str,
        window: ReadWindow,
    ) -> Result<MemoryWindow, DomainError> {
        check_path(path)?;
        if window.tail.is_some() && (window.offset.is_some() || window.limit.is_some()) {
            return Err(DomainError::Validation(
                "tail cannot be combined with offset/limit".to_owned(),
            ));
        }
        let entry = self
            .store
            .get_memory(space_id, path)
            .await?
            .ok_or_else(|| DomainError::NotFound("memory entry".to_owned()))?;
        let limit = bounded_u64(
            window.tail.or(window.limit),
            WINDOW_MAX_BYTES,
            WINDOW_MAX_BYTES,
        )?;
        let total = entry.content.len() as u64;
        let offset = match window.tail {
            Some(_) => total.saturating_sub(limit),
            None => window.offset.unwrap_or(0),
        };
        Ok(cut_window(entry, offset, limit))
    }

    pub async fn write(
        &self,
        space_id: &str,
        path: &str,
        input: MemoryWriteInput,
        actor: MemoryActor,
    ) -> Result<MemoryMetadata, DomainError> {
        check_path(path)?;
        let description = input.description.trim().to_owned();
        if description.is_empty()
            || description.chars().count() > DESCRIPTION_MAX_CHARS
            || description.contains(['\r', '\n'])
        {
            return Err(DomainError::Validation(
                "description must be one line of 1-200 characters".to_owned(),
            ));
        }
        if input.content.len() > CONTENT_MAX_BYTES {
            return Err(refused(
                Refusal::Validation,
                "content_too_large",
                "content exceeds 64 KiB",
            ));
        }
        let keywords = input.keywords.map(normalize_keywords).transpose()?;
        let write = MemoryWrite {
            path: path.to_owned(),
            description,
            content: input.content,
            keywords,
            pinned: input.pinned,
            actor,
        };
        self.store
            .write_memory(
                space_id,
                write,
                input.expected_revision,
                self.clock.now_ms(),
            )
            .await
    }

    /// Deletes an entry; returns the tombstone's revision.
    pub async fn delete(
        &self,
        space_id: &str,
        path: &str,
        expected_revision: u64,
    ) -> Result<u64, DomainError> {
        check_path(path)?;
        self.store
            .delete_memory(space_id, path, expected_revision)
            .await
    }

    /// The directory shown at the end of a cold-started session's prompt; `None` while the
    /// space has no entries. Deterministic, so an unchanged space renders the same bytes.
    pub async fn map(&self, space_id: &str) -> Result<Option<MemoryMap>, DomainError> {
        let entries = self
            .store
            .list_memory(space_id, "", MEMORY_MAX_ENTRIES as u32)
            .await?;
        Ok(render_map(&entries))
    }
}

fn refused(kind: Refusal, code: &'static str, message: &str) -> DomainError {
    DomainError::Refused {
        kind,
        code,
        message: message.to_owned(),
        current_revision: None,
    }
}

fn is_segment(segment: &str) -> bool {
    let mut chars = segment.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    first_ok
        && segment.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn is_path(path: &str) -> bool {
    let segments: Vec<&str> = path.split('/').collect();
    (1..=5).contains(&segments.len()) && segments.iter().all(|s| is_segment(s))
}

fn check_path(path: &str) -> Result<(), DomainError> {
    if is_path(path) {
        Ok(())
    } else {
        Err(refused(
            Refusal::Validation,
            "invalid_path",
            "path must have 1-5 lowercase segments of [a-z0-9_-], e.g. payments/retry-policy",
        ))
    }
}

fn check_prefix(prefix: Option<&str>) -> Result<&str, DomainError> {
    let prefix = prefix.unwrap_or("");
    if prefix.is_empty() || is_path(prefix.trim_end_matches('/')) {
        Ok(prefix)
    } else {
        Err(refused(
            Refusal::Validation,
            "invalid_prefix",
            "invalid memory prefix",
        ))
    }
}

fn bounded(value: Option<u64>, default: u32, max: u32) -> Result<u32, DomainError> {
    let limit = bounded_u64(value, u64::from(default), u64::from(max))?;
    Ok(u32::try_from(limit).unwrap_or(max))
}

fn bounded_u64(value: Option<u64>, default: u64, max: u64) -> Result<u64, DomainError> {
    match value {
        None => Ok(default),
        Some(v) if (1..=max).contains(&v) => Ok(v),
        Some(_) => Err(DomainError::Validation(format!(
            "limit must be between 1 and {max}"
        ))),
    }
}

fn normalize_keywords(keywords: Vec<String>) -> Result<Vec<String>, DomainError> {
    let trimmed: Vec<String> = keywords.iter().map(|k| k.trim().to_owned()).collect();
    if trimmed.len() > KEYWORDS_MAX
        || trimmed
            .iter()
            .any(|k| k.is_empty() || k.chars().count() > KEYWORD_MAX_CHARS)
    {
        return Err(DomainError::Validation(
            "at most 10 keywords of 1-32 characters".to_owned(),
        ));
    }
    Ok(trimmed)
}

/// The window of `entry`'s body starting at byte `offset`, moved onto character boundaries: the
/// start forward, the end back. A window narrower than one character yields that character.
fn cut_window(entry: MemoryEntry, offset: u64, limit: u64) -> MemoryWindow {
    let content = &entry.content;
    let total = content.len();
    let mut start = usize::try_from(offset).unwrap_or(total).min(total);
    while !content.is_char_boundary(start) {
        start += 1;
    }
    let mut end = start
        .saturating_add(usize::try_from(limit).unwrap_or(total))
        .min(total);
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    if end <= start && start < total {
        end = start + 1;
        while !content.is_char_boundary(end) {
            end += 1;
        }
    }
    let slice = content[start..end].to_owned();
    let (offset, next_offset) = (start as u64, end as u64);
    let mut entry = entry;
    entry.content = slice;
    MemoryWindow {
        entry,
        offset,
        next_offset,
        total_bytes: total as u64,
    }
}

const FIELD_WEIGHTS: [(&str, u32); 4] = [
    ("path", 8),
    ("description", 4),
    ("keywords", 2),
    ("content", 1),
];

fn score(fields: &[String]) -> u32 {
    FIELD_WEIGHTS
        .iter()
        .filter(|(name, _)| fields.iter().any(|f| f == name))
        .map(|(_, weight)| weight)
        .sum()
}

/// One character per character, so indexes line up with the original text.
fn fold(text: &str) -> Vec<char> {
    text.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

fn find_from(haystack: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (from..=haystack.len() - needle.len()).find(|&i| haystack[i..i + needle.len()] == *needle)
}

fn rank(entry: MemoryEntry, query: &str) -> MemorySearchHit {
    let needle = fold(query);
    let keywords = entry.meta.keywords.join(" ");
    let content = fold(&entry.content);
    let matched_fields = [
        ("path", fold(&entry.meta.path)),
        ("description", fold(&entry.meta.description)),
        ("keywords", fold(&keywords)),
        ("content", content.clone()),
    ]
    .into_iter()
    .filter(|(_, text)| find_from(text, &needle, 0).is_some())
    .map(|(name, _)| name.to_owned())
    .collect();
    let original: Vec<char> = entry.content.chars().collect();
    let mut snippets = Vec::new();
    let mut at = 0;
    while snippets.len() < SNIPPETS_MAX {
        let Some(found) = find_from(&content, &needle, at) else {
            break;
        };
        let start = found.saturating_sub(SNIPPET_LEAD_CHARS);
        let end = (start + SNIPPET_CHARS).min(original.len());
        snippets.push(original[start..end].iter().collect());
        at = (found + needle.len()).max(start + SNIPPET_CHARS);
    }
    MemorySearchHit {
        meta: entry.meta,
        matched_fields,
        snippets,
    }
}

fn render_map(entries: &[MemoryMetadata]) -> Option<MemoryMap> {
    if entries.is_empty() {
        return None;
    }
    // First-encounter order of directories, with their counts and unique keywords.
    let mut order: Vec<&str> = Vec::new();
    let mut dirs: BTreeMap<&str, (usize, Vec<&str>)> = BTreeMap::new();
    for entry in entries {
        let dir = entry.path.split('/').next().unwrap_or(&entry.path);
        let item = dirs.entry(dir).or_insert_with(|| {
            order.push(dir);
            (0, Vec::new())
        });
        item.0 += 1;
        for keyword in &entry.keywords {
            if !item.1.contains(&keyword.as_str()) {
                item.1.push(keyword);
            }
        }
    }
    let mut lines: Vec<String> = Vec::new();
    let mut used = 0;
    for dir in &order {
        let (count, keywords) = &dirs[dir];
        let shown: Vec<&str> = keywords.iter().take(5).copied().collect();
        let line = format!("{dir}/ ({count}): {}", shown.join(", "));
        let length = line.chars().count();
        if lines.len() >= MAP_DIRECTORIES_MAX || used + length > MAP_CHARS_MAX {
            break;
        }
        used += length + 1;
        lines.push(line);
    }
    if lines.len() < order.len() {
        lines.push(format!(
            "… and {} more directories",
            order.len() - lines.len()
        ));
    }
    let text = lines.join("\n");
    // A digest, not a clock: an unchanged map renders identically on every cold start, so the
    // provider's prompt cache survives a resumed conversation.
    let digest = Sha256::digest(text.as_bytes());
    let version = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    Some(MemoryMap { text, version })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(path: &str, keywords: &[&str]) -> MemoryMetadata {
        MemoryMetadata {
            path: path.to_owned(),
            description: "d".to_owned(),
            keywords: keywords.iter().map(|k| (*k).to_owned()).collect(),
            revision: 1,
            pinned: false,
            updated_at: 0,
            updated_by: MemoryActor::Console {
                user_id: "u".to_owned(),
            },
        }
    }

    fn entry(content: &str) -> MemoryEntry {
        MemoryEntry {
            meta: meta("a/b", &[]),
            content: content.to_owned(),
        }
    }

    #[test]
    fn paths_follow_the_segment_rules() {
        for good in ["a", "payments/retry-policy", "a/b/c/d/e", "x_1/y-2"] {
            assert!(is_path(good), "{good}");
        }
        for bad in ["", "A", "a//b", "a/b/c/d/e/f", "-a", "a b", "é", "a/"] {
            assert!(!is_path(bad), "{bad}");
        }
        assert!(!is_path(&"a".repeat(65)));
    }

    #[test]
    fn a_window_never_splits_a_character() {
        let window = cut_window(entry("a重试b"), 2, 3);
        // Byte 2 is inside 重 (bytes 1-3): the start moves to 4, the 3-byte window ends at 7.
        assert_eq!(window.entry.content, "试");
        assert_eq!(
            (window.offset, window.next_offset, window.total_bytes),
            (4, 7, 8)
        );
        let narrow = cut_window(entry("重试"), 0, 1);
        assert_eq!(narrow.entry.content, "重");
        assert_eq!(narrow.next_offset, 3);
    }

    #[test]
    fn the_map_groups_by_directory_in_first_seen_order() {
        let entries = [
            meta("pay/retry", &["retry", "queue"]),
            meta("ops/runbook", &["oncall"]),
            meta("pay/limits", &["retry", "caps"]),
        ];
        let map = render_map(&entries).map(|m| m.text);
        assert_eq!(
            map.as_deref(),
            Some("pay/ (2): retry, queue, caps\nops/ (1): oncall")
        );
        assert!(render_map(&[]).is_none());
    }

    #[test]
    fn the_map_is_cut_at_the_directory_limit() {
        let entries: Vec<MemoryMetadata> = (0..60).map(|i| meta(&format!("d{i}/x"), &[])).collect();
        let text = render_map(&entries).map(|m| m.text).unwrap_or_default();
        assert!(text.ends_with("… and 10 more directories"));
        assert_eq!(text.lines().count(), 51);
    }

    #[test]
    fn ranking_prefers_path_matches_and_snippets_keep_case() {
        let mut e = entry("The Retry policy retries twice.");
        e.meta.path = "retry/policy".to_owned();
        let hit = rank(e, "RETRY");
        assert_eq!(hit.matched_fields, ["path", "content"]);
        assert_eq!(hit.snippets, ["The Retry policy retries twice."]);
        assert_eq!(score(&hit.matched_fields), 9);
    }
}
