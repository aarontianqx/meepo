//! Worker-owned launch policy. The agent never supplies the executable for a
//! managed command or chooses which credential fields it receives.
use super::{Context, Reply};
use meepo_extensions::{Export, Plugin};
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
struct Adapter {
    provider: String,
    program: PathBuf,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    constants: BTreeMap<String, String>,
    #[serde(default)]
    unset: Vec<String>,
    #[serde(default)]
    read: Vec<Vec<String>>,
    #[serde(default)]
    local: Vec<Vec<String>>,
    #[serde(default)]
    deny: Vec<Vec<String>>,
    #[serde(default)]
    write: Vec<Vec<String>>,
    plugin: Option<Plugin>,
    #[serde(skip)]
    hook: Option<Export>,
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
    async fn classify(&self, words: &[String]) -> Result<Option<Operation>, String> {
        if matches_rule(&self.deny, words) {
            return Err("FORBIDDEN".into());
        }
        if let Some(hook) = &self.hook {
            let answer = hook
                .invoke("classify", json!({"args":words}), None, Default::default())
                .await
                .map_err(|_| "Adapter unavailable")?;
            return match answer["operation"].as_str() {
                Some("local") => Ok(None),
                Some("read") => Ok(Some(Operation::Read)),
                Some("write") => Ok(Some(Operation::Write)),
                _ => Err("FORBIDDEN".into()),
            };
        }
        if matches_rule(&self.write, words) {
            Ok(Some(Operation::Write))
        } else if matches_rule(&self.local, words) {
            Ok(None)
        } else if matches_rule(&self.read, words) {
            Ok(Some(Operation::Read))
        } else {
            Err("FORBIDDEN: command not classified by adapter".into())
        }
    }
}
impl Adapters {
    pub async fn load() -> io::Result<Self> {
        let Some(file) = std::env::var_os("MEEPO_ADAPTERS_CONFIG") else {
            return Ok(Self::default());
        };
        let file = PathBuf::from(file);
        let bad = || io::Error::other("Invalid identity adapter configuration");
        let mut cfg: Self =
            toml::from_str(&tokio::fs::read_to_string(&file).await?).map_err(|_| bad())?;
        for (name, a) in &mut cfg.adapters {
            if !valid(name)
                || matches!(name.as_str(), "meepo" | "meepo-worker")
                || !valid(&a.provider)
                || a.env.is_empty()
                || a.env.keys().any(|key| a.constants.contains_key(key))
                || a.unset.iter().any(|key| !valid(key))
                || !valid_env(&a.env)
                || !valid_env(&a.constants)
                || !a.program.is_absolute()
                || a.program.canonicalize()? == std::env::current_exe()?
                || !a.program.is_file()
            {
                return Err(bad());
            }
            if let Some(p) = a.plugin.take() {
                if !p.http.is_empty() {
                    return Err(bad());
                }
                a.hook = Some(
                    meepo_extensions::identity_component(
                        p,
                        file.parent().ok_or_else(bad)?,
                        "classify",
                    )
                    .await
                    .map_err(|_| bad())?,
                )
            }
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
        let wait = mode == "wait";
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
                let plan = Launch {
                    program: a.program.clone(),
                    env: a.constants.clone(),
                    remove: a.env.keys().chain(a.unset.iter()).cloned().collect(),
                };
                let Some(op) = a.classify(args).await? else {
                    return Ok(json!(plan));
                };
                (&a.provider, op, &a.env, plan)
            }
            "wait" if !ctx.child => {
                let r = ctx
                    .channel
                    .access(AccessRequest {
                        run_id: String::new(),
                        dispatch_epoch: 0,
                        provider: name.clone(),
                        command: "wait".into(),
                        operation: Operation::Read,
                        read_only: false,
                        wait,
                    })
                    .await?;
                return if matches!(r, AccessReply::Required) {
                    Ok(json!(true))
                } else {
                    Err("No pending interactive authorization".into())
                };
            }
            _ => return Err("Invalid identity operation".into()),
        };
        if ctx.read_only && op != Operation::Read {
            return Err("FORBIDDEN: read-only role".into());
        }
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
                read_only: ctx.read_only,
                wait: false,
            })
            .await?;
        match r {
            AccessReply::Required => Err(format!(
                "AUTH_REQUIRED {provider}. Do not retry or substitute another account. If this blocks the user's task, the main agent should run meepo auth wait {provider} once, then end this turn and explain what remains. Never ask for credentials."
            )),
            AccessReply::Forbidden => {
                Err("FORBIDDEN: identity unavailable for this operation".into())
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
            [action, provider] if action == "wait" => ("wait", provider.as_str(), &[][..]),
            _ => return Err(
                "Usage: meepo auth exec PROVIDER -- PROGRAM [ARG...] | meepo auth wait PROVIDER"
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

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn policy_fails_closed_and_write_wins_over_a_read_prefix() {
        let a: Adapter = toml::from_str(
            r#"
            provider="demo"
            program="/opt/tools/demo"
            read=[["issue"]]
            write=[["issue","edit"]]
            deny=[["issue","edit","--unsafe"]]
            local=[["--help"]]
        "#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        for (line, expected) in [
            ("--help", None),
            ("issue show", Some(Operation::Read)),
            ("issue edit", Some(Operation::Write)),
        ] {
            let args = line
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>();
            assert_eq!(a.classify(&args).await, Ok(expected));
        }
        for line in ["", "issues", "issue edit --unsafe", "unknown"] {
            let args = line
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>();
            assert!(a.classify(&args).await.is_err());
        }
    }
}
