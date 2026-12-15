//! Collects a command's output in bounded memory: the tail for display, the whole in a file when
//! it is too large to show.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::truncate::{MAX_BYTES, MAX_LINES, Truncation, truncate_tail};

/// Directory under a task directory that holds artifacts too large for the model's context.
pub(crate) const ARTIFACT_DIR: &str = ".tool-output";

/// What the output looks like when the command is done.
pub(crate) struct Snapshot {
    pub truncation: Truncation,
    /// Bytes of the last line, for the notice when a single line was cut.
    pub last_line_bytes: usize,
    /// Where the complete output went, when it did not fit.
    pub full_output: Option<PathBuf>,
}

/// Output of one command. Everything stays in memory while it is small; past the display limits
/// it is written to a file and only a rolling tail stays in memory.
pub(crate) struct OutputTail {
    task_dir: PathBuf,
    rolling: Vec<u8>,
    total_bytes: usize,
    newlines: usize,
    last_line_bytes: usize,
    spill: Option<(PathBuf, File)>,
    spill_failed: bool,
}

impl OutputTail {
    pub fn new(task_dir: &Path) -> Self {
        Self {
            task_dir: task_dir.to_path_buf(),
            rolling: Vec::new(),
            total_bytes: 0,
            newlines: 0,
            last_line_bytes: 0,
            spill: None,
            spill_failed: false,
        }
    }

    pub fn append(&mut self, data: &[u8]) {
        self.total_bytes += data.len();
        for line in data.split_inclusive(|&b| b == b'\n') {
            if line.ends_with(b"\n") {
                self.newlines += 1;
                self.last_line_bytes = 0;
            } else {
                self.last_line_bytes += line.len();
            }
        }
        if self.spill.is_none() && !self.spill_failed && self.too_large_to_show() {
            self.start_spill();
        }
        self.rolling.extend_from_slice(data);
        if let Some((_, file)) = &mut self.spill
            && file.write_all(data).is_err()
        {
            self.spill_failed = true;
            self.spill = None;
        }
        let keep = MAX_BYTES * 2;
        if self.rolling.len() > keep {
            self.rolling.drain(..self.rolling.len() - keep);
        }
    }

    /// The display text and the file with everything, when there is one.
    pub fn snapshot(&self) -> Snapshot {
        let text = String::from_utf8_lossy(&self.rolling);
        let mut truncation = truncate_tail(&text);
        if truncation.truncated() {
            // The rolling tail only holds the end; the counts are those of the whole output.
            truncation.total_bytes = self.total_bytes;
            truncation.total_lines = self.total_lines();
        }
        Snapshot {
            last_line_bytes: self.last_line_bytes,
            full_output: self.spill.as_ref().map(|(path, _)| path.clone()),
            truncation,
        }
    }

    fn total_lines(&self) -> usize {
        self.newlines + usize::from(self.last_line_bytes > 0)
    }

    fn too_large_to_show(&self) -> bool {
        self.total_bytes > MAX_BYTES || self.total_lines() > MAX_LINES
    }

    /// Starts the file with what came before the current chunk. All of it is still in `rolling`:
    /// a spill starts as soon as the output passes the display limit, long before the rolling
    /// tail drops anything.
    fn start_spill(&mut self) {
        let dir = self.task_dir.join(ARTIFACT_DIR);
        let path = dir.join(format!("bash-{}.log", Uuid::new_v4()));
        let created = std::fs::create_dir_all(&dir).and_then(|()| {
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
        });
        match created {
            Ok(mut file) => match file.write_all(&self.rolling) {
                Ok(()) => self.spill = Some((path, file)),
                Err(_) => self.spill_failed = true,
            },
            Err(_) => self.spill_failed = true,
        }
    }
}
