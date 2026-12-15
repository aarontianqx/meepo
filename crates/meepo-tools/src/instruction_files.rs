//! Finding and rendering the `AGENTS.md` files that apply to a directory.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::truncate::head_within;

/// The only file name recognized as project instructions.
pub(crate) const INSTRUCTIONS_FILE: &str = "AGENTS.md";

const MARKER_PREFIX: &str = "[Project instructions: ";
const MARKER_DIVIDER: &str = " — applies to files under ";

/// Instruction files are read up to this size; the digest covers what was read.
const MAX_READ_BYTES: u64 = 1024 * 1024;

/// One `AGENTS.md` ready to append to a tool result.
pub(crate) struct InstructionFile {
    pub file: PathBuf,
    /// First 12 hex digits of the SHA-256 of the file's content.
    pub digest: String,
    /// The marker line and the (possibly cut) content.
    pub block: String,
}

/// The project a directory belongs to: its nearest ancestor with a `.git`, else the task
/// directory when the directory is inside it, else none. All paths are canonical.
pub(crate) fn project_root(dir: &Path, task_dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .map(Path::to_path_buf)
        .or_else(|| dir.starts_with(task_dir).then(|| task_dir.to_path_buf()))
}

/// The directories from `root` down to `dir`, root first. `dir` must be inside `root`.
pub(crate) fn directories_between(root: &Path, dir: &Path) -> Vec<PathBuf> {
    let mut chain: Vec<PathBuf> = dir
        .ancestors()
        .take_while(|ancestor| ancestor.starts_with(root))
        .map(Path::to_path_buf)
        .collect();
    chain.reverse();
    chain
}

/// Reads the instruction file `file` of the project `root`, if it exists, cut to `limit` bytes.
pub(crate) fn read_instruction(
    file: PathBuf,
    root: &Path,
    limit: usize,
) -> Option<InstructionFile> {
    if !file.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(&file)
        .ok()?
        .take(MAX_READ_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let text = String::from_utf8_lossy(&bytes);
    let shown = head_within(&text, limit);
    let cut = if shown.len() < text.len() {
        format!("\n[truncated; read {} for the rest]", file.display())
    } else {
        String::new()
    };
    let block = format!(
        "{MARKER_PREFIX}{} (project {}, sha256:{digest}){MARKER_DIVIDER}{}]\n{shown}{cut}",
        file.display(),
        root.display(),
        file.parent().unwrap_or(root).display(),
    );
    Some(InstructionFile {
        file,
        digest,
        block,
    })
}

/// What a marker line says about the file it introduces.
#[derive(Debug, PartialEq)]
pub(crate) struct Marker {
    pub file: PathBuf,
    pub root: PathBuf,
    pub digest: String,
}

/// The marker a line holds, or none when the line is not a marker.
pub(crate) fn parse_marker(line: &str) -> Option<Marker> {
    let line = line.strip_prefix(MARKER_PREFIX)?;
    let (head, _) = line.rsplit_once(MARKER_DIVIDER)?;
    let head = head.strip_suffix(')')?;
    let (head, digest) = head.rsplit_once(", sha256:")?;
    let (file, root) = head.rsplit_once(" (project ")?;
    Some(Marker {
        file: PathBuf::from(file),
        root: PathBuf::from(root),
        digest: digest.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rendered_marker_parses_back() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.path().join("AGENTS.md"), "be kind").unwrap_or_else(|e| panic!("{e}"));
        let found = read_instruction(dir.path().join(INSTRUCTIONS_FILE), dir.path(), 16 * 1024)
            .unwrap_or_else(|| panic!("no file"));
        let first_line = found.block.lines().next().unwrap_or_default();
        assert_eq!(
            parse_marker(first_line),
            Some(Marker {
                file: found.file.clone(),
                root: dir.path().to_path_buf(),
                digest: found.digest.clone()
            })
        );
        assert!(found.block.ends_with("\nbe kind"));
        assert_eq!(found.digest.len(), 12);
    }

    #[test]
    fn a_long_file_is_cut_with_a_pointer() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.path().join("AGENTS.md"), "x".repeat(3000))
            .unwrap_or_else(|e| panic!("{e}"));
        let found = read_instruction(dir.path().join(INSTRUCTIONS_FILE), dir.path(), 1024)
            .unwrap_or_else(|| panic!("none"));
        assert!(found.block.contains(&"x".repeat(1024)));
        assert!(!found.block.contains(&"x".repeat(1025)));
        assert!(found.block.contains("[truncated; read "));
    }

    #[test]
    fn other_lines_are_not_markers() {
        assert_eq!(parse_marker("[Project instructions: broken"), None);
        assert_eq!(parse_marker("plain text"), None);
    }

    #[test]
    fn the_chain_runs_from_the_root_down() {
        let chain = directories_between(Path::new("/r"), Path::new("/r/a/b"));
        assert_eq!(
            chain,
            [
                PathBuf::from("/r"),
                PathBuf::from("/r/a"),
                PathBuf::from("/r/a/b")
            ]
        );
    }
}
