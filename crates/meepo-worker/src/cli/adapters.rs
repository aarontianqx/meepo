//! Worker-owned launch policy. The agent never supplies the executable for a
//! managed command or chooses which credential fields it receives.
use super::{Context, Reply};
use meepo_protocol::tool::{AccessReply, AccessRequest, Operation};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeMap, io, os::unix::process::CommandExt, path::PathBuf};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Adapters {
    #[serde(default)]
    adapters: BTreeMap<String, Adapter>,
    #[serde(default)]
    executors: BTreeMap<String, BTreeMap<String, String>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Application {
    option: String,
    application_value: String,
    personal_value: String,
    env: BTreeMap<String, String>,
    #[serde(default)]
    constants: BTreeMap<String, String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Adapter {
    application: Option<Application>,
    provider: String,
    #[serde(default)]
    program: PathBuf,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    constants: BTreeMap<String, String>,
    #[serde(default)]
    unset: Vec<String>,
    #[serde(default)]
    local: Vec<Vec<String>>,
    #[serde(default)]
    deny: Vec<Vec<String>>,
    #[serde(default)]
    blocked_options: Vec<String>,
}
#[derive(Serialize, Deserialize)]
struct Launch {
    program: PathBuf,
    env: BTreeMap<String, String>,
    remove: Vec<String>,
}
fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
fn valid_env(m: &BTreeMap<String, String>) -> bool {
    m.keys()
        .all(|s| valid(s) && !s.starts_with("MEEPO_") && !s.starts_with("LD_") && s != "PATH")
}
fn matches_rule(rules: &[Vec<String>], words: &[String]) -> bool {
    rules.iter().any(|p| !p.is_empty() && words.starts_with(p))
}
impl Adapter {
    fn keys(&self) -> impl Iterator<Item = &String> {
        self.unset
            .iter()
            .chain(self.env.keys())
            .chain(self.constants.keys())
            .chain(
                self.application
                    .iter()
                    .flat_map(|a| a.env.keys().chain(a.constants.keys())),
            )
    }
    fn identity(&self, words: &[String]) -> Result<Operation, String> {
        let Some(a) = &self.application else {
            return Ok(Operation::Managed);
        };
        let error = || {
            format!(
                "Use {} {} or {} {} exactly once, or omit it for the application identity.",
                a.option, a.application_value, a.option, a.personal_value
            )
        };
        let mut selected = None;
        let mut args = words.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                break;
            }
            let value = if arg == &a.option {
                args.next().ok_or_else(error)?.as_str()
            } else if let Some(value) = arg
                .strip_prefix(&a.option)
                .and_then(|s| s.strip_prefix('='))
            {
                value
            } else {
                continue;
            };
            if selected.is_some() {
                return Err(error());
            }
            selected = Some(if value == a.personal_value {
                Operation::Managed
            } else if value == a.application_value {
                Operation::Application
            } else {
                return Err(error());
            });
        }
        Ok(selected.unwrap_or(Operation::Application))
    }

    // Only protect identity selection. The CLI owns the meaning of business arguments.
    fn needs_account(&self, words: &[String]) -> Result<bool, String> {
        if matches_rule(&self.deny, words)
            || words.iter().any(|arg| {
                self.blocked_options.iter().any(|flag| {
                    arg == flag
                        || arg.strip_prefix(flag).is_some_and(|tail| {
                            tail.starts_with('=') || (flag.len() == 2 && !tail.is_empty())
                        })
                })
            })
        {
            return Err(format!(
                "IDENTITY_MANAGED {}: login, account overrides and credential options are managed by Meepo. Use meepo auth status or /auth. Do not retry with another identity.",
                self.provider
            ));
        }
        Ok(!matches_rule(&self.local, words))
    }
}
fn executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn locate(name: &str, program: &std::path::Path, path: &std::ffi::OsStr) -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let allowed = |p: &PathBuf| {
        p.is_absolute() && executable(p) && p.canonicalize().is_ok_and(|real| real != exe)
    };
    let selected = if program.as_os_str().is_empty() {
        std::env::split_paths(path)
            .filter(|d| d.is_absolute())
            .map(|dir| dir.join(name))
            .find(allowed)
    } else {
        Some(program.to_path_buf()).filter(allowed)
    };
    selected.ok_or_else(|| {
        io::Error::other(format!(
            "Missing executable for {name}. Check the daemon PATH or set an absolute program."
        ))
    })
}

