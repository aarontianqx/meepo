//! A single role file or a directory with one level of independently removable
//! installations. Relative component paths belong to the declaring file.
use serde::de::DeserializeOwned;
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
pub enum Role {
    Server,
    Worker,
}

pub async fn identity_files<T: DeserializeOwned>(
    root: &Path,
    role: Role,
) -> io::Result<Vec<(PathBuf, T)>> {
    let file = match role {
        Role::Server => "server.toml",
        Role::Worker => "worker.toml",
    };
    let mut files = vec![];
    if tokio::fs::metadata(root).await?.is_dir() {
        let mut entries = tokio::fs::read_dir(root).await?;
        let base = root.join(file);
        if tokio::fs::try_exists(&base).await? {
            files.push(base)
        }
        while let Some(entry) = entries.next_entry().await? {
            if entry.file_name().as_encoded_bytes().starts_with(b".")
                || !entry.file_type().await?.is_dir()
            {
                continue;
            }
            let candidate = entry.path().join(file);
            if tokio::fs::try_exists(&candidate).await? {
                files.push(candidate)
            }
        }
        files.sort();
        if files.is_empty() {
            return Err(io::Error::other(format!(
                "No {file} found in {}",
                root.display()
            )));
        }
    } else {
        files.push(root.to_owned())
    }
    let mut out = Vec::new();
    for path in files {
        let text = tokio::fs::read_to_string(&path).await.map_err(|e| {
            io::Error::other(format!("Cannot read {} ({})", path.display(), e.kind()))
        })?;
        // TOML's default diagnostic includes the source line, which can contain secrets.
        let data = toml::from_str(&text).map_err(|e| {
            let line = e.span().map_or(1, |s| {
                text.as_bytes()[..s.start]
                    .iter()
                    .filter(|b| **b == b'\n')
                    .count()
                    + 1
            });
            io::Error::other(format!(
                "Invalid configuration in {} near line {line}",
                path.display()
            ))
        })?;
        out.push((path, data));
    }
    Ok(out)
}
