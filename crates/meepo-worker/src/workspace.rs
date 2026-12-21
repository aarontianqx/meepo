//! Switch workspace only under the registry's per-session writer reservation.

use crate::run::{journal_path, session_dir};
use std::{fs, io, path::Path};

pub fn epoch(journal: &Path) -> io::Result<u64> {
    match fs::read_to_string(journal.with_extension("epoch")) {
        Ok(value) => value.parse().map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

pub fn prepare(root: &Path, id: &str, wanted: u64) -> io::Result<()> {
    let journal = journal_path(root, id);
    let previous = epoch(&journal)?;
    if previous == wanted {
        return Ok(());
    }
    if previous > wanted {
        return Err(io::Error::other("stale workspace binding"));
    }
    fs::create_dir_all(root.join("journals"))?;
    let archive = root.join("archives").join(id).join(previous.to_string());
    // Publish the epoch last. After interruption, only the remaining moves are needed.
    for (src, name) in [
        (session_dir(root, id), "workspace"),
        (journal.clone(), "journal.jsonl"),
        (journal.with_extension("agents"), "agents"),
        (journal.with_extension("checkpoint"), "journal.checkpoint"),
    ] {
        match fs::symlink_metadata(&src) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => {
                result?;
            }
        }
        fs::create_dir_all(&archive)?;
        let dst = archive.join(name);
        if fs::symlink_metadata(&dst).is_ok() {
            return Err(io::Error::other("workspace archive conflict"));
        }
        fs::rename(src, dst)?;
    }
    let tmp = journal.with_extension("epoch.tmp");
    fs::write(&tmp, wanted.to_string())?;
    fs::rename(tmp, journal.with_extension("epoch"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[test]
fn interrupted_move_preserves_every_generation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let journal = journal_path(root, "s");
    let task = session_dir(root, "s");
    fs::create_dir_all(&task).unwrap();
    fs::create_dir_all(journal.with_extension("agents")).unwrap();
    fs::write(&journal, "old").unwrap();
    let archive = root.join("archives/s/0");
    fs::create_dir_all(&archive).unwrap();
    fs::write(archive.join("journal.jsonl"), "conflict").unwrap();
    assert!(prepare(root, "s", 2).is_err());
    assert_eq!(fs::read_to_string(&journal).unwrap(), "old");
    fs::remove_file(archive.join("journal.jsonl")).unwrap();
    prepare(root, "s", 2).unwrap();
    assert!(archive.join("agents").exists() && archive.join("workspace").exists());
    fs::write(&journal, "new").unwrap();
    prepare(root, "s", 2).unwrap();
    assert!(prepare(root, "s", 1).is_err());
    assert_eq!(fs::read_to_string(journal).unwrap(), "new");
}
