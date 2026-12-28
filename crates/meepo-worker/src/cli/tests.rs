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

#[tokio::test]
async fn socket_credentials_do_not_move_between_runs_or_outlive_a_broker() {
    use std::os::unix::fs::PermissionsExt;
    let start = || {
        let link = Arc::new(crate::link::Link::new());
        Context {
            channel: Arc::new(RunChannel::new("run".into(), 1, link)),
            journal: PathBuf::new(),
            conversation_root: None,
            child: false,
        }
        .start(CancellationToken::new())
        .unwrap()
    };
    let a = start();
    let b = start();
    let env = |broker: &Broker, name: &str| {
        broker
            .env
            .iter()
            .find(|(k, _)| k == name)
            .unwrap()
            .1
            .clone()
    };
    let endpoint = env(&a, SOCKET);
    let parent = Path::new(&endpoint).parent().unwrap();
    assert_eq!(
        fs::metadata(parent).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for (owner, valid) in [(&a, true), (&b, false)] {
        let mut stream = UnixStream::connect(&endpoint).await.unwrap();
        let request = serde_json::to_vec(&(env(owner, CONTEXT), ["write"])).unwrap();
        stream.write_all(&request).await.unwrap();
        stream.shutdown().await.unwrap();
        let mut body = Vec::new();
        stream.read_to_end(&mut body).await.unwrap();
        if valid {
            assert!(serde_json::from_slice::<Reply>(&body).unwrap().is_err());
        } else {
            assert!(body.is_empty());
        }
    }
    drop(a);
    assert!(!parent.exists());
    assert!(UnixStream::connect(&endpoint).await.is_err());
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
