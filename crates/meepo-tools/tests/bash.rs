//! The `bash` tool: output, exit codes, limits, and killing the whole process group.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use serde_json::json;
use support::Fixture;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn output_is_returned() {
    let fx = Fixture::new();
    let out = fx.call("bash", json!({"command": "echo hello"})).await;
    assert!(!out.is_error);
    assert_eq!(out.text, "hello\n");
}

#[tokio::test]
async fn commands_run_in_the_task_directory() {
    let fx = Fixture::new();
    let out = fx.call("bash", json!({"command": "pwd"})).await;
    assert_eq!(out.text.trim_end(), fx.root().to_str().unwrap());
}

#[tokio::test]
async fn stderr_is_part_of_the_output() {
    let fx = Fixture::new();
    let out = fx
        .call("bash", json!({"command": "echo out; echo err >&2"}))
        .await;
    assert!(out.text.contains("out\n") && out.text.contains("err\n"));
}

#[tokio::test]
async fn no_output_is_said_so() {
    let fx = Fixture::new();
    let out = fx.call("bash", json!({"command": "true"})).await;
    assert!(!out.is_error);
    assert_eq!(out.text, "(no output)");
}

#[tokio::test]
async fn a_failing_command_reports_its_exit_code() {
    let fx = Fixture::new();
    let out = fx
        .call("bash", json!({"command": "echo partial; exit 3"}))
        .await;
    assert!(out.is_error);
    assert_eq!(out.text, "partial\n\n\nCommand exited with code 3");
}

#[tokio::test]
async fn a_failing_command_without_output_reports_only_the_code() {
    let fx = Fixture::new();
    let out = fx.call("bash", json!({"command": "exit 7"})).await;
    assert_eq!(out.text, "(no output)\n\nCommand exited with code 7");
}

#[tokio::test]
async fn a_signal_is_reported_as_128_plus_its_number() {
    let fx = Fixture::new();
    let out = fx.call("bash", json!({"command": "kill -9 $$"})).await;
    assert!(
        out.text.ends_with("Command exited with code 137"),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn long_output_keeps_the_tail_and_the_whole_goes_to_a_file() {
    let fx = Fixture::new();
    let out = fx.call("bash", json!({"command": "seq 1 5000"})).await;
    assert!(!out.is_error);
    assert!(out.text.starts_with("3001\n3002\n"));
    let notice = out.text.rsplit("\n\n").next().unwrap();
    assert!(
        notice.starts_with("[Showing lines 3001-5000 of 5000. Full output: "),
        "{notice}"
    );
    let path = notice
        .trim_start_matches("[Showing lines 3001-5000 of 5000. Full output: ")
        .trim_end_matches(']');
    let full = std::fs::read_to_string(path).unwrap();
    assert_eq!(full.lines().count(), 5000);
    assert!(path.starts_with(fx.root().join(".tool-output").to_str().unwrap()));
    let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[tokio::test]
async fn a_huge_single_line_is_cut_from_its_start() {
    let fx = Fixture::new();
    let out = fx
        .call(
            "bash",
            json!({"command": "head -c 100000 /dev/zero | tr '\\0' 'x'"}),
        )
        .await;
    assert!(
        out.text
            .contains("[Showing last 50.0KB of line 1 (line is 97.7KB). Full output: ")
    );
}

#[tokio::test]
async fn the_timeout_kills_the_command_and_says_so() {
    let fx = Fixture::new();
    let started = Instant::now();
    let out = fx
        .call(
            "bash",
            json!({"command": "echo start; sleep 30", "timeout": 0.5}),
        )
        .await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(out.is_error);
    assert_eq!(out.text, "start\n\n\nCommand timed out after 0.5 seconds");
}

#[tokio::test]
async fn an_invalid_timeout_is_refused() {
    let fx = Fixture::new();
    let out = fx
        .call("bash", json!({"command": "true", "timeout": -1}))
        .await;
    assert_eq!(
        out.text,
        "Invalid timeout: must be a finite number of seconds"
    );
    let out = fx
        .call("bash", json!({"command": "true", "timeout": 3e9}))
        .await;
    assert_eq!(out.text, "Invalid timeout: maximum is 2147483.647 seconds");
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[tokio::test]
async fn cancelling_kills_background_children_too() {
    let fx = Fixture::new();
    let tool = fx.tool("bash");
    let cancel = CancellationToken::new();
    let run = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tool.call(
                "c",
                json!({"command": "sleep 60 & echo $! > child.pid; wait"}),
                cancel,
            )
            .await
        })
    };
    let pid_file = fx.root().join("child.pid");
    for _ in 0..100 {
        if pid_file.exists() && !std::fs::read_to_string(&pid_file).unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .to_owned();
    assert!(alive(&pid));
    cancel.cancel();
    let out = run.await.unwrap();
    assert!(out.is_error);
    assert!(out.text.ends_with("Command aborted"), "{}", out.text);
    for _ in 0..100 {
        if !alive(&pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the background child survived the cancel");
}

#[tokio::test]
async fn a_background_process_holding_the_pipes_does_not_hold_the_call() {
    let fx = Fixture::new();
    let started = Instant::now();
    let out = fx
        .call("bash", json!({"command": "sleep 20 & echo done"}))
        .await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(out.text, "done\n");
}

#[tokio::test]
async fn the_worker_environment_loses_meepo_variables_but_keeps_the_rest() {
    // `.cargo/config.toml` gives the test process MEEPO_TEST_SECRET.
    assert!(std::env::var("MEEPO_TEST_SECRET").is_ok());
    let fx = Fixture::with_env(vec![(
        "MEEPO_IDEMPOTENCY_KEY".to_owned(),
        "t1-1".to_owned(),
    )]);
    let out = fx
        .call(
            "bash",
            json!({"command": "echo \"secret=[$MEEPO_TEST_SECRET] key=[$MEEPO_IDEMPOTENCY_KEY] path_set=[${PATH:+yes}]\""}),
        )
        .await;
    assert_eq!(out.text, "secret=[] key=[t1-1] path_set=[yes]\n");
}

#[tokio::test]
async fn a_missing_working_directory_is_reported() {
    let fx = Fixture::new();
    std::fs::remove_dir_all(fx.root()).unwrap();
    let out = fx.call("bash", json!({"command": "true"})).await;
    assert!(out.is_error);
    assert!(out.text.starts_with("Working directory does not exist: "));
}

#[tokio::test]
async fn pipeline_failures_survive_output_filtering_without_enabling_errexit() {
    let fx = Fixture::new();
    let out = fx
        .call(
            "bash",
            json!({"command":"(exit 7) | tail -1", "description":"Run tests"}),
        )
        .await;
    assert!(out.is_error && out.text.ends_with("code 7"));
    let out = fx
        .call("bash", json!({"command":"false; echo recovered"}))
        .await;
    assert!(!out.is_error);
    assert_eq!(out.text, "recovered\n");
    let out = fx.call("bash", json!({"command":"yes | head -1"})).await;
    assert!(out.is_error && out.text.contains("code 141") && out.text.contains("Possible SIGPIPE"));
}
