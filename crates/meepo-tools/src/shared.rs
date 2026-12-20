//! Sessions have a common lock table and one read set per agent.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::{InstructionLedger, Workspace, file_lock::FileLocks};

#[derive(Default, Clone)]
pub struct SharedFiles(FileLocks);
type Versions = Arc<Mutex<HashMap<PathBuf, [u8; 32]>>>;

impl SharedFiles {
    pub fn tools(
        &self,
        workspace: &Workspace,
        env: Vec<(String, String)>,
        ledger: &Arc<InstructionLedger>,
        image_input: bool,
        readonly: bool,
    ) -> Vec<Arc<dyn Tool>> {
        let versions = Versions::default();
        crate::build(workspace, env, ledger, image_input, readonly)
            .into_iter()
            .map(|inner| {
                Arc::new(Checked {
                    inner,
                    workspace: workspace.clone(),
                    locks: self.0.clone(),
                    versions: versions.clone(),
                    readonly,
                }) as Arc<dyn Tool>
            })
            .collect()
    }
}

struct Checked {
    inner: Arc<dyn Tool>,
    workspace: Workspace,
    locks: FileLocks,
    versions: Versions,
    readonly: bool,
}

fn reject(text: &str) -> ToolOutput {
    ToolOutput {
        text: text.into(),
        is_error: true,
        ..Default::default()
    }
}

async fn version(path: &Path, cancel: &CancellationToken) -> std::io::Result<[u8; 32]> {
    use tokio::io::AsyncReadExt;
    if !tokio::fs::metadata(path).await?.is_file() {
        return Err(std::io::Error::other("expected regular file"));
    }
    let mut f = tokio::fs::File::open(path).await?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 65536];
    loop {
        if cancel.is_cancelled() {
            return Err(std::io::Error::other("Cancelled"));
        }
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash.finalize().into())
}

#[async_trait]
impl Tool for Checked {
    fn spec(&self) -> ToolSpec {
        let mut spec = self.inner.spec();
        if matches!(spec.name.as_str(), "write" | "edit") {
            spec.description.push_str(" Read an existing file first. If changed by another agent, read it again before retrying.");
        }
        spec
    }
    async fn call(&self, id: &str, mut args: Value, cancel: CancellationToken) -> ToolOutput {
        let name = self.inner.spec().name;
        let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let target = if name == "read" {
            self.workspace.resolve_for_read(path)
        } else {
            self.workspace.resolve(path)
        };
        if self.readonly {
            let Ok(root) = self.workspace.root().canonicalize() else {
                return reject("Workspace unavailable");
            };
            let Ok(resolved) = target.canonicalize() else {
                return reject("Path unavailable in this session directory");
            };
            if !meepo_protocol::tool::LOCAL_READ_ONLY.contains(&name.as_str())
                || !args.is_object()
                || !resolved.starts_with(root)
                || !(resolved.is_file() || resolved.is_dir())
            {
                return reject("Read-only access is limited to this session directory");
            }
            let Some(path) = resolved.to_str() else {
                return reject("Expected a UTF-8 path");
            };
            args["path"] = Value::String(path.to_owned());
            return self.inner.call(id, args, cancel).await;
        }
        if !matches!(name.as_str(), "read" | "write" | "edit") {
            return self.inner.call(id, args, cancel).await;
        }
        let key = crate::file_lock::key(&target);
        let _guard = self.locks.lock(&key).await;
        if cancel.is_cancelled() {
            return reject("Cancelled");
        }
        let before = self
            .versions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .copied();
        if name != "read" {
            let unchanged = match version(&target, &cancel).await {
                Ok(current) => Some(current) == before,
                Err(e) => {
                    e.kind() == std::io::ErrorKind::NotFound
                        && before.is_none()
                        && !target.is_symlink()
                }
            };
            if !unchanged {
                return reject(
                    "Missing or stale file baseline. Read the file again before changing it.",
                );
            }
        }
        let result = self.inner.call(id, args, cancel.clone()).await;
        if !result.is_error
            && let Ok(current) = version(&target, &cancel).await
        {
            self.versions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, current);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn readers_do_not_share_versions_or_escape_via_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("session");
        std::fs::create_dir_all(&root).unwrap();
        let external = dir.path().join("other");
        std::fs::write(&external, "outside").unwrap();
        std::os::unix::fs::symlink(&external, root.join("link")).unwrap();
        let shared = SharedFiles::default();
        let tools = |ro| {
            shared
                .tools(
                    &Workspace::new(root.clone()),
                    vec![],
                    &InstructionLedger::new(Default::default()),
                    false,
                    ro,
                )
                .into_iter()
                .map(|t| (t.spec().name, t))
                .collect::<HashMap<_, _>>()
        };
        let (a, b, c) = (tools(false), tools(false), tools(true));
        let call = |t: Arc<dyn Tool>, args| async move {
            t.call("test", args, CancellationToken::new())
                .await
                .is_error
        };
        let write = json!({"path":"a","content":"hello"});
        assert!(!call(a["write"].clone(), write.clone()).await);
        assert!(call(b["write"].clone(), write.clone()).await);
        assert!(!call(b["read"].clone(), json!({"path":"a"})).await);
        assert!(!call(a["write"].clone(), json!({"path":"./a","content":"new"})).await);
        assert!(call(b["write"].clone(), write.clone()).await);
        assert!(!c.contains_key("bash"));
        assert!(call(c["read"].clone(), json!({"path":"link"})).await);
        assert!(call(c["grep"].clone(), json!({"path":"..","pattern":"hello"})).await);
    }
}
