//! File ownership is independent of the per-execution capability table.
use std::{
    fs::{self, File},
    io::{self, ErrorKind},
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, symlink},
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tokio::net::UnixListener;

pub(super) struct Paths {
    data: PathBuf,
    pub socket: PathBuf,
    pub path: String,
}

fn private(dir: &Path) -> bool {
    dir.symlink_metadata().is_ok_and(|m| {
        m.is_dir() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o777 == 0o700
    })
}

fn prepare(dir: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() == ErrorKind::AlreadyExists && private(dir) => Ok(()),
        result => result,
    }
}

impl Paths {
    pub fn new(data: &Path, runtime: Option<PathBuf>) -> io::Result<Self> {
        let data = data.canonicalize()?;
        let bin = data.join("bin");
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into()),
        )))
        .map_err(io::Error::other)?;
        let socket = match runtime.filter(|p| p.is_absolute() && private(p)) {
            Some(root) => {
                let key = format!("{:x}", Sha256::digest(data.as_os_str().as_encoded_bytes()));
                root.join(format!("meepo-{}", &key[..16]))
            }
            None => data.join("run"),
        }
        .join("cli.sock");
        let path = path
            .into_string()
            .map_err(|_| io::Error::other("CLI PATH must be UTF-8"))?;
        if socket.to_str().is_none() {
            return Err(io::Error::other("CLI socket path must be UTF-8"));
        }
        Ok(Self { data, socket, path })
    }

    pub fn bind(&self) -> io::Result<Endpoint> {
        // Lock before touching either path, including on a stale-socket restart.
        let lock = File::open(&self.data)?;
        lock.try_lock()
            .map_err(|e| io::Error::other(format!("cannot lock Worker data directory: {e}")))?;
        let bin = self.data.join("bin");
        prepare(&bin)?;
        let link = bin.join("meepo");
        let exe = std::env::current_exe()?;
        match fs::read_link(&link) {
            Ok(target) if target == exe => {}
            Ok(_) => {
                fs::remove_file(&link)?;
                symlink(exe, &link)?;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => symlink(exe, &link)?,
            Err(e) => return Err(e),
        }
        let dir = self
            .socket
            .parent()
            .ok_or_else(|| io::Error::other("missing socket directory"))?;
        prepare(dir)?;
        if self
            .socket
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket())
        {
            fs::remove_file(&self.socket)?;
        }
        let listener = UnixListener::bind(&self.socket)?;
        Ok(Endpoint {
            listener,
            socket: self.socket.clone(),
            lock,
        })
    }
}

pub(super) struct Endpoint {
    pub listener: UnixListener,
    socket: PathBuf,
    lock: File,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if self
            .socket
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket())
        {
            let _ = fs::remove_file(&self.socket);
        }
        // Another thread may have forked a child that still holds the descriptor
        // until exec. Release our directory lock before an immediate restart.
        let _ = self.lock.unlock();
    }
}

impl Paths {
    pub fn install<'a>(&self, names: impl Iterator<Item = &'a String>) -> io::Result<()> {
        let bin = self.data.join("bin");
        let names: std::collections::HashSet<_> = names.collect();
        for e in fs::read_dir(&bin)? {
            let e = e?;
            if fs::read_link(e.path()).is_ok_and(|t| t == Path::new("meepo"))
                && !names.iter().any(|s| e.file_name() == s.as_str())
            {
                fs::remove_file(e.path())?;
            }
        }
        for name in names {
            let path = bin.join(name);
            if !fs::read_link(&path).is_ok_and(|t| t == Path::new("meepo")) {
                symlink("meepo", path)?;
            }
        }
        Ok(())
    }
}
