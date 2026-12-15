//! The per-session conversation journal: an append-only JSON-lines file holding exactly the
//! messages submitted to the model, including reasoning the server transcript omits.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::message::Message;

/// Version written into every line; reading any other version is refused.
const FORMAT_VERSION: u32 = 1;

/// A journal could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("journal i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("journal line {line} is not valid: {source}")]
    Corrupt {
        line: usize,
        source: serde_json::Error,
    },
    #[error("journal line {line} has unsupported format version {found}")]
    UnsupportedVersion { line: usize, found: u32 },
    #[error("journal entry cannot be encoded: {0}")]
    Encode(serde_json::Error),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Entry {
    Message {
        message: Message,
    },
    /// Replaces everything so far with `summary` plus the last `kept` messages.
    Compaction {
        summary: Message,
        kept: usize,
    },
}

#[derive(Serialize, Deserialize)]
struct Line {
    v: u32,
    entry: Entry,
}

/// Handle for appending to one session's journal.
pub struct Journal {
    file: File,
    entries: usize,
}

impl Journal {
    /// Opens the journal at `path`, creating it when missing, and returns the conversation its
    /// entries describe.
    ///
    /// A crash can leave the last line without its newline. That torn line was never announced
    /// (events follow the write), so it is cut off; damage anywhere else is an error.
    pub fn open(path: &Path) -> Result<(Journal, Vec<Message>), JournalError> {
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?;
        let mut content = String::new();
        file.read_to_string(&mut content)?;

        let complete = content.rfind('\n').map_or(0, |last| last + 1);
        if complete < content.len() {
            tracing::warn!(path = %path.display(), "dropping a torn last journal line");
            file.set_len(complete as u64)?;
        }

        let mut messages = Vec::new();
        let mut entries = 0;
        for (index, line) in content[..complete].lines().enumerate() {
            let parsed: Line =
                serde_json::from_str(line).map_err(|source| JournalError::Corrupt {
                    line: index + 1,
                    source,
                })?;
            if parsed.v != FORMAT_VERSION {
                return Err(JournalError::UnsupportedVersion {
                    line: index + 1,
                    found: parsed.v,
                });
            }
            apply(&mut messages, parsed.entry);
            entries += 1;
        }
        Ok((Journal { file, entries }, messages))
    }

    /// Number of entries written so far; every emitted event carries it so callers can see that
    /// the journal already holds what the event announces.
    pub fn entries(&self) -> usize {
        self.entries
    }

    /// Appends one message. Written synchronously, before any event announces it.
    pub fn append_message(&mut self, message: &Message) -> Result<(), JournalError> {
        self.append(Entry::Message {
            message: message.clone(),
        })
    }

    /// Records a compaction: `summary` replaces everything but the last `kept` messages.
    pub fn append_compaction(
        &mut self,
        summary: &Message,
        kept: usize,
    ) -> Result<(), JournalError> {
        self.append(Entry::Compaction {
            summary: summary.clone(),
            kept,
        })
    }

    fn append(&mut self, entry: Entry) -> Result<(), JournalError> {
        let mut line = serde_json::to_string(&Line {
            v: FORMAT_VERSION,
            entry,
        })
        .map_err(JournalError::Encode)?;
        line.push('\n');
        // One write call keeps the window for a torn line as small as the OS allows.
        self.file.write_all(line.as_bytes())?;
        self.entries += 1;
        Ok(())
    }
}

fn apply(messages: &mut Vec<Message>, entry: Entry) {
    match entry {
        Entry::Message { message } => messages.push(message),
        Entry::Compaction { summary, kept } => {
            let tail = messages.split_off(messages.len().saturating_sub(kept));
            messages.clear();
            messages.push(summary);
            messages.extend(tail);
        }
    }
}