impl Adapters {
    pub async fn load() -> io::Result<Self> {
        let Some(file) = std::env::var_os("MEEPO_ADAPTERS_CONFIG") else {
            return Ok(Self::default());
        };
        Self::from_path(&PathBuf::from(file)).await
    }

    async fn from_path(file: &std::path::Path) -> io::Result<Self> {
        let bad = || io::Error::other("Invalid identity adapter configuration");
        let mut cfg = Self::default();
        for (_, part) in
            meepo_extensions::identity_files::<Self>(file, meepo_extensions::Role::Worker).await?
        {
            for (name, a) in part.adapters {
                if cfg.adapters.insert(name.clone(), a).is_some() {
                    return Err(io::Error::other(format!("Duplicate adapter {name}")));
                }
            }
            for (name, vars) in part.executors {
                if cfg.executors.insert(name.clone(), vars).is_some() {
                    return Err(io::Error::other(format!("Duplicate executor {name}")));
                }
            }
        }
        let search = std::env::var_os("PATH").unwrap_or_default();
        for (name, a) in &mut cfg.adapters {
            if !valid(name)
                || matches!(name.as_str(), "meepo" | "meepo-worker")
                || !valid(&a.provider)
                || a.env.is_empty()
                || a.application.as_ref().is_some_and(|app| {
                    !app.option.starts_with("--")
                        || !valid(&app.option[2..])
                        || !valid(&app.personal_value)
                        || !valid(&app.application_value)
                        || app.personal_value == app.application_value
                        || app.env.is_empty()
                        || !valid_env(&app.env)
                        || !valid_env(&app.constants)
                        || app
                            .env
                            .keys()
                            .any(|k| app.constants.contains_key(k) || a.constants.contains_key(k))
                        || app.constants.keys().any(|k| a.env.contains_key(k))
                })
                || a.blocked_options
                    .iter()
                    .any(|opt| !opt.starts_with('-') || opt.len() < 2)
                || a.deny.iter().chain(&a.local).any(Vec::is_empty)
                || a.env.keys().any(|key| a.constants.contains_key(key))
                || a.unset
                    .iter()
                    .any(|key| !valid(key) || key == "PATH" || key.starts_with("MEEPO_"))
                || !valid_env(&a.env)
                || !valid_env(&a.constants)
            {
                return Err(bad());
            }
            a.program = locate(name, &a.program, &search)?;
        }
        if cfg
            .executors
            .iter()
            .any(|(p, m)| !valid(p) || !valid_env(m) || m.is_empty())
        {
            return Err(bad());
        }
        Ok(cfg)
    }
    // Do not let a general task shell inherit a fallback account from the
    // daemon. The launcher removes these keys again before setting mapped values.
    pub fn mask(&self) -> Vec<(String, String)> {
        let keys = self
            .adapters
            .values()
            .flat_map(Adapter::keys)
            .chain(self.executors.values().flat_map(|m| m.keys()))
            .collect::<std::collections::BTreeSet<_>>();
        keys.into_iter()
            .map(|k| (k.clone(), String::new()))
            .collect()
    }
    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.adapters.keys()
    }
    pub fn inventory(&self) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (k, a) in &self.adapters {
            out.entry(a.provider.clone()).or_default().push(k.clone());
        }
        for k in self.executors.keys() {
            out.entry(k.clone()).or_default().push("auth exec".into());
        }
        out
    }
    pub async fn resolve(&self, ctx: &Context, words: &[String]) -> Reply {
        let [_, job, mode, name, args @ ..] = words else {
            return Err("Invalid adapter invocation".into());
        };
        if mode == "status" {
            let mut entries = vec![];
            for (provider, commands) in self.inventory() {
                if !name.is_empty() && name != &provider && !commands.contains(name) {
                    continue;
                }
                let reply = ctx
                    .channel
                    .access(AccessRequest {
                        run_id: String::new(),
                        dispatch_epoch: 0,
                        provider: provider.clone(),
                        command: "status".into(),
                        operation: Operation::Status,
                    })
                    .await;
                let (state, exec) = match reply {
                    Ok(AccessReply::Binding { shared, exec }) => {
                        (if shared { "shared" } else { "personal" }.to_owned(), exec)
                    }
                    Ok(AccessReply::Required) => ("not granted".into(), false),
                    Ok(AccessReply::Forbidden { reason }) => (reason, false),
                    _ => ("unavailable".into(), false),
                };
                let mut info = json!({"provider":provider,"commands":commands,"binding":state,
                    "customExecution":exec && self.executors.contains_key(&provider)});
                if self
                    .adapters
                    .values()
                    .any(|a| a.provider == provider && a.application.is_some())
                {
                    let state = match ctx
                        .channel
                        .access(AccessRequest {
                            run_id: String::new(),
                            dispatch_epoch: 0,
                            provider: provider.clone(),
                            command: "status".into(),
                            operation: Operation::ApplicationStatus,
                        })
                        .await
                    {
                        Ok(AccessReply::ApplicationAvailable) => "available".to_owned(),
                        Ok(AccessReply::Forbidden { reason }) => reason,
                        _ => "unavailable".to_owned(),
                    };
                    info["application"] = json!(state);
                }
                entries.push(info);
            }
            if entries.is_empty() && !name.is_empty() {
                return Err("Unknown managed provider or command".into());
            }
            return Ok(json!({"accounts":entries}));
        }
        if !valid(name) {
            return Err("Invalid adapter name".into());
        }
        let (provider, op, mapping, mut plan) = match mode.as_str() {
            "exec" => {
                let map = self
                    .executors
                    .get(name)
                    .ok_or("FORBIDDEN: executor not installed")?;
                (
                    name,
                    Operation::Exec,
                    map,
                    Launch {
                        program: PathBuf::new(),
                        env: BTreeMap::new(),
                        remove: vec![],
                    },
                )
            }
            "shim" => {
                let a = self.adapters.get(name).ok_or("Adapter unavailable")?;
                let mut plan = Launch {
                    program: a.program.clone(),
                    env: a.constants.clone(),
                    remove: a.keys().cloned().collect(),
                };
                if !a.needs_account(args)? {
                    return Ok(json!(plan));
                };
                let op = a.identity(args)?;
                let mapping = if op == Operation::Application {
                    let app = a
                        .application
                        .as_ref()
                        .ok_or("Application identity unavailable")?;
                    plan.env.extend(app.constants.clone());
                    &app.env
                } else {
                    &a.env
                };
                (&a.provider, op, mapping, plan)
            }
            "wait" if !ctx.child => {
                let r = ctx
                    .channel
                    .access(AccessRequest {
                        run_id: String::new(),
                        dispatch_epoch: 0,
                        provider: name.clone(),
                        command: "wait".into(),
                        operation: Operation::Wait,
                    })
                    .await?;
                return if matches!(r, AccessReply::Required) {
                    Ok(json!(true))
                } else {
                    Err("No pending interactive authorization".into())
                };
            }
            "wait" => return Err("Only the main agent can wait for authorization".into()),
            _ => return Err("Invalid identity operation".into()),
        };
        let r = ctx
            .channel
            .access(AccessRequest {
                run_id: String::new(),
                dispatch_epoch: 0,
                provider: provider.clone(),
                command: if op == Operation::Exec {
                    "exec".into()
                } else {
                    name.clone()
                },
                operation: op,
            })
            .await?;
        match r {
            AccessReply::Required => Err(format!(
                "AUTH_REQUIRED {provider}. Do not retry or substitute another account. If this blocks the user's task, the main agent should run meepo auth wait {provider} once, then end this turn and explain what remains. Never ask for credentials."
            )),
            AccessReply::Forbidden { reason } => Err(format!(
                "IDENTITY_UNAVAILABLE {provider}: {reason}. Do not switch accounts."
            )),
            AccessReply::ApplicationAvailable | AccessReply::Binding { .. } => {
                Err("Invalid authorization reply".into())
            }
            AccessReply::Granted { grant, fields } => {
                if !job.is_empty() && !ctx.manager.attach_grant(job, ctx.channel.id(), &grant) {
                    return Err("Command expired".into());
                }
                for (k, v) in mapping {
                    plan.env.insert(
                        k.clone(),
                        fields.get(v).ok_or("Missing credential field")?.clone(),
                    );
                }
                Ok(json!(plan))
            }
        }
    }
}

