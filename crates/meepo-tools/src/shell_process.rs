//! Runs one shell command in its own process group and streams its combined output.

use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::Sleep;
use tokio_util::sync::CancellationToken;

/// A detached process outside the group may still hold a copy of a pipe.
const QUIET_AFTER_EXIT: Duration = Duration::from_millis(100);

/// How a command ended.
pub(crate) enum Finished {
    Exited(i32),
    /// The deadline passed. `shell_exit` is set when the shell had already exited: the command
    /// was only still running because background processes held the output pipes open.
    TimedOut {
        shell_exit: Option<ShellExit>,
    },
    Aborted,
}

pub(crate) struct ShellExit {
    pub code: i32,
    pub after_seconds: f64,
}

/// What to run, where, and under which limits.
pub(crate) struct Invocation<'a> {
    pub command: &'a str,
    pub cwd: &'a Path,
    /// Variables set for the command; the worker's own `MEEPO_*` variables are always removed.
    pub env: &'a [(String, String)],
    pub timeout: Option<Duration>,
}

/// Runs the command and feeds `on_data` its stdout and stderr as they arrive. A kill takes the
/// whole process group, so background children do not outlive the call.
pub(crate) async fn run(
    command: Invocation<'_>,
    cancel: &CancellationToken,
    mut on_data: impl FnMut(&[u8]),
) -> Result<Finished, String> {
    if !command.cwd.exists() {
        return Err(format!(
            "Working directory does not exist: {}\nCannot execute bash commands.",
            command.cwd.display()
        ));
    }

    let child = spawn(&command)?;
    monitor(child, command.timeout, cancel, &mut on_data).await
}

pub(crate) async fn monitor(
    mut child: Child,
    timeout: Option<Duration>,
    cancel: &CancellationToken,
    mut on_data: impl FnMut(&[u8]),
) -> Result<Finished, String> {
    let started = Instant::now();
    let pid = child.id();
    let (chunks, mut received) = mpsc::channel::<Vec<u8>>(16);
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        readers.push(tokio::spawn(pump(stdout, chunks.clone())));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(tokio::spawn(pump(stderr, chunks.clone())));
    }
    drop(chunks);

    let mut deadline = timeout.map(|limit| Box::pin(tokio::time::sleep(limit)));
    let mut exit: Option<(ExitStatus, Duration)> = None;
    let mut aborted = false;
    let mut timed_out: Option<Option<ShellExit>> = None;
    let mut drained = false;

    while exit.is_none() || !drained {
        tokio::select! {
            () = cancel.cancelled(), if !aborted => {
                aborted = true;
                if exit.is_none() && timed_out.is_none() { kill_group(pid, &mut child); }
            }
            () = deadline_passed(&mut deadline), if timed_out.is_none() => {
                timed_out = Some(exit.as_ref().map(|(status, at)| ShellExit {
                    code: exit_code(*status),
                    after_seconds: (at.as_secs_f64() * 10.0).round() / 10.0,
                }));
                if exit.is_none() && !aborted { kill_group(pid, &mut child); }
            }
            status = child.wait(), if exit.is_none() => {
                // A shell can exit successfully with children still running, even
                // after redirecting both pipes. Reap the group before reporting exit.
                if !aborted && timed_out.is_none() {
                    kill_group(pid, &mut child);
                }
                let status = status.map_err(|error| error.to_string())?;
                exit = Some((status, started.elapsed()));
            }
            chunk = received.recv(), if !drained => match chunk {
                Some(data) => on_data(&data),
                None => drained = true,
            },
            () = tokio::time::sleep(QUIET_AFTER_EXIT), if exit.is_some() && !drained => {
                // A descendant still holds the pipes but is not writing: stop waiting for it.
                drained = true;
            }
        }
    }
    for reader in readers {
        reader.abort();
    }
    let Some((status, _)) = exit else {
        return Err("Command terminated without an exit code".to_owned());
    };
    Ok(if aborted {
        Finished::Aborted
    } else if let Some(shell_exit) = timed_out {
        Finished::TimedOut { shell_exit }
    } else {
        Finished::Exited(exit_code(status))
    })
}

/// Resolves when the deadline passes; never when there is none.
async fn deadline_passed(deadline: &mut Option<Pin<Box<Sleep>>>) {
    match deadline {
        Some(sleep) => sleep.await,
        None => std::future::pending().await,
    }
}

pub(crate) fn spawn(command: &Invocation<'_>) -> Result<Child, String> {
    let executable = shell();
    let mut process = Command::new(executable);
    // Keep ordinary control flow, but preserve failures upstream of tail or tee.
    if executable != "sh" {
        process.args(["-o", "pipefail"]);
    }
    process
        .arg("-c")
        .arg(command.command)
        .current_dir(command.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("MEEPO_") {
            process.env_remove(&name);
        }
    }
    process.envs(
        command
            .env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
    );
    process
        .spawn()
        .map_err(|error| format!("Failed to start the shell: {error}"))
}

/// `/bin/bash`, else `bash` on the `PATH`, else `sh`.
fn shell() -> &'static str {
    if Path::new("/bin/bash").exists() {
        return "/bin/bash";
    }
    let on_path = std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join("bash").exists()));
    if on_path { "bash" } else { "sh" }
}

async fn pump(mut stream: impl AsyncReadExt + Unpin, chunks: mpsc::Sender<Vec<u8>>) {
    let mut buffer = vec![0u8; 16 * 1024];
    while let Ok(read) = stream.read(&mut buffer).await {
        if read == 0 || chunks.send(buffer[..read].to_vec()).await.is_err() {
            break;
        }
    }
}

/// Kills the command and everything it started.
fn kill_group(pid: Option<u32>, child: &mut Child) {
    let group = pid
        .and_then(|pid| i32::try_from(pid).ok())
        .map(Pid::from_raw);
    let Some(group) = group else {
        let _ = child.start_kill();
        return;
    };
    // macOS signals group members one by one; a killed child can wake its shell before the shell
    // is signalled, letting `a; b` start `b` while being cancelled. Stopping the group first
    // closes most of that window, and SIGKILL also ends stopped processes.
    #[cfg(target_os = "macos")]
    let _ = killpg(group, Signal::SIGSTOP);
    if killpg(group, Signal::SIGKILL).is_err() {
        let _ = child.start_kill();
    }
}

/// The exit code, or 128 plus the signal number like a shell reports it.
fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1)
}
