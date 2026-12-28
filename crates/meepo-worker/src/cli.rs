//! The CLI is another entry point of the Worker executable. A private socket
//! binds a shell to one immutable Run. No server credentials are exported.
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
    io::{Read, Write},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    task::JoinSet,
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
    pub env: Vec<(String, String)>,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}
impl Drop for Broker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) struct Context {
    pub channel: Arc<RunChannel>,
    pub journal: PathBuf,
    pub conversation_root: Option<PathBuf>,
    pub child: bool,
}
impl Context {
    pub fn start(self, cancel: CancellationToken) -> std::io::Result<Broker> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("meepo-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let socket = dir.path().join("rpc");
        let listener = UnixListener::bind(&socket)?;
        std::os::unix::fs::symlink(std::env::current_exe()?, dir.path().join("meepo"))?;
        let key = uuid::Uuid::new_v4().to_string();
        let env = vec![
            (SOCKET.into(), socket.to_string_lossy().into_owned()),
            (CONTEXT.into(), key.clone()),
            (
                "PATH".into(),
                format!(
                    "{}:{}",
                    dir.path().display(),
                    std::env::var("PATH").unwrap_or_else(|_| "/bin:/usr/bin".into())
                ),
            ),
        ];
        let ctx = Arc::new(self);
        let task = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    ()=cancel.cancelled()=>break,
                    ()=ctx.channel.fenced.cancelled()=>break,
                    _=clients.join_next(),if !clients.is_empty()=>{},
                    accepted=listener.accept(),if clients.len()<4=>{
                        let Ok((stream,_))=accepted else {break};
                        let ctx=ctx.clone();
                        let key=key.clone();
                        clients.spawn(async move {let _=ctx.serve(stream,&key).await;});
                    }
                }
            }
        });
        Ok(Broker {
            env,
            task,
            _dir: dir,
        })
    }
    async fn serve(&self, mut stream: UnixStream, key: &str) -> std::io::Result<()> {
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
        if token != key {
            return Ok(());
        }
        let result = tokio::time::timeout(Duration::from_secs(20), self.query(&words))
            .await
            .unwrap_or_else(|_| Err("History timed out. Narrow the request.".into()));
        stream.write_all(&serde_json::to_vec(&result)?).await
    }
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