/// Keep the launch response out of the shell's standard streams, including on failure.
pub fn invoke(name: &str, words: &[String]) -> Result<(), String> {
    let (mode, provider, args) = if name == "meepo" {
        match words {
            [action, provider, sep, rest @ ..]
                if action == "exec" && sep == "--" && !rest.is_empty() =>
            {
                ("exec", provider.as_str(), rest)
            }
            [action] if action == "status" => ("status", "", &[][..]),
            [action, name] if action == "status" => ("status", name.as_str(), &[][..]),
            [action, provider] if action == "wait" => ("wait", provider.as_str(), &[][..]),
            _ => return Err(
                "Usage: meepo auth status [PROVIDER|COMMAND] | meepo auth exec PROVIDER -- PROGRAM [ARG...] | meepo auth wait PROVIDER"
                    .into(),
            ),
        }
    } else {
        ("shim", name, words)
    };
    let mut params = vec![
        "@adapter".into(),
        std::env::var("MEEPO_CLI_JOB").unwrap_or_default(),
        mode.into(),
        provider.into(),
    ];
    if mode == "shim" {
        params.extend_from_slice(args);
    }
    let result = match super::exchange(&params) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(if e.starts_with("AUTH_REQUIRED") {
                78
            } else {
                77
            })
        }
    };
    if mode == "status" {
        println!("{result}");
        return Ok(());
    }
    if mode == "wait" {
        println!(
            "Authorization pending. End this turn now. Tell the user to grant access via the card or /auth within 30 minutes. This task will resume automatically. Do not ask for a follow-up message."
        );
        return Ok(());
    }
    let plan: Launch = serde_json::from_value(result).map_err(|_| "Invalid launch plan")?;
    let mut cmd = if mode == "exec" {
        let mut cmd = std::process::Command::new(&args[0]);
        cmd.args(&args[1..]);
        cmd
    } else {
        let mut cmd = std::process::Command::new(plan.program);
        cmd.args(args);
        cmd
    };
    for key in plan.remove {
        cmd.env_remove(key);
    }
    cmd.envs(plan.env);
    let err = cmd.exec();
    Err(format!("Could not start managed command ({})", err.kind()))
}

