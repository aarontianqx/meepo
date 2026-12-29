//! The CLI is another entry point of the Worker executable. A private socket
//! binds a shell to one immutable Run. No server credentials are exported.
mod endpoint;
mod local;
mod query;

use crate::{
    run::{check_id, journal_path},
    run_channel::RunChannel,
};
use meepo_agent::ExecutionGate;
use query::Request;
use serde_json::Value;
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::Semaphore,
};
use tokio_util::sync::CancellationToken;

const SOCKET: &str = "MEEPO_CLI_SOCKET";
const CONTEXT: &str = "MEEPO_CLI_CONTEXT";
const MAX: u64 = 8192;
type Reply = Result<Value, String>;

/// Use blocking I/O in the short-lived client. Host configuration and model
/// runtimes must never be initialized when invoked as the CLI.
pub fn client(args: Vec<String>) -> Result<(), String> {
    if args.is_empty() || args.iter().any(|s| s == "--help" || s == "-h") {
        println!("{}", query::HELP);
        return Ok(());
    }
    if args[0] != "history" {
        return Err("Unknown command. Try meepo --help".into());
    }
    query::parse(&args[1..])?;
    let missing = "No active Meepo execution context";
    let token = std::env::var(CONTEXT).map_err(|_| missing)?;
    let path = std::env::var_os(SOCKET).ok_or(missing)?;
    let body = serde_json::to_vec(&(token, &args[1..])).map_err(|_| "Invalid arguments")?;
    if body.len() as u64 > MAX {
        return Err("Command exceeds 8192 bytes".into());
    }
    let mut conn = std::os::unix::net::UnixStream::connect(path).map_err(|_| missing)?;
    conn.set_read_timeout(Some(Duration::from_secs(25)))
        .map_err(|_| missing)?;
    conn.write_all(&body)
        .and_then(|()| conn.shutdown(std::net::Shutdown::Write))
        .map_err(|_| missing)?;
    let mut buf = Vec::new();
    conn.take(128 * 1024)
        .read_to_end(&mut buf)
        .map_err(|_| "History request interrupted")?;
    let reply: Reply =
        serde_json::from_slice(&buf).map_err(|_| "History unavailable or execution expired")?;
    println!("{}", reply?);
    Ok(())
}

pub(crate) struct Broker {
    paths: endpoint::Paths,
    contexts: Mutex<HashMap<String, Arc<Grant>>>,
}

struct Grant {
    context: Context,
    revoked: CancellationToken,
    permits: Semaphore,
}

impl Broker {
    pub fn new(data: &std::path::Path) -> std::io::Result<Self> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        Ok(Self {
            paths: endpoint::Paths::new(data, runtime)?,
            contexts: Mutex::default(),
        })
    }

    pub fn start(
        self: &Arc<Self>,
    ) -> std::io::Result<impl Future<Output = std::convert::Infallible>> {
        let endpoint = self.paths.bind()?;
        Ok(async move {
            let mut clients = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = clients.join_next(), if !clients.is_empty() => {}
                    accepted = endpoint.listener.accept(), if clients.len() < 128 => {
                        match accepted {
                            Ok((stream, _)) => {
                                let broker = self.clone();
                                clients.spawn(async move { let _ = broker.serve(stream).await; });
                            }
                            Err(error) => {
                                tracing::warn!(%error, "CLI accept failed");
                                tokio::time::sleep(Duration::from_millis(200)).await;
                            }
                        }
                    }
                }
            }
        })
    }

    pub fn register(
        self: &Arc<Self>,
        context: Context,
        cancel: &CancellationToken,
    ) -> Registration {
        let key = uuid::Uuid::new_v4().to_string();
        let grant = Grant {
            context,
            revoked: cancel.child_token(),
            permits: Semaphore::new(4),
        };
        self.contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.clone(), Arc::new(grant));
        Registration {
            env: vec![
                (
                    SOCKET.into(),
                    self.paths.socket.to_string_lossy().into_owned(),
                ),
                (CONTEXT.into(), key.clone()),
                ("PATH".into(), self.paths.path.clone()),
            ],
            key,
            broker: self.clone(),
        }
    }

    async fn serve(&self, mut stream: UnixStream) -> std::io::Result<()> {
        let mut buf = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(3),
            (&mut stream).take(MAX + 1).read_to_end(&mut buf),
        )
        .await??;
        if buf.len() as u64 > MAX {
            return Ok(());
        }
        let Ok((token, words)) = serde_json::from_slice::<(String, Vec<String>)>(&buf) else {
            return Ok(());
        };
        let grant = self
            .contexts
            .lock()
            .ok()
            .and_then(|m| m.get(&token).cloned());
        let Some(grant) = grant else {
            return Ok(());
        };
        // Losing the execution must also interrupt a query waiting for reconnect.
        tokio::select! {
            biased;
            () = grant.revoked.cancelled() => Ok(()),
            () = grant.context.channel.fenced.cancelled() => Ok(()),
            result = async {
                let permit = grant.permits.try_acquire();
                let result = if permit.is_ok() {
                    tokio::time::timeout(Duration::from_secs(20), grant.context.query(&words))
                        .await.unwrap_or_else(|_| Err("History timed out. Narrow the request.".into()))
                } else {
                    Err("Too many concurrent history requests".into())
                };
                let reply = serde_json::to_vec(&result)?;
                tokio::time::timeout(Duration::from_secs(2), stream.write_all(&reply)).await?
            } => result,
        }
    }
}

pub(crate) struct Registration {
    pub env: Vec<(String, String)>,
    key: String,
    broker: Arc<Broker>,
}
impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(grant) = self
            .broker
            .contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key)
        {
            grant.revoked.cancel();
        }
    }
}

pub(crate) struct Context {
    pub channel: Arc<RunChannel>,
    pub journal: PathBuf,
    pub conversation_root: Option<PathBuf>,
    pub child: bool,
}
impl Context {
    async fn query(&self, words: &[String]) -> Reply {
        let request = query::parse(words)?;
        if !self.channel.wait().await {
            return Err("Execution expired".into());
        }
        let q = match request {
            Request::Recorded { name, args } => {
                if self.conversation_root.is_none() || self.child {
                    return Err("No conversation grant. Use --here for this execution.".into());
                }
                return self.channel.recorded_history(name, args).await;
            }
            Request::Local(query) => query,
        };
        if self.child && (q.reference.is_some() || q.agent.is_some())
            || self.conversation_root.is_none() && q.reference.is_some()
        {
            return Err("This execution can inspect only its own record".into());
        }
        let reference = q.reference.clone();
        let target = self.channel.resolve_history(reference.clone()).await?;
        let root = if let Some(t) = &target {
            check_id(&t.session_id, "session").map_err(|(_, msg)| msg)?;
            let file = journal_path(
                self.conversation_root
                    .as_deref()
                    .ok_or("Missing conversation grant")?,
                &t.session_id,
            );
            if crate::workspace::epoch(&file).ok() != Some(t.workspace_epoch) {
                return Err("Workspace changed. Only recorded messages are available.".into());
            }
            file
        } else if reference.is_some() {
            return Err("Execution belongs to another Worker. Use recorded messages.".into());
        } else {
            self.journal.clone()
        };
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        let result = tokio::task::spawn_blocking(move || local::scan(&root, &q, cancel))
            .await
            .map_err(|_| "History reader unavailable")??;
        if !self.channel.wait().await || self.channel.resolve_history(reference).await? != target {
            return Err("Execution or workspace changed. Search again.".into());
        }
        Ok(result)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
