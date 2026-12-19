//! Seeds the journal of a session this worker holds no conversation for (a session that moved
//! here, or whose journal is gone) from the server's transcript, before the turn resumes it.
//!
//! A long transcript is not replayed whole. The server hands over the latest summary of the
//! beginning it has kept; while the worker reads on, the older part of what it holds is summarized
//! again whenever it outgrows a share of the context window, and the new summary is kept on the
//! server for the next worker.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use meepo_agent::{CarryOver, Effort, Journal, Message, ModelClient, Usage, conversation_text};
use meepo_protocol::limits::{MARKER_BYTES, MARKERS_MAX, SNAPSHOT_PAGE_MAX};
use meepo_protocol::method::{SessionCompaction, SessionSnapshot};
use meepo_protocol::snapshot::{CompactionParams, SnapshotEntry, SnapshotParams};
use meepo_tools::{InstructionLedger, marker_lines};
use tokio_util::sync::CancellationToken;

use crate::cold_summary::{Cancelled, Summarizer, Summary as Summarized};
use crate::link::Link;
use crate::rebuild::rebuild;

/// The entries held in memory beyond which the older part is summarized, at most; a smaller
/// window lowers it to two bytes per token so the turn that follows still has room to work.
const SUMMARIZE_ABOVE_BYTES: usize = 256 * 1024;
const BYTES_PER_WINDOW_TOKEN: usize = 2;

/// The newest entries a summary leaves verbatim.
const KEEP_ENTRIES: usize = 40;

/// What the worker holds in memory at most while it reads. Past it, an open tool call that
/// prevents a safe cut is a transcript this worker refuses to guess about.
const CEILING_BYTES: usize = 4 * 1024 * 1024;
const CEILING_ENTRIES: usize = 4096;

const TOO_LARGE: &str = "The history of this session is too large to restore safely: a tool call \
     without a result blocks summarizing it. The original history is kept; inspect it in the \
     console and start a new session.";

/// Transcript entries that become part of the model's context.
const HISTORY_KINDS: [&str; 6] = [
    "user_message",
    "message",
    "system_note",
    "assistant_text",
    "tool_call",
    "tool_result",
];

/// What a rebuild reads from and summarizes with.
pub struct Restore<'a> {
    pub channel: &'a crate::run_channel::RunChannel,
    pub started: std::time::Instant,
    pub link: &'a Link,
    pub run_id: &'a str,
    pub epoch: u32,
    pub timezone: &'a str,
    pub context_window: u32,
    pub model: &'a dyn ModelClient,
    pub effort: Option<Effort>,
    /// Told which projects the conversation worked in, so a summary can carry their instructions.
    pub ledger: &'a Arc<InstructionLedger>,
    pub cancel: &'a CancellationToken,
}

/// What a rebuild did.
#[derive(Debug, Default)]
pub struct Restored {
    /// Messages written to the journal; none when it already held a conversation.
    pub messages: usize,
    /// What summarizing the transcript cost, to count with the run that needed it.
    pub spent: Usage,
}

/// Fills the journal at `path` from the transcript when it holds nothing yet. Fails with the
/// server's own message, or `cancelled`.
pub async fn restore(cold: &Restore<'_>, path: &Path) -> Result<Restored, String> {
    if Journal::current(path).map_err(|e| e.to_string())? {
        return Ok(Restored::default());
    }
    let held = cold.load().await?;
    let mut messages = rebuild(&held.entries(), cold.timezone);
    cold.ledger.restore_after(&held.dropped_markers, &messages);
    if let Some(summary) = &held.summary {
        let carried = carried_over(cold.ledger, &messages).await;
        messages.insert(0, summary_note(&summary.text, carried.as_deref()));
    }
    let count = messages.len();
    Journal::seed(path, messages, held.summary.is_some_and(|s| s.degraded))
        .map_err(|e| e.to_string())?;
    Ok(Restored {
        messages: count,
        spent: held.spent,
    })
}

/// The note that stands for the beginning of the conversation. The instructions of the projects
/// it worked in ride inside it, because the tool results that carried them are summarized away.
fn summary_note(summary: &str, carried: Option<&str>) -> Message {
    let carried = carried
        .map(|text| format!("\n\n{text}"))
        .unwrap_or_default();
    Message::user_text(&format!(
        "<system_note>[Summary of earlier events]\n{summary}{carried}</system_note>"
    ))
}

