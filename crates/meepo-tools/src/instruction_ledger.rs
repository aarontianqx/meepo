//! The record of which project instructions a conversation holds, and what to carry over when
//! its history is compacted.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use meepo_agent::{CarryOver, Message, Part};

use crate::instruction_files::{
    INSTRUCTIONS_FILE, InstructionFile, Marker, directories_between, parse_marker, project_root,
    read_instruction,
};

/// A carried file shorter than this is not worth including.
const MIN_CARRIED_BYTES: usize = 1024;

const CARRY_HEADING: &str = "[Project instructions carried over]";

/// Size limits for project instructions, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstructionLimits {
    file_bytes: usize,
    total_bytes: usize,
}

impl Default for InstructionLimits {
    fn default() -> Self {
        Self {
            file_bytes: 16 * 1024,
            total_bytes: 32 * 1024,
        }
    }
}

impl InstructionLimits {
    /// The per-file and the total limit, in bytes.
    pub fn sizes(&self) -> (usize, usize) {
        (self.file_bytes, self.total_bytes)
    }

    /// Limits of `file_bytes` per file and `total_bytes` carried per compaction. A file limit
    /// under 1 KiB would make carrying pointless, and one over the total could never be carried.
    pub fn new(file_bytes: usize, total_bytes: usize) -> Result<Self, String> {
        if file_bytes < MIN_CARRIED_BYTES {
            return Err(format!(
                "the per-file limit must be at least {MIN_CARRIED_BYTES} bytes"
            ));
        }
        if file_bytes > total_bytes {
            return Err("the per-file limit must not exceed the total limit".to_owned());
        }
        Ok(Self {
            file_bytes,
            total_bytes,
        })
    }
}

/// What the conversation holds of each project's instructions, rebuilt from the conversation
/// itself ([`restore`](Self::restore)) so a cold start, a compaction or a reset never leaves it
/// believing something was sent that is gone.
pub struct InstructionLedger {
    boundary: Option<PathBuf>,
    limits: InstructionLimits,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Instruction file to the digest of the content the conversation currently holds.
    seen: HashMap<PathBuf, String>,
    /// Instruction files known to the conversation with their project root, least recent first.
    files: Vec<(PathBuf, PathBuf)>,
    /// Project roots, least recently touched first.
    projects: Vec<PathBuf>,
    /// The project the model was last told is active.
    announced: Option<PathBuf>,
}

impl State {
    fn touch_project(&mut self, root: &Path) {
        self.projects.retain(|known| known != root);
        self.projects.push(root.to_path_buf());
    }

    fn touch_file(&mut self, file: &Path, root: &Path) {
        self.files.retain(|(known, _)| known != file);
        self.files.push((file.to_path_buf(), root.to_path_buf()));
    }

    /// Root files of all projects first (most recent project first), then nested files by
    /// recency, each with its project root.
    fn carry_order(&self) -> Vec<(PathBuf, PathBuf)> {
        let mut order: Vec<(PathBuf, PathBuf)> = self
            .projects
            .iter()
            .rev()
            .map(|root| (root.join(INSTRUCTIONS_FILE), root.clone()))
            .filter(|entry| self.files.contains(entry))
            .collect();
        for entry in self.files.iter().rev() {
            if !order.contains(entry) {
                order.push(entry.clone());
            }
        }
        order
    }
}

