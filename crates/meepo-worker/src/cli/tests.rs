use super::*;
use meepo_agent::{Journal, Message, Part};
use serde_json::json;
use std::{fs, path::Path};

fn parse(input: &str) -> Result<Request, String> {
    query::parse(
        &input
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
    )
}
fn read(path: &Path, input: &str) -> Value {
    let Request::Local(q) = parse(input).unwrap() else {
        panic!("expected local")
    };
    local::scan(path, &q, CancellationToken::new()).unwrap()
}
#[test]
fn cli_accepts_only_read_operations_and_unambiguous_targets() {
    for s in [
        "write",
        "read",
        "list --from 2",
        "search --here",
        "read --here --agent ../foreign",
        "read --here ref",
        "read ref --detail full --scope private",
        "read --here --from 0",
        "search test --limit 15",
        "search a --scope space --scope private",
    ] {
        assert!(parse(s).is_err(), "{s}");
    }
    let Request::Recorded { name, args } =
        parse("search phrase --scope space --limit 3 --cursor abc").unwrap()
    else {
        panic!()
    };
    assert_eq!(name, "session_search");
    assert_eq!(
        args,
        json!({"scope":"space","query":"phrase","limit":3,"cursor":"abc"})
    );
}
#[test]
fn long_unicode_hits_page_by_entry_and_byte_without_repairing_a_torn_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log.jsonl");
    let (mut journal, _) = Journal::open(&path).unwrap();
    let long = format!("{}target{}", "甲".repeat(900), "乙".repeat(910));
    for text in [&long[..], "target two"] {
        journal.append_message(&Message::user_text(text)).unwrap();
    }
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"{").unwrap();
    let first = read(&path, "search target --here --limit 1");
    assert_eq!(first["nextFrom"], 2);
    let hit = &first["items"][0];
    assert!(hit["text"].as_str().unwrap().contains("target"));
    let second = read(
        &path,
        &format!("read --here --from 1 --offset {}", hit["nextOffset"]),
    );
    let start = hit["nextOffset"].as_u64().unwrap() as usize;
    assert!(long[start..].starts_with(second["items"][0]["text"].as_str().unwrap()));
    assert_eq!(second["items"][1]["text"], "target two");
    assert!(fs::read(&path).unwrap().ends_with(b"{"));
}
#[test]
fn child_tool_results_survive_compaction_without_replaying_model_internals() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("main.jsonl");
    let agents = root.with_extension("agents");
    fs::create_dir(&agents).unwrap();
    Journal::open(&root).unwrap();
    let id = uuid::Uuid::new_v4();
    let child = agents.join(format!("{id}.jsonl"));
    let (mut journal, _) = Journal::open(&child).unwrap();
    journal
        .append_message(&Message::Assistant {
            origin: "test".into(),
            parts: vec![
                Part::Reasoning {
                    text: Some("excluded".into()),
                    opaque: None,
                },
                Part::ToolCall {
                    id: "call".into(),
                    name: "bash".into(),
                    args: json!({"command":"false"}),
                    opaque: None,
                },
            ],
        })
        .unwrap();
    journal
        .append_message(&Message::ToolResult {
            call: "call".into(),
            parts: vec![
                Part::Text {
                    text: "exit 1".into(),
                },
                Part::Local {
                    text: "excluded".into(),
                    state: None,
                },
            ],
            is_error: true,
        })
        .unwrap();
    drop(journal);
    let mut f = fs::OpenOptions::new().append(true).open(&child).unwrap();
    writeln!(
        f,
        "{}",
        json!({"v":2,"entry":{"type":"compaction","prefix":[],"kept":0,"degraded":false}})
    )
    .unwrap();
    assert_eq!(read(&root, "list --here")["agents"][0], id.to_string());
    let command = format!("read --here --agent {id}");
    let all = read(&root, &command);
    assert!(!all.to_string().contains("excluded"));
    assert_eq!(all["items"][2]["role"], "compaction");
    let page = read(&root, &format!("{command} --from 2 --tool bash"));
    assert_eq!(page["items"][0]["role"], "tool_error");
    assert!(page.to_string().contains("exit 1"));
}