pub async fn doctor(args: &[String]) -> io::Result<()> {
    let cfg = Adapters::load().await?;
    if let Some((name, words)) = args.split_first() {
        let a = cfg
            .adapters
            .get(name)
            .ok_or_else(|| io::Error::other("Unknown adapter"))?;
        println!(
            "{}",
            if a.needs_account(words).map_err(io::Error::other)? {
                if a.identity(words).map_err(io::Error::other)? == Operation::Application {
                    "application"
                } else {
                    "managed"
                }
            } else {
                "local"
            }
        );
    } else {
        if cfg.inventory().is_empty() {
            return Err(io::Error::other("No adapters installed"));
        }
        for (name, a) in cfg.adapters {
            println!("{name}  {}  {}", a.provider, a.program.display());
        }
        for name in cfg.executors.keys() {
            println!("auth exec  {name}")
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn application_selection_is_explicit_and_exclusive() {
        let a: Adapter = toml::from_str(
            r#"
            provider="demo"
            env.PERSONAL="token"
            [application]
            option="--as"
            applicationValue="bot"
            personalValue="user"
            env.APP="token"
        "#,
        )
        .unwrap();
        let select = |line: &str| {
            a.identity(
                &line
                    .split_whitespace()
                    .map(String::from)
                    .collect::<Vec<_>>(),
            )
        };
        for line in [
            "read",
            "write --as bot",
            "--as=bot write",
            "read -- --as user",
        ] {
            assert_eq!(select(line).unwrap(), Operation::Application);
        }
        for line in ["read --as=user", "--as user write"] {
            assert_eq!(select(line).unwrap(), Operation::Managed);
        }
        for line in [
            "--as",
            "--as=auto",
            "--as user --as=bot",
            "--as=bot --as bot",
        ] {
            assert!(select(line).is_err());
        }
        assert!(a.keys().any(|k| k == "APP"));
        assert!(a.keys().any(|k| k == "PERSONAL"));
    }
    #[test]
    fn business_commands_need_no_catalog_but_identity_overrides_are_rejected() {
        let a: Adapter = toml::from_str(
            r#"
            provider="demo"
            deny=[["login"]]
            local=[["--help"]]
            blockedOptions=["--account","-H"]
        "#,
        )
        .unwrap();
        let check = |line: &str| {
            a.needs_account(
                &line
                    .split_whitespace()
                    .map(String::from)
                    .collect::<Vec<_>>(),
            )
        };
        for line in ["", "new +search-person", "issue edit", "future command"] {
            assert_eq!(check(line), Ok(true));
        }
        assert_eq!(check("--help"), Ok(false));
        for line in [
            "login",
            "issue --account other",
            "--account=other",
            "--help -Halt",
        ] {
            assert!(check(line).is_err());
        }
    }

    #[tokio::test]
    async fn directory_is_role_specific_and_rejects_collisions() -> io::Result<()> {
        use std::fs;
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::write(root.join("server.toml"), "server-only")?;
        fs::create_dir(root.join(".staging"))?;
        fs::write(root.join(".staging/worker.toml"), "unfinished")?;
        assert!(Adapters::from_path(root).await.is_err());
        let first = root.join("one");
        fs::create_dir(&first)?;
        let content = r#"[adapters.demo]
            provider="account"
            program="/bin/sh"
            env.TEST_USER_ACCESS="token"
            unset=["OTHER_ACCESS"]
        "#;
        fs::write(first.join("worker.toml"), content)?;
        fs::write(
            root.join("worker.toml"),
            "[executors.account]\nPROGRAM_USER='token'",
        )?;
        let cfg = Adapters::from_path(root).await?;
        assert_eq!(cfg.inventory()["account"], ["demo", "auth exec"]);
        assert_eq!(cfg.mask().len(), 3);
        assert!(cfg.mask().iter().all(|(_, value)| value.is_empty()));
        fs::write(root.join("worker.toml"), content)?;
        assert!(Adapters::from_path(root).await.is_err());
        fs::write(root.join("worker.toml"), "invalid=sensitive_marker")?;
        let Err(e) = Adapters::from_path(root).await else {
            panic!("expected parse error")
        };
        assert!(!e.to_string().contains("sensitive_marker"));
        Ok(())
    }

    #[test]
    fn path_lookup_ignores_relative_entries_and_our_own_shim() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        std::os::unix::fs::symlink(std::env::current_exe()?, tmp.path().join("sh"))?;
        let paths = std::env::join_paths([
            std::path::Path::new("."),
            tmp.path(),
            std::path::Path::new("/bin"),
        ])
        .map_err(io::Error::other)?;
        assert_eq!(
            locate("sh", std::path::Path::new(""), &paths)?,
            PathBuf::from("/bin/sh")
        );
        assert!(locate("sh", &tmp.path().join("sh"), &paths).is_err());
        assert!(locate("sh", std::path::Path::new("./sh"), &paths).is_err());
        Ok(())
    }
}
