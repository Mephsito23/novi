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