fn register(broker: &Arc<Broker>, cancel: &CancellationToken) -> Registration {
    let link = Arc::new(crate::link::Link::new());
    broker.register(
        Context {
            channel: Arc::new(RunChannel::new("run".into(), 1, link)),
            journal: PathBuf::new(),
            conversation_root: None,
            child: false,
            manager: meepo_tools::processes::Manager::new(Default::default()),
        },
        cancel,
    )
}

async fn request(socket: &Path, key: &str, words: &[&str]) -> UnixStream {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    stream
        .write_all(&serde_json::to_vec(&(key, words)).unwrap())
        .await
        .unwrap();
    stream.shutdown().await.unwrap();
    stream
}

async fn response(mut stream: UnixStream) -> Option<Reply> {
    let mut body = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut body))
        .await
        .unwrap()
        .unwrap();
    (!body.is_empty()).then(|| serde_json::from_slice(&body).unwrap())
}

async fn probe(socket: &Path, key: &str) -> bool {
    response(request(socket, key, &["write"]).await)
        .await
        .is_some_and(|r| r.is_err())
}

#[tokio::test]
async fn identities_share_one_socket_and_revoke_independently() {
    let dir = tempfile::tempdir().unwrap();
    let broker = Arc::new(Broker::new(dir.path()).unwrap());
    let socket = &broker.paths.socket;
    let cancel = CancellationToken::new();
    let a = register(&broker, &cancel);
    let b = register(&broker, &CancellationToken::new());
    assert_ne!(a.key, b.key);
    assert_eq!(a.env[0], b.env[0]);
    assert_eq!(a.env[2], b.env[2]);
    let key = b.key.clone();
    tokio::select! {
        never = broker.start().unwrap() => match never {},
        () = async {
            assert!(probe(socket,&a.key).await && probe(socket,&b.key).await);
            assert!(!probe(socket,"invalid").await);
            cancel.cancel();
            assert!(!probe(socket,&a.key).await);
            assert!(probe(socket,&b.key).await);
            drop(b);
            assert!(!probe(socket,&key).await);
        }=>{}
    }
    assert!(!socket.exists());
    let next = Arc::new(Broker::new(dir.path()).unwrap());
    tokio::select! {
        never = next.start().unwrap() => match never {},
        () = async {
            assert!(!probe(socket,&key).await);
            let fresh = register(&next,&CancellationToken::new());
            assert!(probe(socket,&fresh.key).await);
        }=>{}
    }
}

#[tokio::test]
async fn paused_queries_are_bounded_by_execution_and_cancelled_on_revoke() {
    let dir = tempfile::tempdir().unwrap();
    let broker = Arc::new(Broker::new(dir.path()).unwrap());
    let socket = &broker.paths.socket;
    tokio::select! {
        never = broker.start().unwrap() => match never {},
        () = async {
            for fence in [false,true] {
                let a = register(&broker,&CancellationToken::new());
                let b = register(&broker,&CancellationToken::new());
                let grant = broker.contexts.lock().unwrap()[&a.key].clone();
                let mut waiting = Vec::new();
                for _ in 0..4 {
                    waiting.push(request(socket,&a.key,&["list","--here"]).await);
                }
                tokio::time::timeout(Duration::from_secs(2), async {
                    while grant.permits.available_permits()!=0 { tokio::task::yield_now().await; }
                }).await.unwrap();
                let extra = response(request(socket,&a.key,&["list","--here"]).await).await.unwrap();
                assert!(extra.unwrap_err().contains("concurrent"));
                assert!(probe(socket,&b.key).await);
                if fence {grant.context.channel.fenced.cancel();} else {drop(a);}
                for stream in waiting {assert!(response(stream).await.is_none());}
                assert!(probe(socket,&b.key).await);
            }
        }=>{}
    }
}

