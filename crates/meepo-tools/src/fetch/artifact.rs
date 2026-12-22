//! Pin the task directory and each child so a workspace symlink cannot redirect a write.
use crate::output_tail::ARTIFACT_DIR;
use rustix::fs::{self, Mode, OFlags};
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
};
use uuid::Uuid;

pub(super) fn save(root: &Path, body: &str) -> io::Result<String> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
    let mut dir = fs::open(root, flags, Mode::empty())?;
    for name in [ARTIFACT_DIR, "web"] {
        match fs::mkdirat(&dir, name, Mode::RWXU) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
        dir = fs::openat(&dir, name, flags, Mode::empty())?;
    }
    let name = format!("{}.md", Uuid::new_v4());
    let mut file = File::from(fs::openat(
        &dir,
        &name,
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    if let Err(e) = file.write_all(body.as_bytes()) {
        let _ = fs::unlinkat(&dir, &name, fs::AtFlags::empty());
        return Err(e);
    }
    Ok(format!("{ARTIFACT_DIR}/web/{name}"))
}
