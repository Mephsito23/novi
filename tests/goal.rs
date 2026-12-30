#[allow(dead_code)]
mod common;
use common::{call, complete, run_with, text};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

async fn run(d: &Path, args: &[&str], responses: Vec<Value>) -> (Output, Vec<Value>) {
    let project = d.join("project");
    fs::create_dir_all(&project).unwrap();
    run_with(d, args, responses, |cmd| {
        cmd.current_dir(&project);
    })
    .await
}
fn local(d: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", d)
        .current_dir(d.join("project"))
        .args(args)
        .output()
        .unwrap()
}
fn status(d: &Path) -> Value {
    let dir = fs::read_dir(d.join(".novi/goals"))
        .unwrap()
        .flatten()
        .find(|e| e.path().join("state.json").exists())
        .unwrap();
    let id = dir.file_name();
    let out = local(d, &["goal", "status", id.to_str().unwrap(), "--json"]);
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
fn signal(id: &str, status: &str, summary: &str) -> Value {
    json!({"type":"function_call","call_id":id,"name":"goal","arguments":json!({"status":status,"summary":summary}).to_string()})
}
fn finish(id: &str) -> Value {
    complete(vec![signal(id, "completed", "verified")])
}
fn stopped(o: &Output) {
    assert!(!o.status.success() && o.stdout.is_empty(), "{o:?}");
}

#[tokio::test]
async fn progress_then_check_failure_then_pause_and_resume_one_session() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let check = "echo checked >> checks; test -f ready";
    let pause = r#"echo once >> ready; for g in "$HOME"/.novi/goals/*/state.json; do g=${g%/*}; "$NOVI_BIN" goal pause "${g##*/}"; done"#;
    let (o, r) = run(
        d,
        &["goal", "fix query", "--check", check, "--max-turns", "3"],
        vec![
            complete(vec![text("already done")]),
            finish("first"),
            complete(vec![call("save", pause), call("tail", "touch forbidden")]),
        ],
    )
    .await;
    stopped(&o);
    assert!(!d.join("project/forbidden").exists());
    assert!(
        !r[0]["instructions"]
            .as_str()
            .unwrap()
            .contains("A reply without tool calls ends")
    );
    assert!(r[1]["input"].to_string().contains("goal is still active"));
    assert!(
        r[2]["input"]
            .to_string()
            .contains("Controller check failed")
    );
    for req in &r {
        assert_eq!(
            req["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|t| t["name"] == "goal")
                .count(),
            1
        );
    }
    let s = status(d);
    assert_eq!(s["reason"], "pause");
    assert_eq!(
        s["receipts"].as_object().unwrap().values().next().unwrap()["status"],
        "applied"
    );
    assert_eq!(s["check_passed"], false);
    let id = s["id"].as_str().unwrap();
    stopped(
        &run(d, &["goal", "resume", id, "--check", "true"], vec![])
            .await
            .0,
    );
    let (o, r) = run(
        d,
        &["goal", "resume", id, "--check", check, "--max-turns", "4"],
        vec![finish("second")],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(o.stdout, b"verified\n");
    let input = r[0]["input"].to_string();
    assert!(
        input.contains("fix query")
            && input.contains("not run")
            && input.contains("Controller check failed")
    );
    let after = status(d);
    assert_eq!(after["status"], "completed");
    assert_eq!(after["session_id"], s["session_id"]);
    assert_eq!(after["requests"], 4);
    assert_eq!(after["cost_usd"], 0.04);
    assert_eq!(after["check_passed"], true);
    assert_eq!(fs::read_dir(d.join(".novi/sessions")).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(d.join("project/ready")).unwrap(),
        "once\n"
    );
    assert_eq!(
        fs::read_to_string(d.join("project/checks")).unwrap(),
        "checked\nchecked\n"
    );
    stopped(
        &run(d, &["goal", "resume", id, "--check", check], vec![])
            .await
            .0,
    );
}
#[tokio::test]
async fn mixed_and_invalid_claims_never_execute_or_check() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let mut bad = signal("bad", "completed", "ok");
    bad["arguments"] = json!(r#"{"status":"completed","summary":"a","summary":"b"}"#);
    let (o, r) = run(
        d,
        &["goal", "save", "--check", "touch forbidden-check"],
        vec![
            complete(vec![
                call("a", "touch forbidden"),
                signal("b", "completed", "premature"),
            ]),
            complete(vec![bad]),
            complete(vec![text(r#"{"status":"completed"}"#)]),
            complete(vec![signal("wait", "blocked", "need input")]),
        ],
    )
    .await;
    stopped(&o);
    assert_eq!(status(d)["status"], "blocked");
    for name in ["forbidden", "forbidden-check"] {
        assert!(!d.join("project").join(name).exists());
    }
    assert_eq!(
        r[1]["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["type"] == "function_call_output")
            .count(),
        2
    );
}
#[tokio::test]
async fn no_tools_policy_still_exposes_only_lifecycle_signal() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::write(d.join("policy"), r#"{"tools":{}}"#).unwrap();
    let (o, r) = run(
        d,
        &["goal", "audit", "--policy", "../policy"],
        vec![complete(vec![signal(
            "s",
            "blocked",
            "need credentials unit-secret",
        )])],
    )
    .await;
    stopped(&o);
    assert_eq!(r[0]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(r[0]["tools"][0]["name"], "goal");
    let s = status(d);
    assert_eq!(s["status"], "blocked");
    assert!(!s.to_string().contains("unit-secret"));
    let id = s["id"].as_str().unwrap();
    let sid = s["session_id"].as_str().unwrap();
    stopped(&run(d, &["-p", "--resume", sid, "continue"], vec![]).await.0);
    stopped(&run(d, &["goal", "resume", id], vec![]).await.0);
    fs::write(d.join("policy"), r#"{"tools":{"bash":"allow"}}"#).unwrap();
    stopped(
        &run(d, &["goal", "resume", id, "--policy", "../policy"], vec![])
            .await
            .0,
    );
    fs::write(d.join("policy"), r#"{"tools":{}}"#).unwrap();
    let (o, _) = run(
        d,
        &["goal", "resume", id, "--policy", "../policy"],
        vec![finish("done")],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
}
#[tokio::test]
async fn goal_policy_enforces_commands_and_fixed_checks() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::write(
        d.join("policy"),
        r#"{"tools":{"bash":"allow"},"bash_commands":["true"]}"#,
    )
    .unwrap();
    stopped(
        &run(
            d,
            &[
                "goal",
                "go",
                "--policy",
                "../policy",
                "--check",
                "touch bad",
            ],
            vec![],
        )
        .await
        .0,
    );
    let (o, r) = run(
        d,
        &["goal", "go", "--policy", "../policy"],
        vec![complete(vec![call("cmd", "touch bad")]), finish("done")],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert!(r[1]["input"].to_string().contains("denied by policy"));
    assert!(!d.join("project/bad").exists());
}
#[tokio::test]
async fn repeated_check_failures_require_a_fresh_success() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, r) = run(
        d,
        &["goal", "go", "--check", "test -f ready"],
        vec![
            finish("first"),
            finish("second"),
            finish("third"),
            complete(vec![call("fix", "touch ready")]),
            finish("fourth"),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    let input = r[3]["input"].to_string();
    assert_eq!(input.matches("Controller check failed").count(), 3);
    assert_eq!(status(d)["check_passed"], true);
}
#[cfg(unix)]
#[tokio::test]
async fn interrupted_check_returns_to_agent_without_accepting_or_replaying() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let check = "echo once >> checks; test -f ready || kill -TERM $$";
    let (o, r) = run(
        d,
        &["goal", "go", "--check", check],
        vec![
            finish("first"),
            complete(vec![call("fix", "touch ready")]),
            finish("second"),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert!(r[1]["input"].to_string().contains("outcome unknown"));
    assert_eq!(
        fs::read_to_string(d.join("project/checks")).unwrap(),
        "once\nonce\n"
    );
    let s = status(d);
    assert_eq!(s["checking"], false);
    assert_eq!(s["check_passed"], true);
}
#[tokio::test]
async fn turn_and_cost_limits_are_cumulative() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "go", "--max-turns", "1", "--max-cost-usd", "0.01"],
        vec![complete(vec![call("one", "echo x >> work")])],
    )
    .await;
    stopped(&o);
    let s = status(d);
    assert_eq!(s["reason"], "turn_limit");
    let id = s["id"].as_str().unwrap();
    stopped(&run(d, &["goal", "resume", id], vec![]).await.0);
    stopped(
        &run(d, &["goal", "resume", id, "--max-turns", "2"], vec![])
            .await
            .0,
    );
    let (o, _) = run(
        d,
        &[
            "goal",
            "resume",
            id,
            "--max-turns",
            "2",
            "--max-cost-usd",
            "0.02",
        ],
        vec![finish("last")],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(status(d)["cost_usd"], 0.02);
    assert_eq!(fs::read_to_string(d.join("project/work")).unwrap(), "x\n");
}
#[tokio::test]
async fn timeout_stops_only_the_batch_and_never_replays() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let timed = json!({"type":"function_call","name":"bash","call_id":"a","arguments":json!({"command":"echo x >> work; sleep 30","timeout_s":1}).to_string()});
    let (o, r) = run(
        d,
        &["goal", "go"],
        vec![
            complete(vec![timed, call("b", "touch forbidden")]),
            complete(vec![
                call("inspect", "test -f work"),
                call("next", "touch ready"),
            ]),
            finish("done"),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert!(!d.join("project/forbidden").exists());
    assert!(d.join("project/ready").exists());
    let input = r[1]["input"].to_string();
    assert!(
        input.contains("timeout") && input.contains("not run") && input.contains("do not replay")
    );
    let log = String::from_utf8_lossy(&o.stderr);
    assert!(log.contains("Goal continues · Bash outcome unknown"));
    assert!(log.contains("echo x >> work") && log.contains("1s timeout"));
    let s = status(d);
    assert_eq!(s["status"], "completed");
    assert_eq!(s["needs_ack"], false);
    assert_eq!(s["requests"], 3);
    let pending = common::transcript_path(d).with_file_name("pending.json");
    assert!(!pending.exists());
    assert_eq!(fs::read_to_string(d.join("project/work")).unwrap(), "x\n");
}
#[cfg(unix)]
#[tokio::test]
async fn signal_without_exit_code_still_records_results_and_skips_the_tail() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, r) = run(
        d,
        &["goal", "go", "--json"],
        vec![
            complete(vec![
                call("failed", "exit 1"),
                call("lost", "kill -TERM $$"),
                call("skip", "touch bad"),
            ]),
            finish("done"),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert!(!d.join("project/bad").exists());
    assert!(r[1]["input"].to_string().contains("outcome unknown"));
    let stdout = String::from_utf8_lossy(&o.stdout);
    let result: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(result["goal_status"], "completed");
    for key in ["failed", "unknown", "skipped"] {
        assert_eq!(result["tool_summary"][key], 1);
    }
}
#[tokio::test]
async fn duplicate_tool_ids_reject_the_batch_without_stopping_the_goal() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, r) = run(
        d,
        &["goal", "go"],
        vec![
            complete(vec![call("same", "echo once >> work")]),
            complete(vec![
                call("new", "touch bad"),
                call("same", "echo once >> work"),
            ]),
            finish("done"),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert!(r[2]["input"].to_string().contains("duplicate call_id"));
    assert!(!d.join("project/bad").exists());
    assert_eq!(
        fs::read_to_string(d.join("project/work")).unwrap(),
        "once\n"
    );
}
#[tokio::test]
async fn refusal_stops_goal_even_after_a_malformed_call() {
    let dir = tempdir().unwrap();
    let (o, _) = run(
        dir.path(),
        &["goal", "go", "--max-turns", "2"],
        vec![complete(vec![
            call("", "touch bad"),
            json!({"type":"message","role":"assistant","content":[{"type":"refusal"}]}),
        ])],
    )
    .await;
    stopped(&o);
    assert!(String::from_utf8_lossy(&o.stderr).contains("model refused"));
    assert!(!dir.path().join("project/bad").exists());
}

#[tokio::test]
async fn goal_recovers_after_three_empty_replies() {
    let dir = tempdir().unwrap();
    let mut responses = vec![complete(vec![]); 3];
    responses.push(finish("done"));
    let (o, _) = run(dir.path(), &["goal", "go", "--max-turns", "4"], responses).await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(status(dir.path())["requests"], 4);
}
#[tokio::test]
async fn deadline_and_unknown_cost_fail_closed() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "go", "--max-runtime", "1", "--max-cost-usd", "2"],
        vec![json!({"mock_stall":true})],
    )
    .await;
    stopped(&o);
    let s = status(d);
    assert_eq!(s["reason"], "time_limit");
    assert!(s["cost_usd"].is_null());
    let id = s["id"].as_str().unwrap();
    for args in [
        vec!["goal", "resume", id, "--ack-interrupted"],
        vec![
            "goal",
            "resume",
            id,
            "--ack-interrupted",
            "--max-runtime",
            "30",
        ],
    ] {
        stopped(&run(d, &args, vec![]).await.0);
    }
}
#[tokio::test]
async fn compaction_keeps_anchor_and_charges_the_summary() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(
        d.join(".novi/config.json"),
        json!({"compaction":{"enabled":true,"threshold_tokens":1000,"keep_recent_tokens":0}})
            .to_string(),
    )
    .unwrap();
    let mut first = complete(vec![text("progress")]);
    first["usage"]["input_tokens"] = json!(4000);
    let objective = format!("preserve API {}", "context ".repeat(500));
    let (o, r) = run(
        d,
        &["goal", &objective, "--max-turns", "3"],
        vec![
            first,
            complete(vec![text("short checkpoint")]),
            finish("done"),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(r[1]["tools"], json!([]));
    assert!(r[2]["input"][0].to_string().contains("preserve API"));
    assert!(r[2]["input"].to_string().contains("short checkpoint"));
    assert_eq!(status(d)["requests"], 3);
    assert_eq!(status(d)["cost_usd"], 0.03);
}

#[tokio::test]
async fn hard_exit_reserves_runtime_and_never_replays_completed_operations() {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join("project")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let launch = |args: &[&str]| {
        let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"));
        cmd.env_clear()
            .env("HOME", d)
            .env("PATH", "/bin:/usr/bin")
            .env("OPENAI_API_KEY", "unit-secret")
            .env("NOVI_MODEL", "test-model")
            .env(
                "OPENAI_BASE_URL",
                format!("http://{}/v1", listener.local_addr().unwrap()),
            )
            .current_dir(d.join("project"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let reply = async |response: Value| {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = common::read_request(&mut socket, Some("Bearer unit-secret")).await;
        let body = response.to_string();
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        socket.write_all(header.as_bytes()).await.unwrap();
        socket.write_all(body.as_bytes()).await.unwrap();
        request
    };
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        let mut child = launch(&["goal", "do work"]);
        reply(complete(vec![call("once", "echo once >> marker")])).await;
        let (mut socket, _) = listener.accept().await.unwrap();
        common::read_request(&mut socket, Some("Bearer unit-secret")).await;
        let other = launch(&["goal", "other"]).wait_with_output().await.unwrap();
        assert!(
            !other.status.success()
                && String::from_utf8_lossy(&other.stderr).contains("another goal")
        );
        child.kill().await.unwrap();
        let state = status(d);
        assert_eq!(state["reason"], "interrupted");
        assert!(state["elapsed"]["secs"].as_u64().unwrap() >= 5);
        assert_eq!(state["requests"], 2);
        assert!(state["cost_usd"].is_null());
        let id = state["id"].as_str().unwrap();
        stopped(
            &launch(&["goal", "resume", id])
                .wait_with_output()
                .await
                .unwrap(),
        );
        let resumed = launch(&["goal", "resume", id, "--ack-interrupted"]);
        let req = reply(finish("end")).await;
        assert!(req["input"].to_string().contains("once"));
        assert!(resumed.wait_with_output().await.unwrap().status.success());
        assert_eq!(
            fs::read_to_string(d.join("project/marker")).unwrap(),
            "once\n"
        );
        assert_eq!(status(d)["session_id"], state["session_id"]);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn normal_run_does_not_expose_goal() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, r) = run(d, &["-p", "go"], vec![complete(vec![text("answer")])]).await;
    assert!(o.status.success());
    assert_eq!(o.stdout, b"answer\n");
    assert!(
        r[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["name"] != "goal")
    );
    assert!(
        r[0]["instructions"]
            .as_str()
            .unwrap()
            .contains("A reply without tool calls ends")
    );
}