/// The project instructions to merge into the summary, given the messages that stay verbatim.
async fn carried_over(ledger: &Arc<InstructionLedger>, retained: &[Message]) -> Option<String> {
    let (ledger, retained) = (ledger.clone(), retained.to_vec());
    tokio::task::spawn_blocking(move || ledger.carry_over(&retained))
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "carrying project instructions over failed");
            None
        })
}

/// What has been read and not yet summarized, behind the summary of everything before it.
#[derive(Default)]
struct Held {
    summary: Option<Summary>,
    /// Each entry with the size it counts for.
    buffer: Vec<(SnapshotEntry, usize)>,
    bytes: usize,
    /// The instruction markers of the entries a summary replaced, oldest first.
    dropped_markers: Vec<String>,
    spent: Usage,
}

struct Summary {
    text: String,
    /// An excerpt: summarizing failed for it or for the summary it continues.
    degraded: bool,
}

impl Held {
    fn entries(&self) -> Vec<SnapshotEntry> {
        self.buffer.iter().map(|(entry, _)| entry.clone()).collect()
    }
}

impl Restore<'_> {
    async fn load(&self) -> Result<Held, String> {
        let mut held = Held::default();
        let mut after_seq = 0;
        loop {
            let params = SnapshotParams {
                run_id: self.run_id.to_owned(),
                dispatch_epoch: self.epoch,
                after_seq,
                limit: Some(SNAPSHOT_PAGE_MAX),
            };
            let page = self
                .link
                .request_durable::<SessionSnapshot>(&params)
                .await
                .map_err(|error| error.message)?;
            if after_seq == 0
                && let Some(kept) = page.compaction
            {
                held.summary = Some(Summary {
                    text: kept.summary,
                    degraded: false,
                });
                held.dropped_markers = kept.instruction_markers;
            }
            for entry in page.entries {
                after_seq = entry.seq;
                if !HISTORY_KINDS.contains(&entry.kind.as_str()) {
                    continue;
                }
                let bytes = entry.payload.to_string().len();
                if held.bytes + bytes > CEILING_BYTES || held.buffer.len() >= CEILING_ENTRIES {
                    return Err(TOO_LARGE.to_owned());
                }
                held.bytes += bytes;
                held.buffer.push((entry, bytes));
            }
            if held.bytes > self.threshold() {
                self.summarize_prefix(&mut held, page.has_more).await?;
            }
            if !page.has_more {
                return Ok(held);
            }
        }
    }

    fn threshold(&self) -> usize {
        SUMMARIZE_ABOVE_BYTES.min(self.context_window as usize * BYTES_PER_WINDOW_TOKEN)
    }

    /// Replaces the older entries by a summary, leaving the newest and every tool call whole.
    async fn summarize_prefix(&self, held: &mut Held, more_follow: bool) -> Result<(), String> {
        let entries = held.entries();
        let cut = safe_cut(&entries);
        if cut == 0 {
            return Ok(());
        }
        // A result may still arrive on a later page: only a prefix whose calls are all answered
        // is summarized then.
        if more_follow && has_open_call(&entries[..cut]) {
            return Ok(());
        }
        let prefix = &entries[..cut];
        let covers = prefix[prefix.len() - 1].seq;
        let replaced = rebuild(prefix, self.timezone);
        let conversation = conversation_text(&replaced);
        held.dropped_markers.extend(marker_lines(&replaced));
        let summarizer = Summarizer {
            channel: Some((self.channel, self.started)),
            model: self.model,
            effort: self.effort,
            context_window: self.context_window,
            cancel: self.cancel,
        };
        let earlier = held.summary.as_ref();
        let made = summarizer
            .summarize(
                earlier.map(|summary| summary.text.as_str()),
                earlier.is_some_and(|summary| summary.degraded),
                &conversation,
            )
            .await
            .map_err(|Cancelled| "cancelled".to_owned())?;
        held.spent += made.spent;
        self.keep(covers, &made, &held.dropped_markers).await;
        held.bytes -= held.buffer[..cut]
            .iter()
            .map(|(_, bytes)| bytes)
            .sum::<usize>();
        held.buffer.drain(..cut);
        held.summary = Some(Summary {
            text: made.text,
            degraded: made.degraded,
        });
        Ok(())
    }

    /// Hands the summary to the server for the next worker. Failing to is no failure of this
    /// rebuild: the next one summarizes again.
    async fn keep(&self, covers_through_seq: u64, made: &Summarized, markers: &[String]) {
        let params = CompactionParams {
            run_id: self.run_id.to_owned(),
            dispatch_epoch: self.epoch,
            covers_through_seq,
            summary: made.text.clone(),
            degraded: made.degraded,
            instruction_markers: bounded_markers(markers),
        };
        if let Err(error) = self
            .link
            .request_durable::<SessionCompaction>(&params)
            .await
        {
            tracing::warn!(run = %self.run_id, error = %error.message, "summary of the transcript not kept");
        }
    }
}

