#[allow(dead_code)]
mod common;
use common::{complete, run_with};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::Duration,
};
use tempfile::{TempDir, tempdir};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::{TcpListener, TcpStream},
    process::{Child, ChildStdout},
};

fn goal(id: &str, status: &str, summary: &str) -> Value {
    complete(vec![
        json!({"type":"function_call","call_id":id,"name":"goal","arguments":json!({"status":status,"summary":summary}).to_string()}),
    ])
}
fn cli(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", home)
        .current_dir(home.join("project"))
        .arg("goal")
        .args(args)
        .output()
        .unwrap()
}
fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
async fn saved(status: &str) -> (TempDir, PathBuf) {
    let home = tempdir().unwrap();
    let d = home.path();
    fs::create_dir(d.join("project")).unwrap();
    run_with(
        d,
        &["goal", "work"],
        vec![goal("a", status, "private unit-secret")],
        |c| {
            c.current_dir(d.join("project"));
        },
    )
    .await;
    let path = fs::read_dir(d.join(".novi/goals"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.join("state.json").exists())
        .unwrap();
    (home, path)
}
#[tokio::test]
async fn summary_is_redacted_in_history_and_resume() {
    let (home, path) = saved("blocked").await;
    let d = home.path();
    let s = read(&path.join("state.json"));
    for file in ["history.jsonl", "last_good.json", "transcript.json"] {
        let data = fs::read_to_string(common::transcript_path(d).with_file_name(file)).unwrap();
        assert!(!data.contains("unit-secret"), "unredacted {file}");
    }
    let (o, r) = run_with(
        d,
        &["goal", "resume", s["id"].as_str().unwrap()],
        vec![goal("b", "completed", "ok")],
        |c| {
            c.current_dir(d.join("project"));
        },
    )
    .await;
    assert!(o.status.success() && !r[0].to_string().contains("unit-secret"));
}
#[tokio::test]
async fn missing_constraints_are_not_null() {
    let (home, path) = saved("blocked").await;
    let file = path.join("state.json");
    let s = read(&file);
    for key in ["policy", "check_digest", "max_cost_usd"] {
        let mut damaged = s.clone();
        damaged.as_object_mut().unwrap().remove(key);
        fs::write(&file, damaged.to_string()).unwrap();
        let id = s["id"].as_str().unwrap();
        assert!(
            !cli(home.path(), &["status", id, "--json"]).status.success(),
            "accepted missing {key}"
        );
        let (o, _) = run_with(home.path(), &["goal", "resume", id], vec![], |c| {
            c.current_dir(home.path().join("project"));
        })
        .await;
        assert!(!o.status.success());
        assert_eq!(read(&file), damaged);
    }
}
#[tokio::test]
async fn remove_archives_both_records() {
    let (home, path) = saved("completed").await;
    let d = home.path();
    let s = read(&path.join("state.json"));
    let id = s["id"].as_str().unwrap();
    let sid = s["session_id"].as_str().unwrap();
    assert!(!cli(d, &["rm", id]).status.success());
    assert!(path.exists());
    let out = cli(d, &["rm", id, "--yes", "--json"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"status":"trashed","id":id,"session_id":sid})
    );
    assert!(!path.exists() && !d.join(".novi/sessions").join(sid).exists());
    let trash = d.join(".novi/trash").join(sid);
    assert!(trash.join("transcript.json").exists() && trash.join(id).join("state.json").exists());
    let local = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_novi"))
            .env_clear()
            .env("HOME", d)
            .current_dir(d.join("project"))
            .args(args)
            .output()
            .unwrap()
    };
    let restore = || local(&["sessions", "restore", sid]);
    let gc_lists_session = || {
        let o = local(&["gc", "--days", "0", "--dry-run"]);
        assert!(o.status.success(), "{o:?}");
        String::from_utf8_lossy(&o.stdout).contains(&format!("trash/{sid}"))
    };
    assert!(gc_lists_session());
    assert!(restore().status.success());
    assert_eq!(read(&path.join("state.json")), s);
    // Emulate a hard exit after moving the session, before moving the goal.
    fs::rename(d.join(".novi/sessions").join(sid), &trash).unwrap();
    assert!(!gc_lists_session());
    assert!(cli(d, &["rm", id, "--yes"]).status.success());
    assert!(restore().status.success());
    assert_eq!(read(&path.join("state.json")), s);
}
struct Live {
    home: TempDir,
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
    server: TcpListener,
    id: String,
}
impl Live {
    async fn launch(extra: &[&str]) -> Self {
        Self::start(extra, "openai-responses").await
    }
    async fn start(extra: &[&str], provider: &str) -> Self {
        let home = tempdir().unwrap();
        let d = home.path();
        fs::create_dir(d.join("project")).unwrap();
        fs::create_dir(d.join(".novi")).unwrap();
        fs::write(
            d.join(".novi/config.json"),
            json!({"provider":provider}).to_string(),
        )
        .unwrap();
        let server = common::listener();
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"))
            .env_clear()
            .env("HOME", d)
            .env("PATH", "/bin:/usr/bin")
            .env("OPENAI_API_KEY", "unit-secret")
            .env("NOVI_MODEL", "test-model")
            .env(
                "OPENAI_BASE_URL",
                format!("http://{}/v1", server.local_addr().unwrap()),
            )
            .current_dir(d.join("project"))
            .args(["goal", "work", "--json", "--control"])
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut run = Self {
            home,
            child,
            lines,
            server,
            id: String::new(),
        };
        run.id = run.event("session").await["goal_id"]
            .as_str()
            .unwrap()
            .into();
        run
    }
    fn dir(&self) -> PathBuf {
        self.home.path().join(".novi/goals").join(&self.id)
    }
    async fn request(&self) -> TcpStream {
        self.receive("responses").await.0
    }
    async fn receive(&self, endpoint: &str) -> (TcpStream, Value) {
        let (mut s, _) = tokio::time::timeout(Duration::from_secs(3), self.server.accept())
            .await
            .unwrap()
            .unwrap();
        let req = common::read_request_at(&mut s, Some("Bearer unit-secret"), endpoint).await;
        (s, req)
    }
    async fn send(&mut self, line: &str) {
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn event(&mut self, kind: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let line = self
                    .lines
                    .next_line()
                    .await
                    .unwrap()
                    .expect("unexpected EOF");
                let event: Value = serde_json::from_str(&line).unwrap();
                if event["type"] == kind {
                    return event;
                }
            }
        })
        .await
        .unwrap()
    }
    async fn pause(&mut self) {
        let mut socket = self.request().await;
        self.send(r#"{"type":"pause","command_id":"p"}"#).await;
        self.event("control_ack").await;
        reply(&mut socket, "200 OK", goal("a", "completed", "stale")).await;
        self.event("paused").await;
    }
}
async fn reply(socket: &mut TcpStream, status: &str, body: Value) {
    let body = body.to_string();
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nRetry-After: 5\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    socket.write_all(header.as_bytes()).await.unwrap();
    socket.write_all(body.as_bytes()).await.unwrap();
}
#[tokio::test]
async fn malformed_frame_only_rejects_the_command() {
    let mut run = Live::launch(&[]).await;
    let mut socket = run.request().await;
    for line in ["{", r#"{"command_id":"missing"}"#] {
        run.send(line).await;
        assert_eq!(run.event("control_ack").await["status"], "rejected");
    }
    run.child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"\xff\n")
        .await
        .unwrap();
    assert_eq!(run.event("control_ack").await["status"], "rejected");
    run.send(&format!(
        "{}{}",
        "x".repeat(262145),
        r#"{"type":"cancel","command_id":"bad"}"#
    ))
    .await;
    assert_eq!(run.event("control_ack").await["status"], "rejected");
    run.send(r#"{"type":"status"}"#).await;
    assert_eq!(run.event("control_ack").await["action"], "status");
    reply(&mut socket, "200 OK", goal("a", "completed", "ok")).await;
    assert_eq!(run.event("result").await["goal_status"], "completed");
    assert!(run.child.wait().await.unwrap().success());
}
#[tokio::test]
async fn paused_hard_exit_charges_reserved_time() {
    let mut run = Live::launch(&[]).await;
    run.pause().await;
    assert!(
        !cli(run.home.path(), &["rm", &run.id, "--yes"])
            .status
            .success()
    );
    let reserved = read(&run.dir().join("runtime.json"));
    run.child.kill().await.unwrap();
    let out = cli(run.home.path(), &["status", &run.id, "--json"]);
    let s: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(s["elapsed"], reserved);
    let (o, _) = run_with(
        run.home.path(),
        &["goal", "resume", &run.id, "--max-runtime", "4"],
        vec![],
        |c| {
            c.current_dir(run.home.path().join("project"));
        },
    )
    .await;
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("raise total --max-runtime"),
        "{o:?}"
    );
}
#[tokio::test]
async fn stale_resume_expires_after_restart() {
    let mut run = Live::launch(&[]).await;
    run.pause().await;
    run.child.kill().await.unwrap();
    let file = run.dir().join("commands.json");
    let mut queue = read(&file);
    // Crash with a resume for p still in the inbox. A new pause takes priority.
    queue.as_array_mut().unwrap().extend([
        json!({"type":"resume","command_id":"r","pause_id":"p"}),
        json!({"type":"pause","command_id":"p2"}),
    ]);
    fs::write(&file, queue.to_string()).unwrap();
    let d = run.home.path();
    let (o, _) = run_with(
        d,
        &["goal", "resume", &run.id, "--json", "--control"],
        vec![],
        |c| {
            c.current_dir(d.join("project"));
        },
    )
    .await;
    assert!(!o.status.success());
    let state = read(&run.dir().join("state.json"));
    assert_eq!(state["receipts"]["r"]["status"], "expired");
    assert_eq!(state["reason"], "pause");
}
#[tokio::test]
async fn pending_pause_preempts_provider_retry() {
    let mut run = Live::start(&["--max-turns", "2"], "openai-chat").await;
    let (mut first, _) = run.receive("chat/completions").await;
    assert!(cli(run.home.path(), &["pause", &run.id]).status.success());
    reply(
        &mut first,
        "400 Bad Request",
        json!({"error":{"message":"stream_options not supported"}}),
    )
    .await;
    run.event("paused").await;
    let state = read(&run.dir().join("state.json"));
    assert_eq!(state["requests"], 1);
    assert_eq!(state["cost_usd"], 0.0);
    run.child.kill().await.unwrap();
}
#[tokio::test]
async fn provider_retry_is_charged_before_hard_exit() {
    let mut run = Live::start(&["--max-turns", "2"], "openai-chat").await;
    let (mut first, req) = run.receive("chat/completions").await;
    assert!(req["stream_options"].is_object());
    reply(
        &mut first,
        "400 Bad Request",
        json!({"error":{"message":"unsupported parameter","param":"stream_options.include_usage"}}),
    )
    .await;
    let (_socket, req) = run.receive("chat/completions").await;
    assert!(req.get("stream_options").is_none());
    run.child.kill().await.unwrap();
    let out = cli(run.home.path(), &["status", &run.id, "--json"]);
    let state: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(state["requests"], 2);
    assert_eq!(state["needs_ack"], true);
    let d = run.home.path();
    let (o, _) = run_with(
        d,
        &["goal", "resume", &run.id, "--ack-interrupted"],
        vec![],
        |c| {
            c.current_dir(d.join("project"));
        },
    )
    .await;
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("raise total --max-turns"),
        "{o:?}"
    );
}
#[tokio::test]
async fn check_in_flight_requires_ack_and_is_not_replayed() {
    let check = "echo checked >> marker; sleep 2";
    let mut run = Live::launch(&["--check", check]).await;
    let mut socket = run.request().await;
    reply(&mut socket, "200 OK", goal("a", "completed", "claim")).await;
    run.event("goal_check_start").await;
    let d = run.home.path();
    let path = d.join("project/marker");
    tokio::time::timeout(Duration::from_secs(2), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    run.child.kill().await.unwrap();
    let config = |c: &mut tokio::process::Command| {
        c.current_dir(d.join("project"));
    };
    let (o, _) = run_with(
        d,
        &["goal", "resume", &run.id, "--check", check],
        vec![],
        config,
    )
    .await;
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("--ack-interrupted"),
        "{o:?}"
    );
    let (o, _) = run_with(
        d,
        &[
            "goal",
            "resume",
            &run.id,
            "--check",
            check,
            "--ack-interrupted",
        ],
        vec![goal("b", "blocked", "inspect")],
        config,
    )
    .await;
    assert!(!o.status.success());
    assert_eq!(fs::read_to_string(path).unwrap(), "checked\n");
}
#[tokio::test]
async fn pending_pause_skips_empty_reply_backoff() {
    let mut run = Live::launch(&["--max-turns", "3"]).await;
    let mut socket = run.request().await;
    reply(&mut socket, "200 OK", complete(vec![])).await;
    let retry = run.event("retry").await;
    assert_eq!(retry["attempt"], 1);
    let mut socket = run.request().await;
    run.send(r#"{"type":"pause","command_id":"p"}"#).await;
    assert_eq!(run.event("control_ack").await["status"], "queued");
    reply(&mut socket, "200 OK", complete(vec![])).await;
    loop {
        let line = tokio::time::timeout(Duration::from_secs(3), run.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let event: Value = serde_json::from_str(&line).unwrap();
        assert_ne!(event["type"], "retry");
        if event["type"] == "paused" {
            break;
        }
    }
    drop(run.child.stdin.take());
    run.event("result").await;
    assert!(!run.child.wait().await.unwrap().success());
    assert_eq!(retry["max_retries"], 2);
}

#[tokio::test]
async fn pause_preempts_retry_backoff() {
    let mut run = Live::launch(&[]).await;
    let mut socket = run.request().await;
    reply(
        &mut socket,
        "503 Unavailable",
        json!({"error":{"message":"busy"}}),
    )
    .await;
    run.event("retry").await;
    run.send(r#"{"type":"pause","command_id":"p"}"#).await;
    run.event("paused").await;
    assert_eq!(read(&run.dir().join("state.json"))["requests"], 1);
    run.send(r#"{"type":"resume","command_id":"r"}"#).await;
    run.event("resumed").await;
    let mut socket = run.request().await;
    reply(
        &mut socket,
        "503 Unavailable",
        json!({"error":{"message":"busy"}}),
    )
    .await;
    run.event("retry").await;
    assert!(
        cli(run.home.path(), &["steer", &run.id, "updated direction"])
            .status
            .success()
    );
    let (mut socket, req) = run.receive("responses").await;
    assert!(req["input"][0].to_string().contains("updated direction"));
    reply(&mut socket, "200 OK", goal("b", "completed", "done")).await;
    run.event("result").await;
    assert!(run.child.wait().await.unwrap().success());
    assert_eq!(read(&run.dir().join("state.json"))["requests"], 3);
}
#[tokio::test]
async fn full_inbox_still_accepts_emergency_controls() {
    let mut run = Live::launch(&[]).await;
    let mut socket = run.request().await;
    let cmds: Vec<_> = (0..1024)
        .map(|n| json!({"type":"steer","command_id":n.to_string(),"text":"x"}))
        .collect();
    let tmp = run.dir().join("commands.tmp");
    fs::write(&tmp, json!(cmds).to_string()).unwrap();
    fs::rename(tmp, run.dir().join("commands.json")).unwrap();
    assert!(
        !cli(run.home.path(), &["steer", &run.id, "one more"])
            .status
            .success()
    );
    assert!(cli(run.home.path(), &["pause", &run.id]).status.success());
    reply(&mut socket, "200 OK", goal("a", "completed", "stale")).await;
    run.event("paused").await;
    assert!(
        cli(run.home.path(), &["resume", &run.id, "--command-id", "r"])
            .status
            .success()
    );
    run.event("resumed").await;
    let out = cli(run.home.path(), &["cancel", &run.id]);
    assert!(out.status.success(), "{out:?}");
    run.event("result").await;
    assert_eq!(run.child.wait().await.unwrap().code(), Some(130));
}
#[tokio::test]
async fn online_pause_settles_at_eof() {
    let mut run = Live::launch(&[]).await;
    run.pause().await;
    drop(run.child.stdin.take());
    run.event("result").await;
    assert!(!run.child.wait().await.unwrap().success());
    let state = read(&run.dir().join("state.json"));
    assert!(state["online_pause"].is_null());
    let out = cli(run.home.path(), &["status", &run.id, "--json"]);
    let snapshot: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(snapshot["elapsed"], state["elapsed"]);
    assert_eq!(snapshot["reason"], "pause");
}
#[tokio::test]
async fn pending_pause_cannot_be_queued_twice() {
    let mut run = Live::launch(&[]).await;
    let mut socket = run.request().await;
    for (id, want) in [("p1", true), ("p1", true), ("p2", false)] {
        let out = cli(run.home.path(), &["pause", &run.id, "--command-id", id]);
        assert_eq!(out.status.success(), want);
    }
    reply(&mut socket, "200 OK", goal("a", "completed", "stale")).await;
    run.event("paused").await;
    run.send(
        "{\"type\":\"resume\",\"command_id\":\"r1\"}\n{\"type\":\"resume\",\"command_id\":\"r2\"}",
    )
    .await;
    loop {
        let ack = run.event("control_ack").await;
        if ack["command_id"] == "r2" {
            assert_eq!(ack["status"], "rejected");
            break;
        }
    }
    let mut socket = run.request().await;
    assert!(
        cli(run.home.path(), &["pause", &run.id, "--command-id", "p3"])
            .status
            .success()
    );
    reply(&mut socket, "200 OK", goal("b", "completed", "stale")).await;
    run.event("paused").await;
    assert!(
        cli(run.home.path(), &["resume", &run.id, "--command-id", "r1"])
            .status
            .success()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(150), run.server.accept())
            .await
            .is_err()
    );
    run.child.kill().await.unwrap();
}