impl InstructionLedger {
    pub fn confined(limits: InstructionLimits, root: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            boundary: Some(root),
            limits,
            state: Mutex::default(),
        })
    }
    fn permits(&self, path: &Path) -> bool {
        self.boundary
            .as_ref()
            .is_none_or(|root| path.canonicalize().is_ok_and(|p| p.starts_with(root)))
    }
    /// An empty ledger that shows files within `limits`.
    pub fn new(limits: InstructionLimits) -> Arc<Self> {
        Arc::new(Self {
            boundary: None,
            limits,
            state: Mutex::default(),
        })
    }

    /// Replaces the record with what `messages` contain: the marker lines of earlier appends and
    /// of carried-over sections, in the order the conversation touched the projects.
    pub fn restore(&self, messages: &[Message]) {
        self.restore_after(&[], messages);
    }

    /// Like [`restore`](Self::restore), for a conversation whose older messages were replaced
    /// by a summary: `earlier` are the [`marker_lines`] of what the summary stands for.
    pub fn restore_after(&self, earlier: &[String], messages: &[Message]) {
        let mut state = State::default();
        let earlier = earlier.iter().filter_map(|line| parse_marker(line));
        for marker in earlier.chain(markers_in(messages)) {
            state.seen.insert(marker.file.clone(), marker.digest);
            state.touch_file(&marker.file, &marker.root);
            state.touch_project(&marker.root);
        }
        *self.lock() = state;
    }

    /// A note naming the project the agent works in, only when it changed since the last note
    /// (or since a compaction, whose summary may have dropped it).
    pub fn active_project_note(&self) -> Option<String> {
        let mut state = self.lock();
        let active = state.projects.last()?.clone();
        if state.announced.as_ref() == Some(&active) {
            return None;
        }
        // A path is always valid UTF-8 here (it came from a marker or a lossy display), so the
        // JSON string is the quoted path.
        let quoted = serde_json::to_string(&active.display().to_string()).ok()?;
        state.announced = Some(active);
        Some(format!("<active-project root={quoted}/>"))
    }

    /// The instruction blocks the touched paths call for that the conversation does not hold,
    /// root first, as many as fit in `room` bytes. What does not fit is left for a later touch.
    pub(crate) fn collect(
        &self,
        task_dir: &Path,
        touched: &[PathBuf],
        mut room: usize,
    ) -> Vec<String> {
        let task_dir = task_dir
            .canonicalize()
            .unwrap_or_else(|_| task_dir.to_path_buf());
        let mut directories: Vec<(PathBuf, PathBuf)> = Vec::new();
        for path in touched {
            let Ok(path) = path.canonicalize() else {
                continue;
            };
            let dir = if path.is_dir() {
                Some(path.as_path())
            } else {
                path.parent()
            };
            let Some(dir) = dir else { continue };
            let Some(root) = project_root(dir, &task_dir) else {
                continue;
            };
            for dir in directories_between(&root, dir) {
                if !directories.iter().any(|(known, _)| *known == dir) {
                    directories.push((dir, root.clone()));
                }
            }
        }

        // Check and record under one lock so two parallel calls never both send a file.
        let mut state = self.lock();
        let mut blocks = Vec::new();
        let mut full = false;
        for (dir, root) in directories {
            if !self.permits(&dir.join(INSTRUCTIONS_FILE)) {
                continue;
            }
            state.touch_project(&root);
            let Some(InstructionFile {
                file,
                digest,
                block,
            }) = read_instruction(dir.join(INSTRUCTIONS_FILE), &root, self.limits.file_bytes)
            else {
                continue;
            };
            state.touch_file(&file, &root);
            let cost = block.len() + 2;
            if full || state.seen.get(&file) == Some(&digest) {
                continue;
            }
            if cost > room {
                full = true;
                continue;
            }
            room -= cost;
            state.seen.insert(file, digest);
            blocks.push(block);
        }
        blocks
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl CarryOver for InstructionLedger {
    /// The instructions of the projects worked in, re-read from disk, for the note that replaces
    /// compacted history. A file whose current content the retained tail still holds is skipped.
    /// Afterwards the record equals what the new history contains, so whatever did not fit is
    /// sent again on its next touch.
    fn carry_over(&self, retained: &[Message]) -> Option<String> {
        let in_tail: HashMap<PathBuf, String> = markers_in(retained)
            .into_iter()
            .map(|marker| (marker.file, marker.digest))
            .collect();
        let mut state = self.lock();
        let mut next = in_tail.clone();
        let mut blocks = Vec::new();
        let mut remaining = self.limits.total_bytes;
        for (file, root) in state.carry_order() {
            let cap = self.limits.file_bytes.min(remaining);
            if cap < MIN_CARRIED_BYTES {
                break;
            }
            if !self.permits(&file) {
                continue;
            }
            let Some(found) = read_instruction(file.clone(), &root, cap) else {
                continue;
            };
            if in_tail.get(&file) == Some(&found.digest) {
                continue;
            }
            remaining = remaining.saturating_sub(found.block.len());
            next.insert(file, found.digest);
            blocks.push(found.block);
        }
        state.seen = next;
        // The compacted history may no longer contain the last announcement.
        state.announced = None;
        if blocks.is_empty() {
            return None;
        }
        let roots: Vec<String> = state
            .projects
            .iter()
            .rev()
            .map(|root| root.display().to_string())
            .collect();
        Some(format!(
            "{CARRY_HEADING}\nProjects worked in, most recent first: {}\n\n{}",
            roots.join(", "),
            blocks.join("\n\n")
        ))
    }
}

/// The instruction markers in the user and tool-result messages of a conversation, in order.
fn markers_in(messages: &[Message]) -> Vec<Marker> {
    marker_lines(messages)
        .iter()
        .filter_map(|line| parse_marker(line))
        .collect()
}

/// The lines of `messages` that introduce an instruction file, in order: what to keep of
/// messages that are about to be replaced by a summary.
pub fn marker_lines(messages: &[Message]) -> Vec<String> {
    let mut lines = Vec::new();
    for message in messages {
        let (Message::User { parts } | Message::ToolResult { parts, .. }) = message else {
            continue;
        };
        for part in parts {
            if let Part::Text { text } = part {
                lines.extend(
                    text.lines()
                        .filter(|line| parse_marker(line).is_some())
                        .map(str::to_owned),
                );
            }
        }
    }
    lines
}
