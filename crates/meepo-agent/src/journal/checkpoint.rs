//! Each compaction carries a unique anchor. Check it against the append-only journal before
//! using a snapshot, even if the path and length match a different session generation.
use super::{FORMAT_VERSION, File, Message, Path, Seek, SeekFrom};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
};

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
    start: u64,
    end: u64,
    entries: usize,
    degraded: bool,
}

pub(super) fn load(file: &File, path: &Path) -> Option<(Vec<Message>, usize, bool, u64)> {
    let bytes = fs::read(path.with_extension("checkpoint")).ok()?;
    let (digest, payload) = bytes.split_at_checked(32)?;
    let (header, messages): (Header, Vec<Message>) = serde_json::from_slice(payload).ok()?;
    if header.version != FORMAT_VERSION
        || header.end > file.metadata().ok()?.len()
        || header.start >= header.end
    {
        return None;
    }
    let mut reader = file.try_clone().ok()?;
    reader.seek(SeekFrom::Start(header.start)).ok()?;
    let mut hash = Sha256::new();
    hash.update(payload);
    let len = header.end - header.start;
    if io::copy(&mut reader.take(len), &mut hash).ok()? != len || &hash.finalize()[..] != digest {
        return None;
    }
    Some((messages, header.entries, header.degraded, header.end))
}

pub(super) fn save(
    path: &Path,
    messages: &[Message],
    entries: usize,
    degraded: bool,
    start: u64,
    line: &[u8],
) {
    let header = Header {
        version: FORMAT_VERSION,
        start,
        end: start + line.len() as u64,
        entries,
        degraded,
    };
    let write = || -> io::Result<()> {
        let bytes = serde_json::to_vec(&(header, messages))?;
        let tmp = path.with_extension("checkpoint.tmp");
        let mut f = File::create(&tmp)?;
        f.write_all(
            &Sha256::new()
                .chain_update(&bytes)
                .chain_update(line)
                .finalize(),
        )?;
        f.write_all(&bytes)?;
        fs::rename(tmp, path.with_extension("checkpoint"))
    };
    if let Err(error) = write() {
        tracing::warn!(%error,"could not cache journal checkpoint");
    }
}
