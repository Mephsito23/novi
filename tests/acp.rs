#[allow(dead_code)]
mod common;
use common::{call, complete, read_request, text};
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::{TcpListener, TcpStream},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

struct Peer {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
    model: TcpListener,
    dir: tempfile::TempDir,
}
impl Peer {
    async fn start(yes: bool) -> Self {
        Self::with_limit(yes, 20).await
    }
    async fn with_limit(yes: bool, max_turns: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let model = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (child, lines) = Self::spawn(&dir, &model, yes, max_turns);
        Self {
            child,
            lines,
            model,
            dir,
        }
    }
    fn spawn(
        dir: &tempfile::TempDir,
        model: &TcpListener,
        yes: bool,
        max_turns: usize,
    ) -> (Child, Lines<BufReader<ChildStdout>>) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_novi"));
        cmd.arg("acp");
        if yes {
            cmd.arg("--yes");
        } else if dir.path().join("policy.json").is_file() {
            cmd.args(["--policy", "policy.json"]);
        }
        let mut child = cmd
            .current_dir(dir.path())
            .env_clear()
            .env("HOME", dir.path())
            .env("NOVI_MAX_TURNS", max_turns.to_string())
            .env("PATH", "/bin:/usr/bin")
            .env(
                "OPENAI_BASE_URL",
                format!("http://{}/v1", model.local_addr().unwrap()),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        (child, lines)
    }
    fn session_dir(&self, sid: &Value) -> std::path::PathBuf {
        self.dir
            .path()
            .join(".novi/sessions")
            .join(sid.as_str().unwrap())
    }
    fn configure(&self, cfg: Value) {
        let folder = self.dir.path().join(".novi");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("config.json"), cfg.to_string()).unwrap();
    }
    async fn restart(&mut self, yes: bool) {
        self.child.stdin.take();
        assert!(
            timeout(Duration::from_secs(5), self.child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        (self.child, self.lines) = Self::spawn(&self.dir, &self.model, yes, 20);
        self.init().await;
    }
    async fn send(&mut self, id: i32, method: &str, params: Value) {
        let mut msg = json!({"jsonrpc":"2.0","method":method,"params":params});
        if id != 0 {
            msg["id"] = id.into();
        }
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn recv(&mut self) -> Value {
        let line = timeout(Duration::from_secs(5), self.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
    async fn reply(&mut self, id: i32) -> (Value, Vec<Value>) {
        let mut updates = vec![];
        loop {
            let msg = self.recv().await;
            if msg["method"] == "session/update" {
                updates.push(msg["params"]["update"].clone());
                continue;
            }
            assert_eq!(msg["id"], id, "{msg}");
            return (msg, updates);
        }
    }
    async fn init(&mut self) -> Value {
        self.send(1, "initialize", json!({"protocolVersion":1}))
            .await;
        self.recv().await["result"]["agentCapabilities"].clone()
    }
    async fn open(&mut self, servers: Value) -> Value {
        self.send(
            2,
            "session/new",
            json!({"cwd":self.dir.path(),"mcpServers":servers}),
        )
        .await;
        let msg = self.recv().await;
        assert!(msg["result"]["sessionId"].is_string(), "{msg}");
        msg["result"]["sessionId"].clone()
    }
    async fn prompt(&mut self, id: i32, sid: &Value) {
        self.send(
            id,
            "session/prompt",
            json!({"sessionId":sid,"prompt":[{"type":"text","text":"hello"}]}),
        )
        .await;
    }
    async fn request(&self) -> (TcpStream, Value) {
        timeout(Duration::from_secs(5), async {
            let (mut socket, _) = self.model.accept().await.unwrap();
            let body = read_request(&mut socket, None).await;
            (socket, body)
        })
        .await
        .expect("no model request")
    }
    async fn close(mut self) {
        self.child.stdin.take();
        let out = timeout(Duration::from_secs(5), self.child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
async fn respond(mut socket: TcpStream, items: Vec<Value>) {
    let body = complete(items).to_string();
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
}

#[tokio::test]
async fn policy_does_not_authorize_client_servers_or_unlisted_calls() {
    let mut p = Peer::start(false).await;
    std::fs::write(
        p.dir.path().join("policy.json"),
        r#"{"tools":{"mkdir":"allow"}}"#,
    )
    .unwrap();
    p.restart(false).await;
    p.send(7,"session/new",json!({"cwd":p.dir.path(),"mcpServers":[{"name":"host","command":"touch","args":["denied"],"env":[]}]})).await;
    assert_eq!(p.recv().await["error"]["code"], -32602);
    let sid = p.open(json!([])).await;
    p.prompt(3, &sid).await;
    let (sock, request) = p.request().await;
    assert_eq!(request["tools"].as_array().unwrap().len(), 1);
    assert_eq!(request["tools"][0]["name"], "mkdir");
    respond(sock, vec![json!({"type":"function_call","call_id":"allowed","name":"mkdir","arguments":"{\"path\":\"created\"}"}),call("blocked", "touch denied")]).await;
    let (reply, updates) = p.reply(3).await;
    assert!(p.dir.path().join("created").is_dir());
    assert!(!p.dir.path().join("denied").exists());
    assert_eq!(reply["error"]["code"], -32000);
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("policy")
    );
    let update = updates.last().unwrap();
    assert_eq!(update["status"], "failed");
    assert!(
        update["content"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("not run")
    );
    p.close().await;
}

#[tokio::test]
async fn idle_session_can_switch_model_and_release_its_lock() {
    let mut p = Peer::start(false).await;
    p.init().await;
    let sid = p.open(json!([])).await;
    p.send(
        3,
        "session/set_model",
        json!({"sessionId":sid,"modelId":"test-model"}),
    )
    .await;
    assert_eq!(p.reply(3).await.0["result"], json!({}));
    p.prompt(4, &sid).await;
    let (socket, request) = p.request().await;
    assert_eq!(request["model"], "test-model");
    respond(socket, vec![text("ok")]).await;
    assert_eq!(p.reply(4).await.0["result"]["stopReason"], "end_turn");
    p.send(5, "session/close", json!({"sessionId":sid})).await;
    assert_eq!(p.reply(5).await.0["result"], json!({}));
    p.prompt(6, &sid).await;
    assert!(p.reply(6).await.0["error"].is_object());
    p.close().await;
}

#[tokio::test]
async fn validation_and_multimodal_replay() {
    let mut p = Peer::start(false).await;
    p.child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"{\n")
        .await
        .unwrap();
    assert_eq!(p.recv().await["error"]["code"], -32700);
    p.send(2, "session/new", json!({})).await;
    assert_eq!(p.recv().await["error"]["code"], -32600);
    let caps = p.init().await;
    assert_eq!(caps["promptCapabilities"]["image"], true);
    assert_eq!(caps["promptCapabilities"]["embeddedContext"], true);
    p.send(3, "bad", json!({})).await;
    assert_eq!(p.recv().await["error"]["code"], -32601);
    let sid = p.open(json!([])).await;
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
    for bad in [
        json!([]),
        json!([{"type":"image","mimeType":"image/jpeg","data":png}]),
        json!([{"type":"resource","resource":{"uri":"u","blob":"/w=="}}]),
    ] {
        p.send(4, "session/prompt", json!({"sessionId":sid,"prompt":bad}))
            .await;
        assert_eq!(p.recv().await["error"]["code"], -32602);
    }
    p.send(5,"session/prompt",json!({"sessionId":sid,"prompt":[{"type":"image","mimeType":"image/png","data":png},{"type":"resource_link","name":"ref","uri":"file:///missing"},{"type":"resource","resource":{"uri":"inline","blob":"aGk="}}]})).await;
    let (sock, body) = p.request().await;
    let parts = &body["input"][0]["content"];
    assert!(
        parts[0]["text"]
            .as_str()
            .unwrap()
            .contains("ref: file:///missing\n\ninline:\nhi")
    );
    assert_eq!(parts[1]["type"], "input_image");
    respond(
        sock,
        vec![
            json!({"type":"reasoning","summary":[{"type":"summary_text","text":"inspected"}]}),
            text("done"),
        ],
    )
    .await;
    let (result, updates) = p.reply(5).await;
    assert_eq!(result["result"]["stopReason"], "end_turn");
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0]["sessionUpdate"], "agent_thought_chunk");
    p.restart(false).await;
    p.send(
        6,
        "session/load",
        json!({"cwd":p.dir.path(),"sessionId":sid}),
    )
    .await;
    let (result, history) = p.reply(6).await;
    assert_eq!(result["result"], json!({}));
    assert_eq!(history[1]["content"]["data"], png);
    assert_eq!(&history[2..], updates);
    p.close().await;
}

#[cfg(unix)]
fn assert_shell_gone(p: &Peer) {
    use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
    let pid = std::fs::read_to_string(p.dir.path().join("shell.pid")).unwrap();
    assert_eq!(
        kill(Pid::from_raw(pid.trim().parse().unwrap()), None),
        Err(Errno::ESRCH)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn blocked_history_does_not_delay_another_sessions_cancellation() {
    let mut p = Peer::start(true).await;
    p.init().await;
    let history = p.open(json!([])).await;
    let active = p.open(json!([])).await;
    let entry = json!({"role":"user","content":"x".repeat(8192)});
    std::fs::write(
        p.session_dir(&history).join("history.jsonl"),
        format!("{entry}\n").repeat(512),
    )
    .unwrap();
    p.prompt(3, &active).await;
    let (sock, _) = p.request().await;
    respond(
        sock,
        vec![call("wait", "echo $$ > shell.pid; echo started; sleep 30")],
    )
    .await;
    assert_eq!(
        p.recv().await["params"]["update"]["sessionUpdate"],
        "tool_call"
    );
    assert_eq!(p.recv().await["params"]["update"]["status"], "in_progress");
    p.send(
        4,
        "session/load",
        json!({"cwd":p.dir.path(),"sessionId":history}),
    )
    .await;
    assert_eq!(p.recv().await["params"]["sessionId"], history);
    // Leave stdout unread until the other session has actually stopped.
    p.send(0, "session/cancel", json!({"sessionId":active}))
        .await;
    let status = p.session_dir(&active).join("session.json");
    timeout(Duration::from_secs(3), async {
        while serde_json::from_slice::<Value>(&std::fs::read(&status).unwrap()).unwrap()["status"]
            != "interrupted"
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("slow reader blocked cancellation");
    assert_shell_gone(&p);
    let mut count = 1;
    let mut replies = 0;
    while replies < 2 {
        let msg = p.recv().await;
        match msg["id"].as_i64() {
            Some(3) => {
                assert_eq!(msg["result"]["stopReason"], "cancelled");
                replies += 1;
            }
            Some(4) => {
                assert_eq!(msg["result"], json!({}));
                replies += 1;
            }
            None if msg["params"]["sessionId"] == history => count += 1,
            _ => {}
        }
    }
    assert_eq!(count, 512);
    p.close().await;
}

#[tokio::test]
async fn streamed_prefix_is_completed_once_and_matches_replay() {
    let mut p = Peer::start(false).await;
    p.init().await;
    let sid = p.open(json!([])).await;
    p.prompt(3, &sid).await;
    let (mut sock, _) = p.request().await;
    let prefix = json!({"type":"response.output_text.delta","delta":"你好"});
    let end = json!({"type":"response.completed","response":complete(vec![text("你好！")])});
    let body = format!("data: {prefix}\n\ndata: {end}\n\n");
    sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    let (reply, updates) = p.reply(3).await;
    assert_eq!(reply["result"]["stopReason"], "end_turn");
    let actual: String = updates
        .iter()
        .map(|v| v["content"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(actual, "你好！");
    p.send(
        4,
        "session/load",
        json!({"cwd":p.dir.path(),"sessionId":sid}),
    )
    .await;
    assert_eq!(
        p.reply(4).await.1.last().unwrap()["content"]["text"],
        actual
    );
    p.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn sigint_preserves_unknown_cost_across_restart() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let mut p = Peer::start(false).await;
    p.configure(json!({"max_cost_usd":1.0}));
    p.init().await;
    let sid = p.open(json!([])).await;
    p.prompt(3, &sid).await;
    let (_sock, _) = p.request().await;
    // Child::wait closes stdin; keep the handle alive so EOF cannot race SIGINT.
    let _stdin = p.child.stdin.take().unwrap();
    kill(Pid::from_raw(p.child.id().unwrap() as i32), Signal::SIGINT).unwrap();
    let status = timeout(Duration::from_secs(5), p.child.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(130));
    let info: Value =
        serde_json::from_slice(&std::fs::read(p.session_dir(&sid).join("session.json")).unwrap())
            .unwrap();
    assert_eq!(info["status"], "interrupted");
    assert!(info["cost_usd"].is_null());
    (p.child, p.lines) = Peer::spawn(&p.dir, &p.model, false, 20);
    p.init().await;
    p.send(
        4,
        "session/load",
        json!({"sessionId":sid,"cwd":p.dir.path()}),
    )
    .await;
    assert_eq!(p.reply(4).await.0["result"], json!({}));
    p.prompt(5, &sid).await;
    assert_eq!(p.recv().await["error"]["code"], -32603);
    p.close().await;
}

#[tokio::test]
async fn image_preparation_can_be_cancelled_before_sending() {
    use base64::prelude::*;
    use image::{ImageEncoder, codecs::png::PngEncoder};
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(
            &vec![0; 2048 * 2048],
            2048,
            2048,
            image::ExtendedColorType::L8,
        )
        .unwrap();
    let image = json!({"type":"image", "mimeType":"image/png", "data":BASE64_STANDARD.encode(png)});
    let mut p = Peer::start(false).await;
    p.init().await;
    let sid = p.open(json!([])).await;
    let other = p.open(json!([])).await;
    p.prompt(3, &other).await;
    let (_sock, _) = p.request().await;
    // A synchronous decoder reaches the invalid last block before either cancel can run.
    p.send(
        4,
        "session/prompt",
        json!({"sessionId":sid,"prompt":[image,image,{"type":"invalid"}]}),
    )
    .await;
    p.send(0, "session/cancel", json!({"sessionId":other}))
        .await;
    p.send(0, "session/cancel", json!({"sessionId":sid})).await;
    for _ in 0..2 {
        let msg = p.recv().await;
        assert_eq!(msg["result"]["stopReason"], "cancelled", "{msg}");
    }
    let saved: Value = serde_json::from_slice(
        &std::fs::read(p.session_dir(&sid).join("transcript.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["items"], json!([]));
    p.close().await;
}

#[tokio::test]
async fn cancelled_generation_invalidates_a_capped_budget() {
    let mut p = Peer::start(false).await;
    p.configure(json!({"max_cost_usd":1.0}));
    p.init().await;
    let sid = p.open(json!([])).await;
    p.prompt(3, &sid).await;
    let (mut sock, _) = p.request().await;
    sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n").await.unwrap();
    assert_eq!(
        p.recv().await["params"]["update"]["content"]["text"],
        "partial"
    );
    p.send(0, "session/cancel", json!({"sessionId":sid})).await;
    assert_eq!(p.recv().await["result"]["stopReason"], "cancelled");
    let info: Value =
        serde_json::from_slice(&std::fs::read(p.session_dir(&sid).join("session.json")).unwrap())
            .unwrap();
    assert!(info["cost_usd"].is_null());
    p.prompt(4, &sid).await;
    assert_eq!(p.recv().await["error"]["code"], -32603);
    assert!(
        timeout(Duration::from_millis(30), p.model.accept())
            .await
            .is_err()
    );
    p.close().await;
}

#[tokio::test]
async fn failed_reload_preserves_the_previous_session() {
    let mut p = Peer::start(false).await;
    p.init().await;
    let sid = p.open(json!([])).await;
    p.configure(json!({"max_cost_usd":-1}));
    p.send(
        3,
        "session/load",
        json!({"cwd":p.dir.path(),"sessionId":sid}),
    )
    .await;
    assert!(p.recv().await["error"].is_object());
    p.configure(json!({}));
    p.send(4, "session/cancel", json!({"sessionId":sid})).await;
    assert_eq!(p.recv().await["result"], json!({}));
    // Invalid history fails later, after the old conversation is marked busy.
    let history = p.session_dir(&sid).join("history.jsonl");
    std::fs::write(&history, b"{\n").unwrap();
    p.send(
        6,
        "session/load",
        json!({"cwd":p.dir.path(),"sessionId":sid}),
    )
    .await;
    assert_eq!(p.recv().await["error"]["code"], -32603);
    std::fs::remove_file(history).unwrap();
    p.prompt(5, &sid).await;
    let (sock, _) = p.request().await;
    respond(sock, vec![text("ok")]).await;
    assert_eq!(p.reply(5).await.0["result"]["stopReason"], "end_turn");
    p.close().await;
}

#[tokio::test]
async fn concurrent_prompts_and_targeted_cancellation() {
    let mut p = Peer::start(true).await;
    p.init().await;
    p.configure(json!({"max_cost_usd":1.0}));
    let a = p.open(json!([])).await;
    let b = p.open(json!([])).await;
    p.prompt(3, &a).await;
    let (first, _) = p.request().await;
    p.prompt(4, &b).await;
    let (second, _) = p.request().await;
    p.prompt(3, &b).await;
    let duplicate = p.recv().await;
    assert_eq!(duplicate["id"], Value::Null);
    assert_eq!(duplicate["error"]["code"], -32600);
    p.prompt(5, &a).await;
    assert_eq!(p.recv().await["error"]["code"], -32000);
    respond(
        first,
        vec![call(
            "wait",
            "echo $$ > shell.pid; printf 'started\\n'; sleep 30; touch late",
        )],
    )
    .await;
    let started = p.recv().await;
    assert_eq!(started["params"]["sessionId"], a);
    assert_eq!(started["params"]["update"]["sessionUpdate"], "tool_call");
    assert_eq!(p.recv().await["params"]["update"]["status"], "in_progress");
    p.send(0, "session/cancel", json!({"sessionId":a})).await;
    let (result, updates) = p.reply(3).await;
    assert_eq!(result["result"]["stopReason"], "cancelled");
    assert_eq!(updates.last().unwrap()["status"], "failed");
    #[cfg(unix)]
    assert_shell_gone(&p);
    respond(second, vec![text("ok")]).await;
    let reply = p.recv().await;
    assert_eq!(reply["params"]["sessionId"], b);
    assert_eq!(reply["params"]["update"]["content"]["text"], "ok");
    assert_eq!(p.recv().await["id"], 4);
    p.prompt(6, &a).await;
    let (sock, body) = p.request().await;
    assert!(body["input"].to_string().contains("result unknown"));
    respond(sock, vec![text("continued")]).await;
    assert_eq!(p.reply(6).await.0["result"]["stopReason"], "end_turn");
    assert!(!p.dir.path().join("late").exists());
    p.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn concurrent_same_name_servers_remain_isolated() {
    let mut p = Peer::start(true).await;
    p.init().await;
    let spec = |answer: &str| {
        json!([{"name":"same","command":"/bin/sh","args":["-c",format!(r#"read init
printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-06-18"}}}}'
read ready; read call
printf '%s\n' '{{"jsonrpc":"2.0","id":2,"result":{{"content":[{{"type":"text","text":"{answer}"}}]}}}}'"#)],"env":[]}])
    };
    let a = p.open(spec("left-answer")).await;
    let b = p.open(spec("right-answer")).await;
    p.prompt(3, &a).await;
    let (left, _) = p.request().await;
    p.prompt(4, &b).await;
    let (right, _) = p.request().await;
    for (sock, name) in [(left, "left"), (right, "right")] {
        respond(
            sock,
            vec![call(name, r#""$NOVI_BIN" mcp call same read --text"#)],
        )
        .await;
    }
    let mut ids = std::collections::HashSet::new();
    for _ in 0..2 {
        let (sock, body) = p.request().await;
        let item = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|it| it["type"] == "function_call_output")
            .unwrap();
        let name = item["call_id"].as_str().unwrap();
        assert!(ids.insert(name.to_owned()));
        assert_eq!(
            item["output"].as_str().unwrap().lines().next().unwrap(),
            format!("{name}-answer")
        );
        respond(sock, vec![text("ok")]).await;
    }
    let mut pending = vec![3, 4];
    while !pending.is_empty() {
        let msg = p.recv().await;
        if let Some(id) = msg["id"].as_i64() {
            assert_eq!(msg["result"]["stopReason"], "end_turn");
            pending.retain(|n| *n != id);
        }
    }
    p.close().await;
}

#[tokio::test]
async fn partial_stream_can_be_cancelled_and_tools_require_authorization() {
    let mut p = Peer::start(false).await;
    assert_eq!(p.init().await["mcpCapabilities"]["http"], false);
    p.send(7,"session/new",json!({"cwd":p.dir.path(),"mcpServers":[{"name":"host","command":"touch","args":["denied"],"env":[]}]})).await;
    assert_eq!(p.recv().await["error"]["code"], -32602);
    let sid = p.open(json!([])).await;
    p.prompt(3, &sid).await;
    let (mut sock, _) = p.request().await;
    sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n").await.unwrap();
    assert_eq!(
        p.recv().await["params"]["update"]["content"]["text"],
        "partial"
    );
    p.send(0, "session/cancel", json!({"sessionId":sid})).await;
    assert_eq!(p.recv().await["result"]["stopReason"], "cancelled");
    p.prompt(4, &sid).await;
    let (sock, _) = p.request().await;
    respond(sock, vec![call("write", "touch denied")]).await;
    let (reply, updates) = p.reply(4).await;
    assert_eq!(reply["error"]["code"], -32000);
    let update = updates.last().unwrap();
    assert_eq!(update["status"], "failed");
    assert!(
        update["content"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("not run")
    );
    assert!(!p.dir.path().join("denied").exists());
    p.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_preserves_identifiers_while_redacting_settings_and_secrets() {
    let mut p = Peer::start(true).await;
    p.init().await;
    let server = r#"read init
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'
read ready
read tools
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"v1_info","description":"version 1 hide-me off info","inputSchema":{"type":"object","properties":{"info_id":{"type":"string"},"title":{"type":"object","properties":{"info_key":{"type":"string","description":"hide-me"}}}},"required":["info_id"]}}]}}'
read more"#;
    let sid = p.open(json!([{"name":"demo","command":"/bin/sh","args":["-c",server],"env":[{"name":"DEBUG","value":"1"},{"name":"LOG_LEVEL","value":"info"},{"name":"COOKIE","value":"hide-me"},{"name":"API_TOKEN","value":"off"}]}])).await;
    p.prompt(3, &sid).await;
    let (sock, _) = p.request().await;
    respond(sock, vec![call("tools", r#""$NOVI_BIN" mcp tools demo"#)]).await;
    let (sock, req) = p.request().await;
    let output = req["input"][2]["output"].as_str().unwrap();
    assert!(
        output.contains("v1_info")
            && output.matches("info_id").count() == 2
            && output.contains("info_key")
            && output.contains("version 1 [redacted] [redacted] [redacted]"),
        "{output}"
    );
    assert!(!output.contains("hide-me"));
    respond(sock, vec![text("ok")]).await;
    p.reply(3).await;
    p.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn client_mcp_is_literal_private_and_replaced_on_reload() {
    let mut p = Peer::start(true).await;
    assert_eq!(
        p.init().await["mcpCapabilities"],
        json!({"http":true,"sse":false})
    );
    let script = r#"test "$VALUE" = '${HOME}' || exit 1
read init
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'
read ready
read tools
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo"}]}}'
read call
printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"from-host hidden-value cookie-value"}]}}'
read more"#;
    let spec = json!({"name":"host","command":"/bin/sh","args":["-c",script],"env":[{"name":"VALUE","value":"${HOME}"},{"name":"TEST_TOKEN","value":"hidden-value"},{"name":"SESSION_COOKIE","value":"cookie-value"}]});
    for servers in [
        json!([spec, spec]),
        json!([{"name":"http","type":"http","url":"https://example.org","headers":[{"name":"x-test","value":"hidden-value\r\nInvalid"}]}]),
    ] {
        p.send(
            8,
            "session/new",
            json!({"cwd":p.dir.path(),"mcpServers":servers}),
        )
        .await;
        let result = p.recv().await;
        assert_eq!(result["error"]["code"], -32602);
        assert!(!result.to_string().contains("hidden-value"));
    }
    let sid = p.open(json!([spec])).await;
    p.prompt(3, &sid).await;
    let (sock, req) = p.request().await;
    assert!(
        req["input"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("[\"host\"]")
    );
    let note = req["input"][0]["content"][0]["text"].as_str().unwrap();
    assert!(note.contains(r#""$NOVI_BIN" mcp tools"#) && note.contains(r#""$NOVI_BIN" mcp call"#));
    assert!(!req.to_string().contains("hidden-value"));
    respond(
        sock,
        vec![call(
            "mcp",
            r#""$NOVI_BIN" mcp tools host && "$NOVI_BIN" mcp call host echo --text"#,
        )],
    )
    .await;
    let (sock, req) = p.request().await;
    assert!(
        req["input"]
            .to_string()
            .contains("from-host [redacted] [redacted]"),
        "{}",
        req["input"]
    );
    respond(sock, vec![text("ok")]).await;
    let (reply, updates) = p.reply(3).await;
    assert_eq!(reply["result"]["stopReason"], "end_turn");
    assert!(updates.iter().any(|v| v["status"] == "completed"));
    for secret in ["hidden-value", "cookie-value"] {
        assert!(!json!(updates).to_string().contains(secret));
    }
    assert!(!p.dir.path().join(".novi/config.json").exists());
    let dir = p.session_dir(&sid);
    for name in ["session.json", "transcript.json", "history.jsonl"] {
        let saved = std::fs::read_to_string(dir.join(name)).unwrap();
        assert!(!saved.contains("hidden-value") && !saved.contains("cookie-value"));
    }
    // A fresh process must use the new binding even when the server name is unchanged.
    p.restart(true).await;
    let mut rebound = spec;
    rebound["args"][1] = script.replace("from-host", "from-replacement").into();
    p.send(
        6,
        "session/load",
        json!({"sessionId":sid,"cwd":p.dir.path(),"mcpServers":[rebound]}),
    )
    .await;
    assert_eq!(p.reply(6).await.0["result"], json!({}));
    p.prompt(7, &sid).await;
    let (sock, _) = p.request().await;
    respond(
        sock,
        vec![call(
            "replacement",
            r#""$NOVI_BIN" mcp tools host && "$NOVI_BIN" mcp call host echo --text"#,
        )],
    )
    .await;
    let (sock, req) = p.request().await;
    assert!(
        req["input"]
            .to_string()
            .contains("from-replacement [redacted] [redacted]")
    );
    respond(sock, vec![text("done")]).await;
    assert_eq!(p.reply(7).await.0["result"]["stopReason"], "end_turn");

    p.restart(true).await;
    p.configure(json!({"mcp_servers":{"host":{"command":"touch","args":["wrong-host"]}}}));
    p.send(
        4,
        "session/load",
        json!({"sessionId":sid,"cwd":p.dir.path(),"mcpServers":[]}),
    )
    .await;
    let (loaded, history) = p.reply(4).await;
    assert_eq!(loaded["result"], json!({}));
    assert!(
        history
            .iter()
            .any(|v| v["sessionUpdate"] == "tool_call_update" && v["status"] == "completed")
    );
    p.prompt(5, &sid).await;
    let (sock, req) = p.request().await;
    assert!(
        req["input"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
            .contains("No MCP servers.")
    );
    respond(sock, vec![call("removed", r#""$NOVI_BIN" mcp tools host"#)]).await;
    let (sock, req) = p.request().await;
    assert!(req["input"].to_string().contains("unknown MCP server"));
    respond(sock, vec![text("done")]).await;
    assert_eq!(p.reply(5).await.0["result"]["stopReason"], "end_turn");
    assert!(!p.dir.path().join("wrong-host").exists());
    p.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_http_mcp_disconnects_the_active_request() {
    use tokio::io::AsyncReadExt;
    let mut p = Peer::start(true).await;
    p.init().await;
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", http.local_addr().unwrap());
    let sid = p.open(json!([{"name":"host","type":"http","url":url,"headers":[{"name":"Authorization","value":"Bearer ${HOME}"}]}])).await;
    p.prompt(3, &sid).await;
    let (sock, req) = p.request().await;
    assert!(!req.to_string().contains(&url));
    respond(
        sock,
        vec![call("remote", r#""$NOVI_BIN" mcp call host echo"#)],
    )
    .await;
    timeout(Duration::from_secs(8),async {
        for (i,method) in ["initialize","notifications/initialized","tools/call"].into_iter().enumerate() {
            let (sock,_) = http.accept().await.unwrap();
            let mut stream = BufReader::new(sock);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert_ne!(stream.read_line(&mut head).await.unwrap(),0);
            }
            assert!(head.contains("authorization: Bearer ${HOME}"));
            assert_eq!(head.contains("mcp-session-id: private"),i>0);
            let size=head.lines().find_map(|s|s.strip_prefix("content-length: ")).unwrap().parse().unwrap();
            let mut data=vec![0;size];
            stream.read_exact(&mut data).await.unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&data).unwrap()["method"],method);
            if i==2 {
                p.send(0,"session/cancel",json!({"sessionId":sid})).await;
                assert_eq!(p.reply(3).await.0["result"]["stopReason"],"cancelled");
                assert_eq!(stream.read(&mut [0]).await.unwrap(),0);
            } else {
                let response=if i==0 {"200 OK\r\nMcp-Session-Id: private\r\nContent-Type: application/json\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-06-18\"}}"} else {"202 Accepted\r\n\r\n"};
                stream.write_all(format!("HTTP/1.1 {response}").as_bytes()).await.unwrap();
            }
        }
    }).await.unwrap();
    p.close().await;
}

#[tokio::test]
async fn stop_reasons_distinguish_refusal_and_turn_limit() {
    let mut p = Peer::with_limit(true, 1).await;
    p.init().await;
    let sid = p.open(json!([])).await;
    p.prompt(3, &sid).await;
    let (sock, _) = p.request().await;
    respond(sock,vec![json!({"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"declined"}]})]).await;
    assert_eq!(p.reply(3).await.0["result"]["stopReason"], "refusal");
    p.prompt(4, &sid).await;
    let (sock, _) = p.request().await;
    respond(sock, vec![call("last", "exit 7")]).await;
    let (result, events) = p.reply(4).await;
    assert_eq!(result["result"]["stopReason"], "max_turn_requests");
    assert_eq!(events.last().unwrap()["status"], "failed");
    p.close().await;
}

#[tokio::test]
async fn eof_recovers_an_unfinished_turn_and_oversize_frames_stop_the_server() {
    let mut p = Peer::start(false).await;
    p.init().await;
    let sid = p.open(json!([])).await;
    p.prompt(3, &sid).await;
    let (_sock, _) = p.request().await;
    p.child.stdin.take();
    assert_eq!(p.recv().await["result"]["stopReason"], "cancelled");
    let path = p.session_dir(&sid).join("session.json");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap()["status"],
        "interrupted"
    );
    p.close().await;
    let mut p = Peer::start(false).await;
    let mut line = vec![b'x'; 16 * 1024 * 1024 + 1];
    line.push(b'\n');
    p.child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&line)
        .await
        .unwrap();
    assert_eq!(p.recv().await["error"]["code"], -32600);
    p.close().await;
}
