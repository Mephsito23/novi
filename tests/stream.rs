mod common;

use common::{call, complete, run, text, transcript_path};
use serde_json::{Value, json};
use std::fs;
use tempfile::tempdir;

fn event(data: Value) -> String {
    format!("data: {data}\n\n")
}

fn done(index: usize, item: Value) -> String {
    event(json!({"type":"response.output_item.done","output_index":index,"item":item}))
}

#[tokio::test]
async fn stream_orders_items_and_executes_a_replayed_tool_only_once() {
    let dir = tempdir().unwrap();
    let tool = done(2, call("write", "echo once >> log"));
    let reasoning = json!({"type":"reasoning","encrypted_content":"opaque"});
    let first = format!(
        ": keepalive\r\n\r\nevent: response.output_text.delta\r\ndata: {{\r\ndata: \"delta\":\"检查\"}}\r\n\r\n{tool}{}{}{tool}{}",
        done(0, reasoning.clone()),
        done(1, text("检查")),
        event(json!({"type":"response.completed","response":complete(vec![])})),
    );
    let last = format!(
        "{}event: response.completed\ndata: {}",
        event(json!({"type":"response.output_text.delta","delta":"完成"})),
        json!({"response":complete(vec![text("完成")])})
    );
    let (out, requests) = run(
        dir.path(),
        &["--yes", "task"],
        vec![first.into(), last.into()],
    )
    .await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(requests.iter().all(|r| r["stream"] == true));
    assert_eq!(out.stdout, "完成\n".as_bytes());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.matches("检查").count(), 1);
    assert!(stderr.contains("total in 60 (cached 0) out 10 | $0.0200"));
    assert_eq!(
        fs::read_to_string(dir.path().join("log")).unwrap(),
        "once\n"
    );
    let input = &requests[1]["input"];
    assert_eq!(input[1], reasoning);
    assert_eq!(input[2], text("检查"));
    assert_eq!(input[3]["call_id"], "write");
    assert_eq!(input[4]["type"], "function_call_output");
    let saved: Value =
        serde_json::from_slice(&fs::read(transcript_path(dir.path())).unwrap()).unwrap();
    assert_eq!(saved["items"][6], text("完成"));
}

#[tokio::test]
async fn final_output_survives_partial_item_events() {
    let home = tempdir().unwrap();
    let reasoning = json!({"type":"reasoning","encrypted_content":"mock"});
    let body = [
        done(0, reasoning.clone()),
        event(json!({"type":"response.output_text.delta","delta":"first"})),
        event(json!({"type":"response.completed","response":complete(vec![reasoning,text("first answer")])})),
    ].concat();
    let (out, _) = common::run_with(home.path(), &["-p", "test"], vec![body.into()], |cmd| {
        cmd.env("NOVI_MAX_TURNS", "1");
    })
    .await;
    assert_eq!(out.stdout, b"first answer\n", "{out:?}");
    assert!(out.status.success());
}

#[tokio::test]
async fn final_message_supersedes_an_earlier_streamed_tool() {
    let home = tempdir().unwrap();
    let body = done(0, call("old", "touch forbidden"))
        + &event(json!({"type":"response.completed","response":complete(vec![text("final")])}));
    let (out, _) = run(home.path(), &["--yes", "test"], vec![body.into()]).await;
    assert!(out.status.success());
    assert_eq!(out.stdout, b"final\n");
    assert!(!home.path().join("forbidden").exists());
}

#[tokio::test]
async fn incomplete_stream_keeps_text_but_discards_commands() {
    let dir = tempdir().unwrap();
    let partial = format!(
        "{}{}{}",
        done(0, text("partial")),
        done(1, call("a", "touch forbidden")),
        event(json!({"type":"response.incomplete","response":{"status":"incomplete"}}))
    );
    let (out, req) = run(
        dir.path(),
        &["--yes", "task"],
        vec![partial.into(), complete(vec![text("ok")])],
    )
    .await;
    assert!(out.status.success());
    assert_eq!(out.stdout, b"ok\n");
    assert_eq!(req[1]["input"][1], text("partial"));
    assert!(!req[1]["input"].to_string().contains("forbidden"));
    assert!(!dir.path().join("forbidden").exists());
}

