//! The per-session conversation journal: an append-only JSON-lines file holding exactly the
//! messages submitted to the model, including reasoning the server transcript omits.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
mod checkpoint;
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
        #[serde(default)]
        anchor: String,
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
    path: std::path::PathBuf,
    entries: usize,
}

impl Journal {
    pub(crate) fn transient() -> Self {
        Self {
            reported: None,
            degraded: false,
            file: None,
            path: Default::default(),
            entries: 0,
        }
    }
    /// Visit complete physical entries from a fixed length snapshot. Unlike
    /// opening a writer this never repairs a tail or publishes checkpoints.
    /// Compactions are boundaries, not a second copy of their input.
    pub fn scan(
        path: &Path,
        mut visit: impl FnMut(usize, Option<Message>) -> bool,
    ) -> Result<(), JournalError> {
        use std::io::Read;
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut reader = BufReader::new(file.take(size));
        let mut bytes = Vec::new();
        for line in 1.. {
            bytes.clear();
            let n = (&mut reader)
                .take(32 * 1024 * 1024)
                .read_until(b'\n', &mut bytes)?;
            if n == 0 {
                break;
            }
            if bytes.last() != Some(&b'\n') {
                if n == 32 * 1024 * 1024 {
                    return Err(JournalError::InvalidBoundary { line });
                }
                break;
            }
            let record: Line = serde_json::from_slice(&bytes)
                .map_err(|source| JournalError::Corrupt { line, source })?;
            if record.v != FORMAT_VERSION {
                return Err(JournalError::UnsupportedVersion {
                    line,
                    found: record.v,
                });
            }
            let message = match record.entry {
                Entry::Message { message, .. } => Some(message),
                Entry::Compaction { .. } => None,
            };
            if !visit(line, message) {
                break;
            }
        }
        Ok(())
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
        journal.append_compaction(messages, &[], degraded)?;
        if let Some(file) = &journal.file {
            file.sync_all()?;
        }
        drop(journal);
        // A different journal version may still contain the only copy of local work.
        if path.try_exists()? {
            std::fs::rename(
                path,
                path.with_extension(format!("{}.archived", uuid::Uuid::new_v4())),
            )?;
        }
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
        let saved = checkpoint::load(&file, path);
        let (mut messages, mut entries, mut degraded, mut offset) = saved.unwrap_or_default();
        file.seek(SeekFrom::Start(offset))?;
        let mut reader = BufReader::new(&file);
        let mut reported = None;
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            if line.last() != Some(&b'\n') {
                tracing::warn!("dropping a torn last journal line");
                file.set_len(offset)?;
                break;
            }
            let index = entries;
            let start = offset;
            offset += line.len() as u64;
            let parsed: Line =
                serde_json::from_slice(&line).map_err(|source| JournalError::Corrupt {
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
                    anchor,
                    mut prefix,
                    kept,
                    degraded: lost,
                } => {
                    let Some(cut) = messages.len().checked_sub(kept) else {
                        return Err(JournalError::InvalidBoundary { line: index + 1 });
                    };
                    prefix.extend(messages.drain(cut..).map(Message::retire_updates));
                    messages = prefix;
                    reported = None;
                    degraded |= lost;
                    if !anchor.is_empty() && start > 0 {
                        checkpoint::save(path, &messages, entries + 1, degraded, start, &line);
                    }
                }
            }
            entries += 1;
        }
        Ok((
            Journal {
                file: Some(file),
                path: path.to_owned(),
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
        self.append(
            None,
            Entry::Message {
                message: message.clone(),
                reported,
            },
        )
    }

    pub(crate) fn append_compaction(
        &mut self,
        prefix: Vec<Message>,
        tail: &[Message],
        degraded: bool,
    ) -> Result<(), JournalError> {
        self.append(
            Some(tail),
            Entry::Compaction {
                anchor: uuid::Uuid::new_v4().to_string(),
                prefix,
                kept: tail.len(),
                degraded,
            },
        )?;
        self.degraded |= degraded;
        Ok(())
    }

    fn append(&mut self, tail: Option<&[Message]>, entry: Entry) -> Result<(), JournalError> {
        let Some(file) = &mut self.file else {
            self.entries += 1;
            return Ok(());
        };
        let record = Line {
            v: FORMAT_VERSION,
            entry,
        };
        let mut line = serde_json::to_string(&record).map_err(JournalError::Encode)?;
        line.push('\n');
        // One write call keeps the window for a torn line as small as the OS allows.
        file.write_all(line.as_bytes())?;
        self.entries += 1;
        if self.entries > 1
            && let Some(tail) = tail
            && let Entry::Compaction {
                mut prefix,
                degraded,
                ..
            } = record.entry
            && let Ok(end) = file.stream_position()
        {
            prefix.extend_from_slice(tail);
            checkpoint::save(
                &self.path,
                &prefix,
                self.entries,
                self.degraded || degraded,
                end - line.len() as u64,
                line.as_bytes(),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn checkpoints_reject_other_histories_and_rebuild_after_interruption() {
        let dir = tempfile::tempdir().unwrap();
        let create = |name: &str| {
            let path = dir.path().join(name);
            let (mut log, _) = Journal::open(&path).unwrap();
            for _ in 0..100 {
                log.append_message(&Message::user_text("history")).unwrap();
            }
            let tail = Message::user_text(name);
            log.append_message(&tail).unwrap();
            for degraded in [true, false] {
                log.append_compaction(
                    vec![Message::user_text("summary")],
                    std::slice::from_ref(&tail),
                    degraded,
                )
                .unwrap();
            }
            log.append_response(
                &Message::user_text("increment"),
                Some(Reported {
                    messages: 3,
                    tokens: 50,
                    identity: "model".into(),
                }),
            )
            .unwrap();
            path
        };
        let path = create("one");
        let cache = path.with_extension("checkpoint");
        let other = create("two").with_extension("checkpoint");
        let check = || {
            let (log, msgs) = Journal::open(&path).unwrap();
            assert!(log.degraded);
            assert_eq!(log.entries, 104);
            assert_eq!(log.reported.unwrap().tokens, 50);
            assert_eq!(
                msgs,
                ["summary", "one", "increment"].map(Message::user_text)
            );
            assert!(checkpoint::load(log.file.as_ref().unwrap(), &path).is_some());
        };
        check();
        for invalid in [fs::read(other).unwrap(), vec![0; 100]] {
            fs::write(&cache, invalid).unwrap();
            assert!(checkpoint::load(&File::open(&path).unwrap(), &path).is_none());
            check();
        }
        fs::remove_file(&cache).unwrap();
        check();
        let len = fs::metadata(&path).unwrap().len();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"torn")
            .unwrap();
        check();
        assert_eq!(fs::metadata(&path).unwrap().len(), len);
        fs::create_dir(path.with_extension("checkpoint.tmp")).unwrap();
        fs::remove_file(&cache).unwrap();
        let (log, msgs) = Journal::open(&path).unwrap();
        assert!(log.degraded && !cache.exists());
        assert_eq!(msgs.len(), 3);
    }
}
