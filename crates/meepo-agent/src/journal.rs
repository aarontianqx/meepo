//! The per-session conversation journal: an append-only JSON-lines file holding exactly the
//! messages submitted to the model, including reasoning the server transcript omits.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::message::Message;

/// Version written into every line; reading any other version is refused.
const FORMAT_VERSION: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Reported {
    pub tokens: u64,
    pub messages: usize,
    pub identity: String,
}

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
    #[error("journal line {line} references a missing history boundary")]
    InvalidBoundary { line: usize },
    #[error("journal entry cannot be encoded: {0}")]
    Encode(serde_json::Error),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Entry {
    Message {
        message: Message,
        reported: Option<Reported>,
    },

    Compaction {
        prefix: Vec<Message>,
        degraded: bool,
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
    pub(crate) reported: Option<Reported>,
    pub(crate) degraded: bool,
    file: Option<File>,
    entries: usize,
}

impl Journal {
    pub(crate) fn transient() -> Self {
        Self {
            reported: None,
            degraded: false,
            file: None,
            entries: 0,
        }
    }
    /// Only a complete first line can prove this is a usable local generation.
    pub fn current(path: &Path) -> Result<bool, JournalError> {
        use std::io::{BufRead, BufReader};
        #[derive(Deserialize)]
        struct Header {
            v: u32,
        }
        let file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let mut first = Vec::new();
        BufReader::new(file).read_until(b'\n', &mut first)?;
        if first.last() != Some(&b'\n') {
            return Ok(false);
        }
        let header: Header = serde_json::from_slice(&first)
            .map_err(|source| JournalError::Corrupt { line: 1, source })?;
        Ok(header.v == FORMAT_VERSION)
    }
    pub fn seed(path: &Path, messages: Vec<Message>, degraded: bool) -> Result<(), JournalError> {
        let tmp = path.with_extension("rebuilding");
        File::create(&tmp)?;
        let (mut journal, _) = Self::open(&tmp)?;
        journal.append_compaction(messages, 0, degraded)?;
        if let Some(file) = &journal.file {
            file.sync_all()?;
        }
        drop(journal);
        std::fs::rename(tmp, path)?;
        Ok(())
    }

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
        let mut content = Vec::new();
        file.read_to_end(&mut content)?;

        let complete = content
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |last| last + 1);
        if complete < content.len() {
            tracing::warn!(path = %path.display(), "dropping a torn last journal line");
            file.set_len(complete as u64)?;
        }

        let mut messages = Vec::new();
        let mut entries = 0;
        let mut reported = None;
        let mut degraded = false;
        for (index, line) in content[..complete]
            .split_inclusive(|b| *b == b'\n')
            .enumerate()
        {
            let parsed: Line =
                serde_json::from_slice(line).map_err(|source| JournalError::Corrupt {
                    line: index + 1,
                    source,
                })?;
            if parsed.v != FORMAT_VERSION {
                return Err(JournalError::UnsupportedVersion {
                    line: index + 1,
                    found: parsed.v,
                });
            }
            match parsed.entry {
                Entry::Message {
                    message,
                    reported: sample,
                } => {
                    if let Some(sample) = sample {
                        if sample.messages != messages.len() + 1 {
                            return Err(JournalError::InvalidBoundary { line: index + 1 });
                        }
                        reported = Some(sample);
                    } else if matches!(&message, Message::Assistant { .. }) {
                        reported = None;
                    }
                    messages.push(message);
                }
                Entry::Compaction {
                    mut prefix,
                    kept,
                    degraded: lost,
                } => {
                    let Some(cut) = messages.len().checked_sub(kept) else {
                        return Err(JournalError::InvalidBoundary { line: index + 1 });
                    };
                    prefix.extend(messages.drain(cut..));
                    messages = prefix;
                    reported = None;
                    degraded |= lost;
                }
            }
            entries += 1;
        }
        Ok((
            Journal {
                file: Some(file),
                entries,
                reported,
                degraded,
            },
            messages,
        ))
    }

    /// Number of entries written so far; every emitted event carries it so callers can see that
    /// the journal already holds what the event announces.
    pub fn entries(&self) -> usize {
        self.entries
    }

    /// Appends one message. Written synchronously, before any event announces it.
    pub fn append_message(&mut self, message: &Message) -> Result<(), JournalError> {
        self.append_response(message, None)
    }

    pub(crate) fn append_response(
        &mut self,
        message: &Message,
        reported: Option<Reported>,
    ) -> Result<(), JournalError> {
        self.append(Entry::Message {
            message: message.clone(),
            reported,
        })
    }

    pub(crate) fn append_compaction(
        &mut self,
        prefix: Vec<Message>,
        kept: usize,
        degraded: bool,
    ) -> Result<(), JournalError> {
        self.append(Entry::Compaction {
            prefix,
            kept,
            degraded,
        })?;
        self.degraded |= degraded;
        Ok(())
    }

    fn append(&mut self, entry: Entry) -> Result<(), JournalError> {
        let Some(file) = &mut self.file else {
            self.entries += 1;
            return Ok(());
        };
        let mut line = serde_json::to_string(&Line {
            v: FORMAT_VERSION,
            entry,
        })
        .map_err(JournalError::Encode)?;
        line.push('\n');
        // One write call keeps the window for a torn line as small as the OS allows.
        file.write_all(line.as_bytes())?;
        self.entries += 1;
        Ok(())
    }
}
