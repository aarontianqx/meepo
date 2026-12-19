//! Serializes the tools that change one file, so two edits to it never interleave.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::sync::OwnedMutexGuard;

/// One lock per file being changed; files that nobody is changing hold no entry.
#[derive(Clone, Default)]
pub(crate) struct FileLocks {
    held: Arc<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>>,
}

/// Holds the lock of one file until dropped.
pub(crate) struct FileGuard {
    locks: FileLocks,
    key: PathBuf,
    lock: Arc<tokio::sync::Mutex<()>>,
    guard: Option<OwnedMutexGuard<()>>,
}

// New files use the nearest existing canonical ancestor, just like existing aliases.
pub fn key(path: &Path) -> PathBuf {
    for parent in path.ancestors() {
        if let Ok(base) = parent.canonicalize()
            && let Ok(rest) = path.strip_prefix(parent)
        {
            return if rest.as_os_str().is_empty() {
                base
            } else {
                base.join(rest)
            };
        }
    }
    path.into()
}

impl FileLocks {
    /// Waits until no other tool is changing `path`. Symlinks resolve first, so two names of one
    /// file share a lock.
    pub async fn lock(&self, path: &Path) -> FileGuard {
        let key = key(path);
        let lock = {
            let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            held.entry(key.clone()).or_default().clone()
        };
        let guard = lock.clone().lock_owned().await;
        FileGuard {
            locks: self.clone(),
            key,
            lock,
            guard: Some(guard),
        }
    }
}

impl Drop for FileGuard {
    fn drop(&mut self) {
        self.guard.take();
        let mut held = self.locks.held.lock().unwrap_or_else(|e| e.into_inner());
        // The map and this guard are the only holders when nobody waits.
        if Arc::strong_count(&self.lock) == 2 {
            held.remove(&self.key);
        }
    }
}

#[cfg(test)]
impl FileLocks {
    fn entries(&self) -> usize {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn a_second_change_to_the_same_file_waits() {
        let locks = FileLocks::default();
        let first = locks.lock(Path::new("/tmp/meepo-lock-a")).await;
        let waiting = {
            let locks = locks.clone();
            tokio::spawn(async move { locks.lock(Path::new("/tmp/meepo-lock-a")).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        drop(first);
        assert!(waiting.await.is_ok());
    }

    #[tokio::test]
    async fn other_files_do_not_wait() {
        let locks = FileLocks::default();
        let _first = locks.lock(Path::new("/tmp/meepo-lock-b")).await;
        let _second = locks.lock(Path::new("/tmp/meepo-lock-c")).await;
    }

    #[tokio::test]
    async fn the_entry_goes_when_the_last_holder_does() {
        let locks = FileLocks::default();
        let guard = locks.lock(Path::new("/tmp/meepo-lock-d")).await;
        assert_eq!(locks.entries(), 1);
        drop(guard);
        assert_eq!(locks.entries(), 0);
    }
}