#[tokio::test]
async fn failed_or_cut_stream_never_commits_or_runs_pending_items() {
    for (end, reason) in [
        (String::new(), "stream ended"),
        ("data: [DONE]\n\n".into(), "stream ended"),
        ("data: {broken".into(), "invalid Responses stream event"),
        (
            "event: response.completed\ndata: []\n\n".into(),
            "invalid Responses stream event",
        ),
        (
            event(json!({"type":"error","message":"bad unit-secret"})),
            "bad [redacted]",
        ),
        (
            event(
                json!({"type":"response.failed","response":{"error":{"message":"denied unit-secret"}}}),
            ),
            "denied [redacted]",
        ),
    ] {
        let dir = tempdir().unwrap();
        let stream = format!(
            "{}{}{end}",
            event(json!({"type":"response.output_text.delta","delta":"unfinished"})),
            done(0, call("a", "touch forbidden"))
        );
        let (out, _) = run(dir.path(), &["--yes", "task"], vec![stream.into()]).await;
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && error.contains(reason), "{error}");
        assert_eq!(out.status.code(), Some(1));
        assert!(!error.contains("unit-secret"));
        assert!(out.stdout.is_empty());
        assert!(!dir.path().join("forbidden").exists());
        let path = transcript_path(dir.path());
        assert!(!path.with_file_name("pending.json").exists());
        let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved["items"].as_array().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn stream_can_be_disabled_in_config() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join(".novi")).unwrap();
    fs::write(dir.path().join(".novi/config.json"), r#"{"stream":false}"#).unwrap();
    let (out, req) = run(dir.path(), &["task"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success());
    assert_eq!(out.stdout, b"ok\n");
    assert_eq!(req[0]["stream"], false);
}

#[tokio::test]
async fn terminal_shows_text_before_completion_and_only_once() {
    use std::{io::Read, time::Duration};
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};

    let dir = tempdir().unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", dir.path())
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .current_dir(dir.path())
        .arg("task")
        .stdout(pty.slave.try_clone().unwrap())
        .stderr(pty.slave)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (signal, displayed) = tokio::sync::oneshot::channel();
    let reader = tokio::task::spawn_blocking(move || {
        let mut tty = fs::File::from(pty.master);
        let mut buf = [0; 256];
        let mut output = Vec::new();
        let mut signal = Some(signal);
        while let Ok(n) = tty.read(&mut buf) {
            if n == 0 {
                break;
            }
            output.extend_from_slice(&buf[..n]);
            if output.ends_with("你好".as_bytes())
                && let Some(tx) = signal.take()
            {
                tx.send(()).unwrap();
            }
        }
        String::from_utf8(output).unwrap()
    });
    let exchange = async {
        let (mut socket, _) = server.accept().await.unwrap();
        assert_eq!(
            common::read_request(&mut socket, None).await["stream"],
            true
        );
        // No Content-Type. Hold back the final event until we see the delta on the PTY.
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let prefix = format!(
            "{}{}",
            event(
                json!({"type":"response.function_call_arguments.delta","delta":"never display this"})
            ),
            event(json!({"type":"response.output_text.delta","delta":"你好"}))
        );
        for bytes in prefix.as_bytes().chunks(3) {
            socket.write_all(bytes).await.unwrap();
        }
        displayed.await.unwrap();
        let end =
            event(json!({"type":"response.completed","response":complete(vec![text("你好！")])}));
        socket.write_all(end.as_bytes()).await.unwrap();
        assert!(child.wait().await.unwrap().success());
        let output = reader.await.unwrap();
        assert!(output.contains("你好！"), "{output}");
        assert_eq!(output.matches("你好").count(), 1);
        assert!(!output.contains("never display this"));
    };
    tokio::time::timeout(Duration::from_secs(10), exchange)
        .await
        .expect("terminal did not stream");
}

#[tokio::test]
async fn replay_replaces_only_indexed_items_in_the_same_response() {
    let dir = tempdir().unwrap();
    let unindexed = |s| event(json!({"type":"response.output_item.done","item":text(s)}));
    let stream = [
        done(1, text("old")),
        unindexed("C"),
        done(0, text("A")),
        done(1, text("B")),
        unindexed("D"),
        event(json!({"type":"response.completed", "response":complete(vec![])})),
    ]
    .concat();
    let (out, _) = run(dir.path(), &["task"], vec![stream.into()]).await;
    assert!(out.status.success());
    assert_eq!(out.stdout, b"ABCD\n");
}

#[tokio::test]
async fn retry_explicit_busy_stream_only_before_output() {
    let failure = event(
        json!({"type":"response.failed","response":{"error":{"code":"rate_limit_exceeded","retry_after_ms":0}}}),
    );
    for (partial, allowed) in [(false, true), (true, false)] {
        let dir = tempdir().unwrap();
        let mut responses = vec![if partial {
            format!("{}{failure}", done(0, call("tool", "touch marker"))).into()
        } else {
            Value::String(failure.clone())
        }];
        if allowed {
            responses.push(complete(vec![text("ok")]));
        }
        let (out, requests) = run(dir.path(), &["--yes", "task"], responses).await;
        assert_eq!(out.status.success(), allowed, "{out:?}");
        if allowed {
            assert_eq!(requests[0], requests[1]);
        }
        assert!(!dir.path().join("marker").exists());
    }
}

#[tokio::test]
async fn idle_stream_honors_zero_retry_limit() {
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(
        d.join(".novi/config.json"),
        r#"{"stream_idle_timeout_ms":200,"stream_max_retries":0}"#,
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .arg("task")
        .env_clear()
        .env("HOME", d)
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .current_dir(d)
        .kill_on_drop(true)
        .output();
    let server = async {
        let (mut s, _) = listener.accept().await.unwrap();
        common::read_request(&mut s, None).await;
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"type\":\"ping\"}\n\n").await.unwrap();
        listener.accept().await.unwrap();
        panic!("stream replayed");
    };
    let out = tokio::select! {out=child=>out.unwrap(),_=server=>unreachable!(),_=tokio::time::sleep(std::time::Duration::from_secs(5))=>panic!("idle request stalled")};
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("idle timeout"),
        "{out:?}"
    );
}

