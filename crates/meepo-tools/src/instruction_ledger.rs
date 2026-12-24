//! The record of which project instructions a conversation holds, and what to carry over when
//! its history is compacted.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::instruction_files::{
    INSTRUCTIONS_FILE, InstructionFile, directories_between, project_root, read_instruction,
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
    state: Mutex<RuleState>,
    worker_file: std::sync::OnceLock<PathBuf>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct RuleState {
    /// Instruction file to the digest of the content the conversation currently holds.
    seen: HashMap<PathBuf, String>,
    // Only completed batches can authorize another write. Parallel tools may
    // already have reserved a marker in seen without returning it to the model.
    #[serde(skip)]
    delivered: HashMap<PathBuf, String>,
    #[serde(skip)]
    watched: Vec<PathBuf>,
    /// Instruction files known to the conversation with their project root, least recent first.
    files: Vec<(PathBuf, PathBuf)>,
    /// Project roots, least recently touched first.
    projects: Vec<PathBuf>,
    /// The project the model was last told is active.
    announced: Option<PathBuf>,
}

impl RuleState {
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
    pub fn set_worker_file(&self, path: Option<PathBuf>) {
        if let Some(path) = path {
            let _ = self.worker_file.set(path);
        }
    }
    pub(crate) fn is_worker_file(&self, path: &Path) -> bool {
        self.worker_file.get().is_some_and(|file| {
            file == path
                || file
                    .canonicalize()
                    .is_ok_and(|f| path.canonicalize().is_ok_and(|p| p == f))
        })
    }
    pub fn confined(limits: InstructionLimits, root: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            boundary: Some(root),
            limits,
            worker_file: Default::default(),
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
            worker_file: Default::default(),
            state: Mutex::default(),
        })
    }

    /// Only a structured journal checkpoint establishes delivery. Never
    /// infer file access or authority from arbitrary text in a tool result.
    pub fn snapshot(&self) -> RuleState {
        self.lock().clone()
    }
    pub fn restore(&self, mut state: RuleState) {
        state.delivered.clone_from(&state.seen);
        *self.lock() = state;
    }
    pub fn fork(&self) -> Arc<Self> {
        Arc::new(Self {
            boundary: self.boundary.clone(),
            limits: self.limits,
            worker_file: self.worker_file.clone(),
            state: Mutex::new(self.snapshot()),
        })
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

    pub fn active_root(&self) -> Option<PathBuf> {
        self.lock().projects.last().cloned()
    }

    /// Recheck previously touched directories, including ones without rules.
    pub fn observe(
        &self,
        prior: &std::collections::BTreeMap<PathBuf, String>,
        notes: &mut Vec<String>,
    ) -> std::collections::BTreeMap<PathBuf, String> {
        let mut state = self.lock();
        let mut paths = state.watched.clone();
        paths.extend(prior.keys().filter(|p| !state.watched.contains(p)).cloned());
        let mut current = std::collections::BTreeMap::new();
        for path in paths.into_iter().take(128) {
            if !self.permits(&path) && self.boundary.is_some() && path.exists() {
                continue;
            }
            let version = read_instruction(path.clone(), Path::new(""), 0)
                .map(|f| f.digest)
                .unwrap_or_default();
            let changed = prior
                .get(&path)
                .map_or(!version.is_empty(), |old| old != &version);
            if changed && state.seen.get(&path) != Some(&version) {
                state.seen.remove(&path);
                let action = if version.is_empty() {
                    "removed or unavailable. Discard earlier rules."
                } else {
                    "changed. Read before working here."
                };
                notes.push(format!("Project rules {} {action}", path.display()));
            }
            current.insert(path, version);
        }
        let seen = state.seen.clone();
        state.delivered = seen;
        current
    }

    pub(crate) fn collect(
        &self,
        task_dir: &Path,
        touched: &[PathBuf],
        mut room: usize,
        guard: bool,
    ) -> (bool, Vec<String>) {
        let task_dir = task_dir
            .canonicalize()
            .unwrap_or_else(|_| task_dir.to_path_buf());
        let mut directories: Vec<(PathBuf, PathBuf)> = Vec::new();
        for path in touched {
            if !guard && !path.exists() {
                continue;
            }
            let Some(path) = path.ancestors().find_map(|p| p.canonicalize().ok()) else {
                continue;
            };
            if path.to_str().is_none() {
                continue;
            }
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
        let mut blocked = false;
        for (dir, root) in directories {
            let path = dir.join(INSTRUCTIONS_FILE);
            state.watched.retain(|p| p != &path);
            state.watched.insert(0, path);
            state.watched.truncate(128);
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
            if guard && state.delivered.get(&file) != Some(&digest) {
                blocked = true;
            }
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
        (blocked, blocks)
    }

    fn lock(&self) -> MutexGuard<'_, RuleState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl InstructionLedger {
    /// Rebuild the project portion on a fork. Only a committed compaction
    /// replaces the live ledger with this snapshot.
    pub fn carry_over(&self) -> Option<String> {
        let mut state = self.lock();
        let mut next = HashMap::new();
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