#[tokio::test]
async fn stable_entrypoint_exclusive_start_and_stale_socket_recovery() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let paths = endpoint::Paths::new(dir.path(), None).unwrap();
    let other = endpoint::Paths::new(dir.path(), Some(runtime.path().to_owned())).unwrap();
    assert!(other.socket.starts_with(runtime.path()));
    let first = paths.bind().unwrap();
    let link = dir.path().join("bin/meepo");
    let inode = link.symlink_metadata().unwrap().ino();
    assert_eq!(link.read_link().unwrap(), std::env::current_exe().unwrap());
    assert_eq!(
        paths.socket.parent().unwrap().metadata().unwrap().mode() & 0o777,
        0o700
    );
    assert!(paths.bind().is_err() && other.bind().is_err());
    assert!(UnixStream::connect(&paths.socket).await.is_ok());
    drop(first);
    drop(std::os::unix::net::UnixListener::bind(&paths.socket).unwrap());
    let restarted = paths.bind().unwrap();
    assert_eq!(inode, link.symlink_metadata().unwrap().ino());
    assert!(UnixStream::connect(&paths.socket).await.is_ok());
    drop(restarted);
    fs::write(&paths.socket, "owner file").unwrap();
    assert!(paths.bind().is_err());
    assert_eq!(fs::read_to_string(&paths.socket).unwrap(), "owner file");
    fs::remove_file(&link).unwrap();
    fs::write(&link, "owner command").unwrap();
    assert!(other.bind().is_err());
    assert_eq!(fs::read_to_string(&link).unwrap(), "owner command");
}

#[test]
fn history_never_finds_its_own_search_command_or_returned_page() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("log.jsonl");
    let (mut journal, _) = Journal::open(&file).unwrap();
    journal
        .append_message(&Message::Assistant {
            origin: "test".into(),
            parts: vec![Part::ToolCall {
                id: "history".into(),
                name: "bash".into(),
                args: json!({"command":"meepo history search absent --here"}),
                opaque: None,
            }],
        })
        .unwrap();
    journal
        .append_message(&Message::ToolResult {
            call: "history".into(),
            parts: vec![Part::Text {
                text: "absent".into(),
            }],
            is_error: false,
        })
        .unwrap();
    assert_eq!(read(&file, "search absent --here")["items"], json!([]));
}

#[test]
fn recorded_here_has_a_single_implicit_session() {
    for query in [
        "read --here --source messages",
        "search word --source messages --here --cursor ref",
    ] {
        let Request::Recorded { args, .. } = parse(query).unwrap() else {
            panic!()
        };
        assert_eq!(args["here"], true);
    }
    for query in [
        "read --source messages",
        "read --here --source messages --scope space",
        "list --here --source messages",
        "read --here --source messages --detail full",
        "read --here --source messages --agent child",
    ] {
        assert!(parse(query).is_err());
    }
}

#[test]
fn archived_segments_are_not_live_checkpoints() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("journal.jsonl");
    let id = uuid::Uuid::new_v4();
    fs::create_dir(path.with_extension("history")).unwrap();
    let file = path.with_extension("history").join(format!("{id}.jsonl"));
    let (mut journal, _) = Journal::open(&file).unwrap();
    journal
        .append_message(&Message::user_text("archive evidence"))
        .unwrap();
    drop(journal);
    assert_eq!(read(&path, "list --here")["segments"][0], id.to_string());
    assert_eq!(
        read(&path, &format!("search evidence --here --segment {id}"))["items"][0]["text"],
        "archive evidence"
    );
    assert!(!path.exists());
    assert!(parse("read --here --segment ../../outside").is_err());
    assert!(parse(&format!("read --here --segment {id} --agent {id}")).is_err());
}