#[tokio::test]
async fn disconnected_text_retries_only_the_current_model_step() {
    let dir = tempdir().unwrap();
    let cut = event(json!({"type":"response.output_text.delta","delta":"lost fragment"}));
    let (out, requests) = run(
        dir.path(),
        &["--yes", "task"],
        vec![
            complete(vec![call("once", "echo once >> marker")]),
            cut.into(),
            complete(vec![text("recovered")]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"recovered\n");
    assert_eq!(requests[1], requests[2]);
    assert_eq!(
        fs::read_to_string(dir.path().join("marker")).unwrap(),
        "once\n"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("retry 1/5"));
    let path = transcript_path(dir.path());
    for file in [&path, &path.with_file_name("history.jsonl")] {
        assert!(!fs::read_to_string(file).unwrap().contains("lost fragment"));
    }
}

#[tokio::test]
async fn premature_eof_uses_stream_budget_only() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join(".novi")).unwrap();
    fs::write(
        dir.path().join(".novi/config.json"),
        r#"{"stream_max_retries":1,"request_max_retries":0}"#,
    )
    .unwrap();
    let cut = event(json!({"type":"response.created","response":{"id":"r1"}}));
    let (out, requests) = run(dir.path(), &["task"], vec![cut.into(), ": ping\n\n".into()]).await;
    assert_eq!(requests[0], requests[1]);
    assert!(!out.status.success() && out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("retry 1/1") && err.contains("stream ended"),
        "{err}"
    );
}

#[tokio::test]
async fn interruption_stops_at_irreversible_output_tool_and_budget_boundaries() {
    let text = event(json!({"type":"response.output_text.delta","delta":"first fragment"}));
    let tool =
        event(json!({"type":"response.function_call_arguments.delta","delta":"touch forbidden"}));
    for (settings, args, stream, reason) in [
        (json!({}), vec!["--yes", "task"], tool, "not replayed"),
        (
            json!({}),
            vec!["-p", "--json", "task"],
            text.clone(),
            "after text was emitted",
        ),
        (
            json!({"max_cost_usd":1}),
            vec!["task"],
            text.clone(),
            "max_cost_usd",
        ),
        (
            json!({"retry_budget_s":0}),
            vec!["task"],
            text.clone(),
            "retry_budget_s",
        ),
    ] {
        let dir = tempdir().unwrap();
        fs::create_dir(dir.path().join(".novi")).unwrap();
        fs::write(dir.path().join(".novi/config.json"), settings.to_string()).unwrap();
        let (out, _) = run(dir.path(), &args, vec![stream.into()]).await;
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{out:?}"
        );
        if args.contains(&"--json") {
            let events = String::from_utf8(out.stdout).unwrap();
            assert_eq!(events.matches("first fragment").count(), 1);
            assert_eq!(
                serde_json::from_str::<Value>(events.lines().last().unwrap()).unwrap()["status"],
                "error"
            );
        } else {
            assert!(out.stdout.is_empty());
        }
        assert!(!dir.path().join("forbidden").exists());
        let path = transcript_path(dir.path());
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("first fragment")
        );
        let meta: Value =
            serde_json::from_slice(&fs::read(path.with_file_name("session.json")).unwrap())
                .unwrap();
        assert!(meta["cost_usd"].is_null());
    }
}

#[tokio::test]
async fn stream_recovers_from_idle_and_http_body_loss() {
    use std::time::Duration;
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(
        d.join(".novi/config.json"),
        r#"{"stream_idle_timeout_ms":350,"stream_max_retries":2,"request_max_retries":0}"#,
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .arg("task")
        .env_clear()
        .env("HOME", d)
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .current_dir(d)
        .kill_on_drop(true)
        .output();
    let server = async {
        let (mut first, _) = listener.accept().await.unwrap();
        let original = common::read_request(&mut first, None).await;
        first.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n: waiting\n\n").await.unwrap();
        let (mut second, _) = listener.accept().await.unwrap();
        assert_eq!(common::read_request(&mut second, None).await, original);
        second.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 500\r\n\r\ndata: {\"type\":\"response.created\"}\n\n").await.unwrap();
        drop(second);
        let (mut last, _) = listener.accept().await.unwrap();
        assert_eq!(common::read_request(&mut last, None).await, original);
        let reply =
            event(json!({"type":"response.completed","response":complete(vec![text("restored")])}));
        last.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{reply}").as_bytes()).await.unwrap();
    };
    let out = tokio::time::timeout(Duration::from_secs(6), async {
        tokio::join!(child, server).0.unwrap()
    })
    .await
    .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"restored\n");
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(
        log.contains("idle timeout") && log.contains("retry 2/2"),
        "{log}"
    );
}