/// The markers the server accepts: the newest of each distinct line, within its limits.
fn bounded_markers(markers: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut kept: Vec<String> = markers
        .iter()
        .rev()
        .filter(|line| line.len() <= MARKER_BYTES && seen.insert(line.as_str()))
        .take(MARKERS_MAX)
        .cloned()
        .collect();
    kept.reverse();
    kept
}

/// How many of the oldest entries a summary may replace: all but the newest `KEEP_ENTRIES`, moved
/// earlier so no tool call is separated from its result.
fn safe_cut(entries: &[SnapshotEntry]) -> usize {
    let mut cut = entries.len().saturating_sub(KEEP_ENTRIES);
    let mut calls = std::collections::HashMap::new();
    let mut pairs = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        match entry.kind.as_str() {
            "tool_call" => {
                calls.insert(call_key(entry), index);
            }
            "tool_result" => {
                if let Some(call) = calls.get(&call_key(entry)) {
                    pairs.push((*call, index));
                }
            }
            _ => {}
        }
    }
    // Results come in order, so one pass from the end settles overlapping pairs.
    for (call, result) in pairs.into_iter().rev() {
        if call < cut && result >= cut {
            cut = call;
        }
    }
    cut
}

/// A tool call is told from others by its run and its id.
fn call_key(entry: &SnapshotEntry) -> (Option<String>, String) {
    let id = entry
        .payload
        .get("toolCallId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    (entry.run_id.clone(), id.to_owned())
}

fn has_open_call(prefix: &[SnapshotEntry]) -> bool {
    let mut open = HashSet::new();
    for entry in prefix {
        match entry.kind.as_str() {
            "tool_call" => {
                open.insert(call_key(entry));
            }
            "tool_result" => {
                open.remove(&call_key(entry));
            }
            _ => {}
        }
    }
    !open.is_empty()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry(seq: u64, kind: &str, run: &str, call: Option<&str>) -> SnapshotEntry {
        SnapshotEntry {
            seq,
            kind: kind.to_owned(),
            payload: call.map_or(json!({}), |id| json!({ "toolCallId": id })),
            timestamp: 0,
            run_id: Some(run.to_owned()),
        }
    }

    fn talk(count: usize) -> Vec<SnapshotEntry> {
        (1..=count as u64)
            .map(|seq| entry(seq, "assistant_text", "r", None))
            .collect()
    }

    #[test]
    fn markers_sent_to_the_server_stay_within_its_limits() {
        let mut lines: Vec<String> = (0..MARKERS_MAX + 10).map(|n| format!("m{n}")).collect();
        lines.push("m0".to_owned());
        lines.push("x".repeat(MARKER_BYTES + 1));
        let kept = bounded_markers(&lines);
        assert_eq!(kept.len(), MARKERS_MAX);
        // The newest survive, each once, in their original order.
        assert_eq!(kept.last().map(String::as_str), Some("m0"));
        assert_eq!(kept.iter().filter(|line| *line == "m0").count(), 1);
        assert!(kept.iter().all(|line| line.len() <= MARKER_BYTES));
    }

    #[test]
    fn the_newest_entries_stay_out_of_a_summary() {
        assert_eq!(safe_cut(&talk(100)), 60);
        assert_eq!(safe_cut(&talk(KEEP_ENTRIES)), 0);
        assert_eq!(safe_cut(&talk(3)), 0);
    }

    #[test]
    fn a_call_is_never_parted_from_its_result() {
        // The call is just before the cut, its result just after.
        let mut entries = talk(60);
        entries[19] = entry(20, "tool_call", "r", Some("c1"));
        entries[21] = entry(22, "tool_result", "r", Some("c1"));
        assert_eq!(safe_cut(&entries), 19);
        // Another run's call with the same id is a different call.
        entries[21] = entry(22, "tool_result", "other", Some("c1"));
        assert_eq!(safe_cut(&entries), 20);
    }

    #[test]
    fn an_unanswered_call_in_the_prefix_is_found() {
        let answered = [
            entry(1, "tool_call", "r", Some("c1")),
            entry(2, "tool_result", "r", Some("c1")),
        ];
        assert!(!has_open_call(&answered));
        assert!(has_open_call(&answered[..1]));
    }
}
