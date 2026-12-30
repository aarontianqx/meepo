//! Attach foreground and background callers to the same running command.
use super::*;

// The guard owns no task data. EOF on the private pipe means the worker died.
// Take stdin before wait(), which would otherwise close it and trigger cleanup.
async fn guard(mut watcher: tokio::process::Child, done: CancellationToken) {
    let _pipe = watcher.stdin.take();
    tokio::select! {
        ()=done.cancelled()=>{let _=watcher.kill().await;}
        _=watcher.wait()=>{}
    }
}
fn watcher(pid: u32) -> std::io::Result<tokio::process::Child> {
    use std::process::Stdio;
    tokio::process::Command::new("/bin/sh")
        .env_clear()
        .args([
            "-c",
            "read -r _ || kill -9 -\"$1\"",
            "guard",
            &pid.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}
impl Scope {
    pub(crate) async fn execute(
        &self,
        args: bash::Args,
        cwd: &Path,
        env: &[(String, String)],
        cancel: CancellationToken,
    ) -> Outcome {
        if cancel.is_cancelled() {
            return Err("Command aborted".into());
        }
        let limits = &self.manager.limits;
        let seconds = args.timeout.unwrap_or(limits.timeout_seconds as f64);
        let timeout = Some(bash::timeout_of(seconds)?);
        let start = now();
        let mut meta = Process {
            process_id: format!("proc_{}", uuid::Uuid::new_v4()),
            space_id: self.space.clone(),
            session_id: self.session.clone(),
            workspace_epoch: self.generation,
            run_id: self.run.clone(),
            description: args
                .description
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect(),
            status: Status::Running,
            started_at: start,
            deadline: start + (seconds * 1000.0) as i64,
            exit_code: None,
            ended_at: None,
        };
        if meta.description.is_empty() {
            meta.description = "Shell command".into();
        }
        let job = Arc::new(Job {
            data: Mutex::new(Data {
                meta: meta.clone(),
                log: VecDeque::new(),
                total: 0,
                notify: self.allow_notify && args.notify.unwrap_or(true),
                sending: false,
            }),
            stop: CancellationToken::new(),
            grants: Mutex::default(),
            done: CancellationToken::new(),
        });
        if args.background {
            self.manager.insert(job.clone(), self)?;
        }
        let mut env = env.to_vec();
        if env.iter().any(|(k, _)| k == "MEEPO_CLI_CONTEXT") {
            let mut commands = self
                .manager
                .commands
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            commands.retain(|_, v| v.strong_count() > 0);
            commands.insert(meta.process_id.clone(), Arc::downgrade(&job));
            env.push(("MEEPO_CLI_JOB".into(), meta.process_id.clone()));
        }
        let child = match shell_process::spawn(&Invocation {
            command: &args.command,
            cwd,
            env: &env,
            timeout,
        }) {
            Ok(child) => child,
            Err(e) => {
                self.manager.entries().remove(&meta.process_id);
                return Err(e);
            }
        };
        let pid = child.id();
        let foreground = Arc::new(Mutex::new((!args.background).then(|| OutputTail::new(cwd))));
        let capture = foreground.clone();
        let target = job.clone();
        let limit = limits.output_bytes;
        let mut task = Box::pin(async move {
            let finish = shell_process::monitor(child, timeout, &target.stop, |data| {
                if let Some(out) = capture
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_mut()
                {
                    out.append(data);
                }
                target.lock().append(data, limit);
            })
            .await;
            target.lock().finish(&finish);
            target.done.cancel();
            finish
        });
        if !args.background {
            let result = tokio::select! {
                result=&mut task=>Some(result),
                ()=cancel.cancelled()=>{job.stop();Some((&mut task).await)}
                ()=tokio::time::sleep(Duration::from_secs(limits.foreground_seconds))=>None
            };
            let out = foreground
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .ok_or("Missing command output")?;
            if let Some(result) = result {
                return bash::render(result?, &out.snapshot(), Some(seconds));
            }
            if let Err(reason) = self.manager.insert(job.clone(), self) {
                // The command already started. Never repeat or abandon it at capacity.
                *foreground.lock().unwrap_or_else(PoisonError::into_inner) = Some(out);
                let result = tokio::select! {result=&mut task=>result,()=cancel.cancelled()=>{job.stop();task.await}};
                let mut guard = foreground.lock().unwrap_or_else(PoisonError::into_inner);
                let out = guard.as_mut().ok_or(reason)?;
                return bash::render(result?, &out.snapshot(), Some(seconds));
            }
            if let Some(path) = out.snapshot().full_output {
                let _ = std::fs::remove_file(path);
            }
        }
        if cancel.is_cancelled() {
            job.stop();
        }
        match pid.map(watcher) {
            Some(Ok(watch)) => {
                self.manager.tasks.spawn(guard(watch, job.done.clone()));
            }
            _ => {
                job.stop();
                let _ = task.await;
                return Err(
                    "Could not supervise background process. Command stopped after launch.".into(),
                );
            }
        }
        self.manager.tasks.spawn(task);
        Ok(tools::summary(&meta).to_string())
    }
}
