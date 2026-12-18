//! File operations relative to a pinned task directory. Never follow a symlink supplied by a task.
use meepo_protocol::{dispatch::Attachment, limits::MEDIA_MAX_BYTES};
use rustix::fs::{AtFlags, Mode, OFlags, mkdirat, openat, renameat, unlinkat};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

fn directory(parent: &File, name: &std::ffi::OsStr, create: bool) -> io::Result<File> {
    if create
        && let Err(error) = mkdirat(parent, name, Mode::RWXU)
        && error != rustix::io::Errno::EXIST
    {
        return Err(error.into());
    }
    Ok(openat(
        parent,
        name,
        OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::RDONLY,
        Mode::empty(),
    )?
    .into())
}

pub fn read(dir: &Path, path: &Path) -> io::Result<Vec<u8>> {
    let mut parent = File::open(dir)?;
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        let name = match part {
            Component::CurDir => continue,
            Component::Normal(name) => name,
            _ => return Err(io::Error::other("Use a task-relative filePath without ..")),
        };
        if parts.peek().is_some() {
            parent = directory(&parent, name, false)?;
            continue;
        }
        let file = File::from(openat(
            &parent,
            name,
            OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::RDONLY,
            Mode::empty(),
        )?);
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > MEDIA_MAX_BYTES as u64 {
            return Err(io::Error::other("Expected a regular file up to 10 MiB"));
        }
        let mut bytes = Vec::new();
        file.take(MEDIA_MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.is_empty() || bytes.len() > MEDIA_MAX_BYTES {
            return Err(io::Error::other("Send 1 byte to 10 MiB"));
        }
        return Ok(bytes);
    }
    Err(io::Error::other("Missing filePath"))
}

pub fn save(dir: &Path, attachment: &Attachment, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    if name.is_empty()
        || matches!(name, "." | "..")
        || name.contains(['/', '\\'])
        || name.contains(char::is_control)
        || name.len() > 255
    {
        return Err(io::Error::other("Invalid attachment name"));
    }
    let hash = format!(
        "{:x}",
        Sha256::digest(format!(
            "{}\0{}\0{}",
            attachment.message_id,
            attachment.kind.as_str(),
            attachment.file_key
        ))
    );
    let folder = directory(&File::open(dir)?, "attachments".as_ref(), true)?;
    let id = &hash[..24];
    let folder = directory(&folder, id.as_ref(), true)?;
    let tmp = uuid::Uuid::new_v4().to_string();
    let mut file = File::from(openat(
        &folder,
        &tmp,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    if let Err(err) = file
        .write_all(bytes)
        .and_then(|()| Ok(renameat(&folder, &tmp, &folder, name)?))
    {
        let _ = unlinkat(&folder, &tmp, AtFlags::empty());
        return Err(err);
    }
    Ok(Path::new("attachments").join(id).join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_local_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("test"), b"ok").unwrap();
        std::os::unix::fs::symlink("test", root.join("link")).unwrap();
        std::os::unix::fs::symlink(".", root.join("sub")).unwrap();
        File::create(root.join("empty")).unwrap();
        File::create(root.join("big"))
            .unwrap()
            .set_len(MEDIA_MAX_BYTES as u64 + 1)
            .unwrap();
        for invalid in ["link", "sub/test", "../test", "/test", "empty", "big", "."] {
            assert!(read(root, Path::new(invalid)).is_err(), "{invalid}");
        }
        assert_eq!(read(root, Path::new("./test")).unwrap(), b"ok");
    }
}
