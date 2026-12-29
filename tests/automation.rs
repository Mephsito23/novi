mod common;
use common::{call, complete, run, text};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
    time::Duration,
};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn local(d: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", d)
        .env("NOVI_MODEL", "test-model")
        .current_dir(d)
        .stdin(Stdio::null())
        .args(args)
        .output()
        .unwrap()
}
fn rows(out: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}
fn native(id: &str, name: &str, args: Value) -> Value {
    json!({"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()})
}
#[tokio::test]
async fn tool_outcome_is_not_conversation_outcome() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (out, _) = run(
        d,
        &["-p", "--json", "--yes", "go"],
        vec![
            complete(vec![call("a", "echo compiling; exit 7")]),
            complete(vec![text("Failed check")]),
        ],
    )
    .await;
    let r = rows(&out);
    let end = r.iter().find(|r| r["type"] == "tool_end").unwrap();
    assert_eq!(end["error_code"], "TOOL_FAILED");
    assert_eq!(end["exit_code"], 7);
    assert_eq!(end["status"], "failed");
    assert!(
        r.iter()
            .any(|e| e["type"] == "tool_output" && e["delta"] == "compiling\n")
    );
    assert_eq!(r.last().unwrap()["tool_summary"]["failed"], 1);
}
#[tokio::test]
async fn policy_file_operations_and_replay() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::write(d.join("policy.json"),json!({"tools":{"read":"allow","write":"allow","mkdir":"allow","move":"allow","delete":"allow"},"files":{"writable":["Sources","Sources/**"],"readonly":["Sources/protected/**"]}}).to_string()).unwrap();
    let (out, req) = run(
        d,
        &[
            "-p",
            "--json",
            "--policy",
            "policy.json",
            "--record-events",
            "--request-id",
            "build-1",
            "go",
        ],
        vec![
            complete(vec![
                native("a", "mkdir", json!({"path":"Sources"})),
                native("b", "write", json!({"path":"Sources/a","content":"hello"})),
                native("c", "move", json!({"path":"Sources/a","to":"Sources/b"})),
                native("d", "delete", json!({"path":"Sources/b"})),
            ]),
            complete(vec![text("done")]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert!(!d.join("Sources/b").exists());
    assert_eq!(req[0]["tools"].as_array().unwrap().len(), 5);
    let events = rows(&out);
    let end = events.last().unwrap();
    assert_eq!(end["tool_summary"]["succeeded"], 4);
    assert_eq!(end["native_file_changes"]["moved"], 1);
    for (i, e) in events.iter().enumerate() {
        assert_eq!(e["seq"], i + 1);
        assert_eq!(e["request_id"], "build-1");
        assert_eq!(e["session_id"], end["session_id"]);
        assert_eq!(e["run_id"], end["run_id"]);
    }
    let replay = local(
        d,
        &[
            "sessions",
            "events",
            end["session_id"].as_str().unwrap(),
            "--run-id",
            end["run_id"].as_str().unwrap(),
            "--after",
            "2",
            "--json",
        ],
    );
    assert_eq!(rows(&replay), events[2..]);
    let id = end["session_id"].as_str().unwrap();
    let list = rows(&local(d, &["sessions", "--json"]));
    let show: Value =
        serde_json::from_slice(&local(d, &["sessions", "show", id, "--json"]).stdout).unwrap();
    let status = rows(&local(d, &["sessions", "status", id, "--json"]));
    for item in [&list[0][0], &show, &status[0]] {
        assert_eq!(item["session_id"], id);
        assert_eq!(item["session_path"], end["session_path"]);
    }
    for (i, tool) in [
        call("x", "touch denied"),
        native("y", "write", json!({"path":"other","content":"no"})),
        native(
            "z",
            "write",
            json!({"path":"Sources/protected/file","content":"no"}),
        ),
        native("w", "move", json!({"path":"Sources/b","to":"other"})),
    ]
    .into_iter()
    .enumerate()
    {
        let (o, _) = run(
            d,
            &["-p", "--json", "--policy", "policy.json", "go"],
            vec![complete(vec![tool])],
        )
        .await;
        assert!(!o.status.success(), "{i}");
        let r = rows(&o);
        assert_eq!(r.last().unwrap()["error_code"], "TOOL_DENIED");
        assert_eq!(r[r.len() - 2]["executed"], false);
    }
    assert!(!d.join("denied").exists() && !d.join("other").exists());
}
#[test]
fn offline_capabilities_and_invalid_policy() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let cap = local(d, &["capabilities", "--json"]);
    assert_eq!(rows(&cap)[0]["event_schemas"], json!([2]));
    for policy in [
        json!({"tools":{"typo":"allow"}}),
        json!({"tools":{"bash":"allow"},"files":{"writable":["Sources/**"]}}),
        json!({"tools":{},"files":{"writable":["../x"]}}),
    ] {
        fs::write(d.join("policy"), policy.to_string()).unwrap();
        let out = local(d, &["-p", "--json", "--policy", "policy", "task"]);
        assert!(!out.status.success());
        assert_eq!(rows(&out)[0]["error_code"], "INVALID_POLICY");
    }
    let out = local(d, &["sessions", "check", "missing", "--json"]);
    assert_eq!(rows(&out)[0]["reason"], "SESSION_NOT_FOUND");
    let out = local(d, &["sessions", "status", "missing", "--json"]);
    assert!(!out.status.success());
    assert_eq!(rows(&out)[0]["error_code"], "SESSION_NOT_FOUND");
    fs::write(d.join(".novi/config.json"), "broken").unwrap();
    let out = local(d, &["doctor", "--json"]);
    assert!(!out.status.success());
    assert_eq!(rows(&out)[0]["error_code"], "CONFIG_ERROR");
}
#[tokio::test]
async fn policy_extensions_are_opt_in_and_empty_tools_are_omitted() {
    let dir = tempdir().unwrap();
    let worker = tempdir().unwrap();
    let d = dir.path();
    for (root, name) in [(worker.path(), "personalfixture"), (d, "projectfixture")] {
        let path = root.join("skills").join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("SKILL.md"), "fixture description").unwrap();
    }
    fs::write(
        worker.path().join("config.json"),
        json!({
            "model_options":{"test-model":{"request_extra":{"temperature":0.4}}},
            "hooks":{"post_turn":"cat > receipt"},
            "mcp_servers":{"fixturehost":{"command":"/bin/true"}}
        })
        .to_string(),
    )
    .unwrap();
    for ext in [
        json!({}),
        json!({"skills":true,"mcp":true}),
        json!({"project_skills":true,"hooks":true}),
    ] {
        fs::write(
            d.join("policy"),
            json!({"tools":{},"extensions":ext}).to_string(),
        )
        .unwrap();
        let (out, req) = common::run_with(
            d,
            &["-p", "--json", "--policy", "policy", "go"],
            vec![complete(vec![text("ok")])],
            |cmd| {
                cmd.env("NOVI_HOME", worker.path());
            },
        )
        .await;
        assert!(out.status.success(), "{out:?}");
        assert!(req[0].get("tools").is_none() && req[0].get("parallel_tool_calls").is_none());
        assert_eq!(req[0]["temperature"], 0.4);
        let context = req[0]["input"].to_string();
        for (name, option) in [
            ("personalfixture", "skills"),
            ("projectfixture", "project_skills"),
            ("fixturehost", "mcp"),
        ] {
            assert_eq!(
                context.contains(name),
                ext[option] == true,
                "{name}: {context}"
            );
        }
        assert_eq!(d.join("receipt").exists(), ext["hooks"] == true);
    }
}
#[tokio::test]
async fn policy_cannot_edit_itself_and_no_op_edits_are_not_changes() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let policy = json!({"tools":{"read":"allow","edit":"allow","delete":"allow"}}).to_string();
    fs::write(d.join("policy"), &policy).unwrap();
    fs::write(d.join("file"), "original").unwrap();
    let (out, _) = run(
        d,
        &["-p", "--json", "--policy", "policy", "go"],
        vec![complete(vec![
            native("a", "read", json!({"files":["file","policy"]})),
            native(
                "b",
                "edit",
                json!({"path":"file","old":"original","new":"original"}),
            ),
            native("c", "delete", json!({"path":"./policy"})),
        ])],
    )
    .await;
    let events = rows(&out);
    let result = events.last().unwrap();
    assert_eq!(result["native_file_changes"]["modified"], 0);
    assert_eq!(result["tool_summary"]["succeeded"], 2);
    assert_eq!(events[events.len() - 2]["error_code"], "TOOL_DENIED");
    assert_eq!(fs::read_to_string(d.join("policy")).unwrap(), policy);
}
#[tokio::test]
async fn configuration_root_and_command_rules_are_independent() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let worker = tempdir().unwrap();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(d.join(".novi/config.json"), "invalid").unwrap();
    fs::write(
        d.join("policy"),
        json!({"tools":{"bash":"allow"},"bash_commands":["echo check"]}).to_string(),
    )
    .unwrap();
    let (out, _) = common::run_with(
        d,
        &["-p", "--json", "--policy", "policy", "go"],
        vec![complete(vec![
            call("1", "echo check"),
            call("2", "touch denied"),
        ])],
        |cmd| {
            cmd.env("NOVI_HOME", worker.path());
        },
    )
    .await;
    let r = rows(&out);
    let end = r.last().unwrap();
    assert_eq!(end["tool_summary"]["succeeded"], 1);
    assert_eq!(end["error_code"], "TOOL_DENIED");
    assert!(!d.join("denied").exists() && !d.join(".novi/sessions").exists());
    assert!(
        worker
            .path()
            .join("sessions")
            .join(end["session_id"].as_str().unwrap())
            .is_dir()
    );
}
#[tokio::test]
async fn moves_never_replace_and_deletes_require_current_read() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    for file in ["a", "b"] {
        fs::write(d.join(file), file).unwrap();
    }
    let (out, _) = run(
        d,
        &["--yes", "-p", "--json", "go"],
        vec![
            complete(vec![
                native("0", "delete", json!({"path":"a"})),
                native("1", "read", json!({"path":"a"})),
                native("2", "move", json!({"path":"a","to":"b"})),
                call("3", "printf changed > a"),
                native("4", "delete", json!({"path":"a"})),
            ]),
            complete(vec![text("done")]),
        ],
    )
    .await;
    assert_eq!(rows(&out).last().unwrap()["tool_summary"]["failed"], 3);
    assert_eq!(fs::read_to_string(d.join("a")).unwrap(), "changed");
    assert_eq!(fs::read_to_string(d.join("b")).unwrap(), "b");
}
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn directory_moves_check_every_target_and_never_delete_recursively() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir_all(d.join("old/in")).unwrap();
    fs::write(d.join("old/in/file"), "data").unwrap();
    fs::write(d.join("policy"),json!({"tools":{"read":"allow","move":"allow","delete":"allow"},"files":{"writable":["**"],"readonly":["bad/in/file"]}}).to_string()).unwrap();
    let (out, _) = run(
        d,
        &["-p", "--json", "--policy", "policy", "go"],
        vec![
            complete(vec![
                native("a", "move", json!({"path":"old","to":"new"})),
                native("b", "read", json!({"path":"old/in/file"})),
                native("c", "move", json!({"path":"old","to":"bad"})),
                native("d", "delete", json!({"path":"old"})),
                native("e", "move", json!({"path":"old","to":"new"})),
            ]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert_eq!(rows(&out).last().unwrap()["tool_summary"]["failed"], 3);
    assert_eq!(fs::read_to_string(d.join("new/in/file")).unwrap(), "data");
}
#[tokio::test]
async fn run_budget_and_usage_are_independent() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (out, _) = run(
        d,
        &["-p", "--json", "first"],
        vec![complete(vec![text("done")])],
    )
    .await;
    let id = rows(&out)[0]["session_id"].as_str().unwrap().to_owned();
    assert!(common::transcript_path(d).exists());
    let (out, _) = run(
        d,
        &[
            "-p",
            "--json",
            "--max-cost-usd",
            "0.01",
            "--yes",
            "--resume",
            &id,
            "second",
        ],
        vec![complete(vec![call("b", "true")])],
    )
    .await;
    let r = rows(&out);
    let end = r.last().unwrap();
    assert_eq!(end["error_code"], "BUDGET_EXCEEDED");
    assert_eq!(end["run_usage"]["model_calls"], 1);
    assert_eq!(end["session_usage"]["model_calls"], 2);
}
#[tokio::test]
async fn invalid_first_frame_and_early_cancel_do_not_start_a_session() {
    for (input, code) in [
        ("", "INVALID_CONTROL"),
        ("{\"type\":\"status\"}\n", "INVALID_CONTROL"),
        ("{\"type\":\"cancel\"}\n", "INTERRUPTED"),
    ] {
        let dir = tempdir().unwrap();
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"))
            .env_clear()
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .args(["-p", "--json", "--control", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .await
            .unwrap();
        let out = tokio::time::timeout(Duration::from_secs(4), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(!out.status.success());
        let events = rows(&out);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["error_code"], code);
        assert!(events[0]["session_id"].is_null());
    }
}
async fn child(d: &Path, more: &[&str]) -> (tokio::process::Child, tokio::net::TcpStream) {
    child_with_start(d, more, |_| {}).await
}
async fn child_with_start(
    d: &Path,
    more: &[&str],
    before_request: impl FnOnce(&Path),
) -> (tokio::process::Child, tokio::net::TcpStream) {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    child_on(&server, d, more, before_request).await
}
async fn child_on(
    server: &tokio::net::TcpListener,
    d: &Path,
    more: &[&str],
    before_request: impl FnOnce(&Path),
) -> (tokio::process::Child, tokio::net::TcpStream) {
    let mut p = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", d)
        .env("PATH", "/bin:/usr/bin")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .env("NOVI_MODEL", "test-model")
        .current_dir(d)
        .args([
            "-p",
            "--json",
            "--yes",
            if more.contains(&"--control") {
                "-"
            } else {
                "go"
            },
        ])
        .args(more)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    if more.contains(&"--control") {
        p.stdin
            .as_mut()
            .unwrap()
            .write_all(b"{\"type\":\"task\",\"text\":\"-\"}\n")
            .await
            .unwrap();
    }
    if d.join(".novi/config.json").exists() {
        tokio::time::timeout(Duration::from_secs(4), async {
            while !d.join("start").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
    before_request(d);
    // Child::wait closes stdin even if select cancels that branch.
    let mut socket = tokio::time::timeout(Duration::from_secs(4), server.accept())
        .await
        .unwrap()
        .unwrap()
        .0;
    let req = common::read_request(&mut socket, None).await;
    assert_eq!(
        common::first_task(&req),
        if more.contains(&"--control") {
            "-"
        } else {
            "go"
        }
    );
    (p, socket)
}
async fn reply(socket: &mut tokio::net::TcpStream, items: Vec<Value>) {
    let body = complete(items).to_string();
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
}
#[tokio::test]
async fn slow_reader_keeps_making_progress_inside_one_event() {
    use tokio::io::AsyncReadExt;
    let tmp = tempdir().unwrap();
    let (mut p, mut socket) = child(tmp.path(), &[]).await;
    let mut stdout = p.stdout.take().unwrap();
    let answer = "x".repeat(1_200_000);
    reply(&mut socket, vec![text(&answer)]).await;
    let mut data = vec![0; 1_100_000];
    for chunk in data.chunks_mut(50_000) {
        stdout.read_exact(chunk).await.unwrap();
        tokio::time::sleep(Duration::from_millis(260)).await;
    }
    stdout.read_to_end(&mut data).await.unwrap();
    assert!(p.wait().await.unwrap().success());
    let last: Value =
        serde_json::from_str(std::str::from_utf8(&data).unwrap().lines().last().unwrap()).unwrap();
    assert_eq!(last["summary"].as_str().unwrap().len(), answer.len());
}
#[tokio::test]
async fn stalled_reader_cannot_disable_runtime_limit() {
    check_stalled_reader(&["--max-runtime", "1", "--record-events"], 4, "MAX_RUNTIME").await;
}
#[tokio::test]
async fn stalled_reader_stops_even_without_deadlines() {
    check_stalled_reader(&["--record-events"], 9, "OUTPUT_BLOCKED").await;
}
async fn check_stalled_reader(args: &[&str], timeout: u64, expected: &str) {
    let dir = tempdir().unwrap();
    let (mut p, mut socket) = child(dir.path(), args).await;
    let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
    let first: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    reply(
        &mut socket,
        vec![
            text(&"large ".repeat(100_000)),
            call("blocked", "touch marker"),
        ],
    )
    .await;
    let status = tokio::time::timeout(Duration::from_secs(timeout), p.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(!status.success());
    assert!(!dir.path().join("marker").exists());
    let replay = local(
        dir.path(),
        &[
            "sessions",
            "events",
            first["session_id"].as_str().unwrap(),
            "--run-id",
            first["run_id"].as_str().unwrap(),
        ],
    );
    assert_eq!(rows(&replay).last().unwrap()["error_code"], expected);
}
#[cfg(unix)]
#[tokio::test]
async fn sigterm_works_with_a_full_output_pipe() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let dir = tempdir().unwrap();
    let (mut p, mut socket) = child(dir.path(), &["--record-events"]).await;
    let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
    let first: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let log = Path::new(first["session_path"].as_str().unwrap()).join(format!(
        "events-{}.jsonl",
        first["run_id"].as_str().unwrap()
    ));
    reply(
        &mut socket,
        vec![
            text(&"large ".repeat(100_000)),
            call("blocked", "touch marker"),
        ],
    )
    .await;
    tokio::time::timeout(Duration::from_secs(4), async {
        while log.metadata().unwrap().len() < 500_000 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    kill(Pid::from_raw(p.id().unwrap() as i32), Signal::SIGTERM).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), p.wait())
            .await
            .unwrap()
            .unwrap()
            .code(),
        Some(130)
    );
    assert!(!dir.path().join("marker").exists());
    let last: Value =
        serde_json::from_str(fs::read_to_string(log).unwrap().lines().last().unwrap()).unwrap();
    assert_eq!(last["error_code"], "INTERRUPTED");
}
#[tokio::test]
async fn completed_tool_survives_disconnect_before_tool_end() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (mut p, mut socket) = child(d, &["--record-events"]).await;
    let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
    reply(
        &mut socket,
        vec![call(
            "c1",
            "echo ready; while [ ! -f release ]; do sleep 0.05; done; echo done > marker",
        )],
    )
    .await;
    tokio::time::timeout(Duration::from_secs(4), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.contains("tool_output") {
                break;
            }
        }
    })
    .await
    .unwrap();
    drop(lines);
    fs::write(d.join("release"), "").unwrap();
    assert!(
        !tokio::time::timeout(Duration::from_secs(4), p.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(d.join("marker").exists());
    let transcript = common::transcript_path(d);
    let pending = transcript.with_file_name("pending.json");
    let file = if pending.exists() {
        pending
    } else {
        transcript
    };
    let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert!(
        saved["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["call_id"] == "c1"
                && i["output"].as_str().is_some_and(|s| s.contains("[exit 0,")))
    );
}
#[tokio::test]
async fn decimal_budget_stops_at_exact_limit() {
    let dir = tempdir().unwrap();
    let responses = (0..10)
        .map(|i| {
            let mut res = complete(vec![call(&format!("cmd{i}"), "true")]);
            res["usage"]["cost_usd"] = json!(0.1);
            res
        })
        .collect();
    let (out, _) = run(
        dir.path(),
        &["-p", "--json", "--yes", "--max-cost-usd", "1", "task"],
        responses,
    )
    .await;
    let r = rows(&out);
    let end = r.last().unwrap();
    assert_eq!(end["run_usage"]["cost_usd"], 1.0);
    assert_eq!(end["error_code"], "BUDGET_EXCEEDED");
}
#[tokio::test]
async fn run_cost_is_known_despite_unknown_history() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let mut first = complete(vec![text("ok")]);
    first["usage"]["cost_usd"] = Value::Null;
    let (out, _) = run(d, &["-p", "--json", "go"], vec![first]).await;
    let id = rows(&out)[0]["session_id"].as_str().unwrap().to_owned();
    let (check, _) = run(
        d,
        &["sessions", "check", &id, "--json", "--max-cost-usd", "0.02"],
        vec![],
    )
    .await;
    assert_eq!(rows(&check)[0]["resumable"], true);
    let (out, _) = run(
        d,
        &[
            "-p",
            "--json",
            "--resume",
            &id,
            "--max-cost-usd",
            "0.02",
            "next",
        ],
        vec![complete(vec![text("done")])],
    )
    .await;
    let r = rows(&out);
    let end = r.last().unwrap();
    assert_eq!(end["run_usage"]["cost_usd"], 0.01);
    assert!(end["session_usage"]["cost_usd"].is_null());
}
#[tokio::test]
async fn resumed_request_reports_the_live_turn_with_unknown_prior_spending() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let mut first = complete(vec![text("ok")]);
    first["usage"]["cost_usd"] = Value::Null;
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (p, mut socket) = child_on(&server, d, &[], |_| {}).await;
    let body = first.to_string();
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    let out = p.wait_with_output().await.unwrap();
    let id = rows(&out)[0]["session_id"].as_str().unwrap().to_owned();
    let (mut p, mut socket) =
        child_on(&server, d, &["--resume", &id, "--heartbeat", "1"], |_| {}).await;
    let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
    let beat = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let event: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if event["type"] == "heartbeat" {
                break event;
            }
        }
    })
    .await
    .unwrap();
    let status = rows(&local(d, &["sessions", "status", &id, "--json"]));
    assert_eq!(beat["turns"], 2);
    assert_eq!(status[0]["turns"], beat["turns"]);
    reply(&mut socket, vec![text("done")]).await;
    assert!(p.wait().await.unwrap().success());
}
#[tokio::test]
async fn bounded_log_preserves_terminal_record_and_prunes_only_old_logs() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let answer = "large ".repeat(190_000);
    let (out, _) = run(
        d,
        &[
            "-p",
            "--json",
            "--record-events",
            "--event-log-max-mb",
            "1",
            "go",
        ],
        vec![complete(vec![text(&answer)])],
    )
    .await;
    assert!(out.status.success());
    let r = rows(&out);
    let end = r.last().unwrap();
    assert_eq!(end["summary"], answer);
    assert_eq!(end["event_log_truncated"], true);
    let id = end["session_id"].as_str().unwrap();
    let run_id = end["run_id"].as_str().unwrap();
    let session = Path::new(end["session_path"].as_str().unwrap());
    let log = session.join(format!("events-{run_id}.jsonl"));
    assert!(log.metadata().unwrap().len() <= 1024 * 1024);
    let replay = rows(&local(
        d,
        &["sessions", "events", id, "--run-id", run_id, "--json"],
    ));
    assert!(replay.iter().any(|v| v["type"] == "event_log_truncated"));
    let last = replay.last().unwrap();
    assert_eq!(last["seq"], end["seq"]);
    assert_eq!(last["status"], "done");
    assert_eq!(last["event_log_truncated"], true);
    let other = session.join("events-keep.jsonl");
    fs::write(&other, "keep").unwrap();
    for path in [&log, &other] {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(172800))
            .unwrap();
    }
    let (out, _) = run(
        d,
        &[
            "-p",
            "--json",
            "--record-events",
            "--event-retention-days",
            "1",
            "--resume",
            id,
            "again",
        ],
        vec![complete(vec![text("ok")])],
    )
    .await;
    assert!(out.status.success());
    assert!(!log.exists() && other.exists());
}
#[tokio::test]
async fn preflight_and_replay_report_local_file_errors() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (out, _) = run(d, &["-p", "--json", "go"], vec![complete(vec![text("ok")])]).await;
    let r = rows(&out);
    let id = r[0]["session_id"].as_str().unwrap();
    let session = Path::new(r[0]["session_path"].as_str().unwrap());
    let run_id = r[0]["run_id"].as_str().unwrap();
    let replay = || {
        rows(&local(
            d,
            &["sessions", "events", id, "--run-id", run_id, "--json"],
        ))
    };
    assert_eq!(replay()[0]["error_code"], "EVENT_LOG_NOT_FOUND");
    fs::write(session.join(format!("events-{run_id}.jsonl")), "broken\n").unwrap();
    assert_eq!(replay()[0]["error_code"], "EVENT_LOG_CORRUPTED");
    let check = || async {
        let (out, _) = run(d, &["sessions", "check", id, "--json"], vec![]).await;
        rows(&out)
    };
    assert_eq!(check().await[0]["resumable"], true);
    let (out, _) = run(
        d,
        &["sessions", "check", id, "--json", "--max-cost-usd", "0"],
        vec![],
    )
    .await;
    assert_eq!(rows(&out)[0]["reason"], "INVALID_BUDGET");
    let pending = session.join("pending.json");
    fs::write(&pending, "{\"items\":[").unwrap();
    assert_eq!(check().await[0]["reason"], "SESSION_CORRUPTED");
    assert_eq!(fs::read_to_string(&pending).unwrap(), "{\"items\":[");
    let (out, _) = run(d, &["-p", "--json", "--resume", id, "go"], vec![]).await;
    assert_eq!(rows(&out)[0]["error_code"], "SESSION_CORRUPTED");
}
#[tokio::test]
async fn replay_allows_partial_tail_but_rejects_unmarked_gaps_and_wrong_ids() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    let (out, _) = run(
        d,
        &["-p", "--json", "--record-events", "go"],
        vec![complete(vec![text("done")])],
    )
    .await;
    let r = rows(&out);
    let first = &r[0];
    let id = first["session_id"].as_str().unwrap();
    let run = first["run_id"].as_str().unwrap();
    let path =
        Path::new(first["session_path"].as_str().unwrap()).join(format!("events-{run}.jsonl"));
    let replay = || local(d, &["sessions", "events", id, "--run-id", run, "--json"]);
    fs::write(&path, format!("{first}\n{{")).unwrap();
    let out = replay();
    assert!(out.status.success());
    assert_eq!(rows(&out), r[..1]);
    for (field, bad) in [
        ("seq", json!(1)),
        ("seq", json!(3)),
        ("run_id", json!("wrong")),
        ("session_id", json!("wrong")),
    ] {
        let mut next = r[1].clone();
        next[field] = bad;
        fs::write(&path, format!("{first}\n{next}\n")).unwrap();
        let out = replay();
        assert!(!out.status.success(), "{field}");
        assert_eq!(
            rows(&out).last().unwrap()["error_code"],
            "EVENT_LOG_CORRUPTED"
        );
    }
}
#[tokio::test]
async fn invalid_batches_never_change_session_files() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    let (out, _) = run(
        d,
        &["-p", "--json", "task"],
        vec![complete(vec![text("ok")])],
    )
    .await;
    let r = rows(&out);
    let id = r[0]["session_id"].as_str().unwrap();
    let session = Path::new(r[0]["session_path"].as_str().unwrap());
    let files = [
        "history.jsonl",
        "transcript.json",
        "last_good.json",
        "session.json",
    ];
    let snapshot = || files.map(|f| fs::read(session.join(f)).unwrap());
    let before = snapshot();
    let output = json!({"type":"function_call_output","call_id":"c1","output":"ok"});
    for extra in [
        vec![Value::Null],
        vec![json!({"type":"other"})],
        vec![json!({"type":"function_call_output","call_id":"c1"})],
        vec![json!({"type":"function_call_output","call_id":"other","output":"ok"})],
        vec![output.clone(), output],
    ] {
        let mut items = vec![call("c1", "true")];
        items.extend(extra);
        let pending = json!({"items":items,"running":null}).to_string();
        fs::write(session.join("pending.json"), &pending).unwrap();
        let (check, _) = run(d, &["sessions", "check", id, "--json"], vec![]).await;
        assert_eq!(rows(&check)[0]["reason"], "SESSION_CORRUPTED");
        let (out, _) = run(d, &["-p", "--json", "--resume", id, "next"], vec![]).await;
        assert_eq!(rows(&out)[0]["error_code"], "SESSION_CORRUPTED");
        assert_eq!(snapshot(), before);
        assert_eq!(
            fs::read_to_string(session.join("pending.json")).unwrap(),
            pending
        );
    }
    fs::write(session.join("session.json"), "{").unwrap();
    for action in ["status", "show", "check"] {
        let out = rows(&local(d, &["sessions", action, id, "--json"]));
        assert_eq!(
            out[0][if action == "check" {
                "reason"
            } else {
                "error_code"
            }],
            "SESSION_CORRUPTED"
        );
    }
}
#[tokio::test]
async fn interrupted_image_batch_restores_one_image_after_all_results() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    image::RgbImage::new(2, 2).save(d.join("shot.png")).unwrap();
    fs::write(d.join("policy"), r#"{"tools":{"view_image":"allow"}}"#).unwrap();
    let (out, _) = run(
        d,
        &["-p", "--json", "--policy", "policy", "go"],
        vec![complete(vec![
            native("img", "view_image", json!({"path":"shot.png"})),
            call("blocked", "true"),
        ])],
    )
    .await;
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("base64"));
    let (out, requests) = run(d, &["-p", "-c", "again"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success(), "{out:?}");
    let input = requests[0]["input"].as_array().unwrap();
    let images: Vec<_> = input
        .iter()
        .enumerate()
        .filter(|(_, v)| v["content"][1]["type"] == "input_image")
        .collect();
    assert_eq!(images.len(), 1);
    assert_eq!(input[images[0].0 - 1]["call_id"], "blocked");
}
#[tokio::test]
async fn post_turn_does_not_replace_the_failure_phase() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(
        d.join(".novi/config.json"),
        r#"{"hooks":{"post_turn":"cat > end"}}"#,
    )
    .unwrap();
    let (out, _) = run(
        d,
        &["-p", "--json", "task"],
        vec![complete(vec![call("deny", "true")])],
    )
    .await;
    assert!(d.join("end").exists());
    let r = rows(&out);
    let end = r.last().unwrap();
    assert_eq!(end["phase"], "running_tool");
    assert_eq!(end["error_code"], "TOOL_DENIED");
}
#[tokio::test]
async fn skipped_batch_calls_are_counted() {
    let dir = tempdir().unwrap();
    let (out, _) = run(
        dir.path(),
        &["-p", "--json", "go"],
        vec![complete(vec![
            call("a", "true"),
            call("b", "true"),
            call("c", "true"),
        ])],
    )
    .await;
    let r = rows(&out);
    let s = &r.last().unwrap()["tool_summary"];
    assert_eq!(s["requested"], 3);
    assert_eq!(s["skipped"], 2);
    assert_eq!(s["denied"], 1);
}
#[tokio::test]
async fn stream_completion_reconciles_prefix_and_replacement() {
    for (prefix, final_text) in [("part", "partial answer"), ("wrong", "correct")] {
        let dir = tempdir().unwrap();
        let sse = [
            json!({"type":"response.output_text.delta","delta":prefix}),
            json!({"type":"response.completed","response":complete(vec![text(final_text)])}),
        ]
        .into_iter()
        .map(|v| format!("data: {v}\n\n"))
        .collect::<String>();
        let (out, _) = run(dir.path(), &["-p", "--json", "go"], vec![json!(sse)]).await;
        let mut shown = String::new();
        for event in rows(&out).iter().filter(|e| e["type"] == "text") {
            if event["replace"] == true {
                shown.clear();
            }
            shown += event["delta"].as_str().unwrap();
        }
        assert_eq!(shown, final_text);
    }
}
#[tokio::test]
async fn arguments_are_activity_without_publishing_fragments() {
    let dir = tempdir().unwrap();
    let (p, mut socket) = child(dir.path(), &["--idle-timeout", "1"]).await;
    socket
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    for _ in 0..6 {
        let event = json!({"type":"response.function_call_arguments.delta","delta":"private-fragment","item_id":"fc1","output_index":0});
        if socket
            .write_all(format!("data: {event}\n\n").as_bytes())
            .await
            .is_err()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(230)).await;
    }
    let end = json!({"type":"response.completed","response":complete(vec![text("done")])});
    let _ = socket
        .write_all(format!("data: {end}\n\n").as_bytes())
        .await;
    drop(socket);
    let out = p.wait_with_output().await.unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("private-fragment"));
}
#[tokio::test]
async fn forced_exit_and_lost_reader_can_be_reconciled() {
    for hard in [false, true] {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let (mut p, mut socket) = child(d, &["--record-events"]).await;
        let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
        let first: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let id = first["session_id"].as_str().unwrap();
        let run = first["run_id"].as_str().unwrap();
        drop(lines);
        if hard {
            p.kill().await.unwrap();
        } else {
            let body = complete(vec![text("ok")]).to_string();
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            assert!(
                !tokio::time::timeout(Duration::from_secs(4), p.wait())
                    .await
                    .unwrap()
                    .unwrap()
                    .success()
            );
            let replay = local(d, &["sessions", "events", id, "--run-id", run]);
            let events = rows(&replay);
            let end = events.last().unwrap();
            assert_eq!(end["type"], "result");
            assert_eq!(end["error_code"], "OUTPUT_DISCONNECTED");
        }
        let status = rows(&local(d, &["sessions", "status", id, "--json"]));
        assert_eq!(status[0]["running"], false);
        assert_eq!(status[0]["stale"], hard);
    }
}
#[cfg(unix)]
#[tokio::test]
async fn term_cleans_up_and_status_does_not_take_lock() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (mut p, mut socket) = child(d, &[]).await;
    let body = complete(vec![call(
        "t",
        "echo $$ > child.pid; echo live; exec sleep 5",
    )])
    .to_string();
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    let mut stdout = BufReader::new(p.stdout.take().unwrap()).lines();
    let mut events = vec![];
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(line) = stdout.next_line().await.unwrap() {
            let event: Value = serde_json::from_str(&line).unwrap();
            events.push(event.clone());
            if event["type"] == "tool_output" {
                break;
            }
        }
    })
    .await
    .unwrap();
    let id = events[0]["session_id"].as_str().unwrap();
    let status = local(d, &["sessions", "status", id, "--json"]);
    assert_eq!(rows(&status)[0]["running"], true);
    assert_eq!(rows(&status)[0]["tool_calls"], 1);
    let check = local(d, &["sessions", "check", id, "--json"]);
    assert_eq!(rows(&check)[0]["reason"], "SESSION_BUSY");
    let pid = Pid::from_raw(
        fs::read_to_string(d.join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
    );
    kill(Pid::from_raw(p.id().unwrap() as i32), Signal::SIGTERM).unwrap();
    let status = p.wait().await.unwrap();
    assert!(!status.success());
    assert!(kill(pid, None).is_err());
    while let Some(line) = stdout.next_line().await.unwrap() {
        events.push(serde_json::from_str(&line).unwrap());
    }
    assert_eq!(events.last().unwrap()["status"], "interrupted");
    assert_eq!(events[events.len() - 2]["status"], "unknown");
}
#[tokio::test]
async fn hook_states_and_late_pause_are_visible() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(
        d.join(".novi/config.json"),
        json!({"hooks":{
            "on_session_start":"cat > start; while [ ! -f proceed ]; do sleep 0.05; done",
            "post_turn":"cat > finish; while [ ! -f exit-hook ]; do sleep 0.05; done"
        }})
        .to_string(),
    )
    .unwrap();
    let (mut p, mut socket) = child_with_start(d, &["--control", "--heartbeat", "1"], |d| {
        let meta = rows(&local(d, &["sessions", "--json"]));
        let id = meta[0][0]["session_id"].as_str().unwrap();
        let status = rows(&local(d, &["sessions", "status", id, "--json"]));
        fs::write(d.join("proceed"), "").unwrap();
        assert_eq!(status[0]["state"], "starting_hooks");
        assert_eq!(status[0]["running"], true);
    })
    .await;
    reply(&mut socket, vec![text("done")]).await;
    let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            let event: Value = serde_json::from_str(&line).unwrap();
            if event["type"] == "heartbeat" && d.join("finish").exists() {
                let status = rows(&local(
                    d,
                    &[
                        "sessions",
                        "status",
                        event["session_id"].as_str().unwrap(),
                        "--json",
                    ],
                ));
                assert_eq!(status[0]["state"], "finishing_hooks");
                assert_eq!(event["state"], status[0]["state"]);
                p.stdin
                    .as_mut()
                    .unwrap()
                    .write_all(b"{\"type\":\"pause\",\"command_id\":\"cmd1\"}\n")
                    .await
                    .unwrap();
            }
            if event["type"] == "control_ack" {
                assert_eq!(event["command_id"], "cmd1");
                assert_eq!(event["status"], "rejected");
                assert_eq!(event["reason"], "RUN_FINISHING");
                fs::write(d.join("exit-hook"), "").unwrap();
                return;
            }
        }
        panic!("missing rejection");
    })
    .await
    .unwrap();
    assert!(p.wait().await.unwrap().success());
}
#[tokio::test]
async fn controls_pause_before_side_effects_and_cancel() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (mut p, mut socket) = child(d, &["--control"]).await;
    let mut stdin = p.stdin.take().unwrap();
    let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
    let body = complete(vec![call("t", "touch marker; echo ready; exec sleep 8")]).to_string();
    tokio::time::timeout(Duration::from_secs(5),async{
        stdin.write_all(b"{\"type\":\"pause\"}\n").await.unwrap();
        let mut saw_pause=false;let mut saw_resume=false;
        while let Some(line)=lines.next_line().await.unwrap(){
            let event:Value=serde_json::from_str(&line).unwrap();
            match event["type"].as_str().unwrap(){
                "control_ack" if event["action"]=="pause" && event["status"]=="accepted"=>socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap(),
                "paused"=>{saw_pause=true;assert!(!d.join("marker").exists());stdin.write_all(b"{\"type\":\"resume\"}\n").await.unwrap();},
                "resumed"=>saw_resume=true,
                "tool_output"=>{assert!(saw_pause&&saw_resume&&d.join("marker").exists());stdin.write_all(b"{\"type\":\"cancel\"}\n").await.unwrap();},
                "result"=>{assert_eq!(event["error_code"],"INTERRUPTED");assert_eq!(event["tool_summary"]["unknown"],1);break;},
                _=>()
            }
        }
        assert_eq!(p.wait().await.unwrap().code(),Some(130));
    }).await.unwrap();
}
#[tokio::test]
async fn control_rejections_do_not_end_the_task_or_lose_pending_commands() {
    let tmp = tempdir().unwrap();
    let (mut p, _socket) = child(tmp.path(), &["--control"]).await;
    let mut stdin = p.stdin.take().unwrap();
    let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
    let mut input = vec![
        json!({"type":"resume"}),
        json!({"type":"status","command_id":""}),
        json!({"type":"pause","command_id":"p"}),
        json!({"type":"pause","command_id":"p2"}),
        json!({"type":"resume"}),
    ];
    for i in 0..33 {
        input.push(json!({"type":"append","command_id":format!("a{i}"),"text":"more"}));
    }
    input.push(json!({"type":"append","text":"again","command_id":"a1"}));
    input.push(json!({"type":"cancel"}));
    for command in input {
        stdin
            .write_all(format!("{command}\n").as_bytes())
            .await
            .unwrap();
    }
    let mut events = vec![];
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            events.push(serde_json::from_str::<Value>(&line).unwrap());
        }
    })
    .await
    .unwrap();
    assert_eq!(p.wait().await.unwrap().code(), Some(130));
    for reason in [
        "NOT_PAUSED",
        "INVALID_COMMAND_ID",
        "ALREADY_PAUSED",
        "SUPERSEDED",
        "DUPLICATE_COMMAND_ID",
        "QUEUE_FULL",
    ] {
        assert!(events.iter().any(|e| e["reason"] == reason), "{reason}");
    }
    for state in ["accepted", "expired"] {
        assert_eq!(
            events
                .iter()
                .filter(|e| e["action"] == "append" && e["status"] == state)
                .count(),
            32
        );
    }
}
#[tokio::test]
async fn pause_eof_cancels_without_executing_a_tool() {
    let tmp = tempdir().unwrap();
    let (mut p, mut socket) = child(tmp.path(), &["--control"]).await;
    let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
    p.stdin
        .as_mut()
        .unwrap()
        .write_all(b"{\"type\":\"pause\"}\n")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            let e: Value = serde_json::from_str(&line).unwrap();
            if e["status"] == "accepted" {
                reply(&mut socket, vec![call("x", "touch marker")]).await;
            }
            if e["type"] == "paused" {
                drop(p.stdin.take());
            }
        }
        assert_eq!(p.wait().await.unwrap().code(), Some(130));
    })
    .await
    .unwrap();
    assert!(!tmp.path().join("marker").exists());
}
#[tokio::test]
async fn append_committed_before_cancel_during_compaction_is_not_expired() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(
        d.join(".novi/config.json"),
        json!({"compaction":{"enabled":true,"threshold_tokens":1000,"keep_recent_tokens":0}})
            .to_string(),
    )
    .unwrap();
    fs::write(d.join("start"), "").unwrap();
    let (mut p, mut socket) = child(d, &["--control"]).await;
    let mut stdin = p.stdin.take().unwrap();
    let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
    tokio::time::timeout(Duration::from_secs(6), async {
        stdin
            .write_all(b"{\"type\":\"append\",\"text\":\"store-once\",\"command_id\":\"a1\"}\n")
            .await
            .unwrap();
        let mut acks = vec![];
        let mut compacting = false;
        while let Some(line) = lines.next_line().await.unwrap() {
            let e: Value = serde_json::from_str(&line).unwrap();
            if e["command_id"] == "a1" {
                acks.push(e["status"].clone());
                if e["status"] == "accepted" {
                    reply(&mut socket, vec![text(&"first ".repeat(3000))]).await;
                }
            }
            if e["type"] == "compaction_start" {
                compacting = true;
                stdin.write_all(b"{\"type\":\"cancel\"}\n").await.unwrap();
            }
        }
        assert!(compacting);
        assert_eq!(p.wait().await.unwrap().code(), Some(130));
        assert_eq!(acks, ["accepted", "applied"]);
    })
    .await
    .unwrap();
    let transcript = fs::read_to_string(common::transcript_path(d)).unwrap();
    assert_eq!(transcript.matches("store-once").count(), 1);
}
#[tokio::test]
async fn append_reaches_next_request_and_shares_turn_limit() {
    for max in [1, 2] {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let (mut p, mut socket) = child(d, &["--control", "--max-turns", &max.to_string()]).await;
        let mut stdin = p.stdin.take().unwrap();
        let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
        tokio::time::timeout(Duration::from_secs(4),async{
            stdin.write_all(b"{\"type\":\"append\",\"text\":\"next prompt\"}\n").await.unwrap();
            while let Some(line)=lines.next_line().await.unwrap(){if line.contains("\"action\":\"append\""){break;}}
            let body=complete(vec![text("first")]).to_string();
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            if max==2 {
                let req=common::read_request(&mut socket,None).await;
                assert!(req["input"].to_string().contains("next prompt"));
                let body=complete(vec![text("second")]).to_string();
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
            let mut last=Value::Null;
            let mut ack=Value::Null;
            while let Some(line)=lines.next_line().await.unwrap(){last=serde_json::from_str(&line).unwrap();if last["type"]=="control_ack" && last["action"]=="append" {ack=last.clone();}}
            assert_eq!(ack["status"],if max==1{"expired"}else{"applied"});
            if max==1{assert_eq!(last["error_code"],"MAX_TURNS");}else{assert_eq!(last["summary"],"second");}
            assert_eq!(p.wait().await.unwrap().success(),max==2);
        }).await.unwrap();
    }
}
#[tokio::test]
async fn heartbeats_do_not_extend_deadlines() {
    for (flag, code) in [
        ("--idle-timeout", "IDLE_TIMEOUT"),
        ("--max-runtime", "MAX_RUNTIME"),
    ] {
        let dir = tempdir().unwrap();
        let (p, _socket) = child(dir.path(), &[flag, "2", "--heartbeat", "1"]).await;
        let out = tokio::time::timeout(Duration::from_secs(4), p.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        let r = rows(&out);
        assert!(
            r.iter()
                .any(|e| e["type"] == "heartbeat" && e["state"] == "waiting_model")
        );
        assert_eq!(r.last().unwrap()["error_code"], code);
    }
}
