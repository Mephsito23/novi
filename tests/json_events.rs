mod common;
use common::{call, complete, run, text, transcript_path};
use serde_json::{Value, json};
use std::{fs, process::Output};
use tempfile::tempdir;

const ARGS: &[&str] = &["-p", "--json", "task"];
fn rows(out: &Output) -> Vec<Value> {
    let lines = std::str::from_utf8(&out.stdout).unwrap();
    assert!(lines.ends_with('\n'), "{out:?}");
    let events: Vec<Value> = lines
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.last().unwrap()["type"], "result");
    assert_eq!(events.iter().filter(|e| e["type"] == "result").count(), 1);
    events
}
fn one<'a>(events: &'a [Value], name: &str) -> &'a Value {
    let mut matches = events.iter().filter(|e| e["type"] == name);
    let event = matches
        .next()
        .unwrap_or_else(|| panic!("missing {name}: {events:?}"));
    assert!(matches.next().is_none(), "duplicate {name}");
    event
}
fn sse(events: Vec<Value>) -> Value {
    events
        .iter()
        .map(|v| format!("data: {v}\n\n"))
        .collect::<String>()
        .into()
}
#[tokio::test]
async fn session_stream_tool_and_resumed_usage() {
    let home = tempdir().unwrap();
    let d = home.path();
    let mut tool_call = call("c1", "printf unit-secret");
    tool_call["arguments"] =
        json!({"command":"printf unit-secret","description":"test unit-secret"})
            .to_string()
            .into();
    let first = sse(vec![
        json!({"type":"response.reasoning_summary_text.delta","delta":"阅读"}),
        json!({"type":"response.output_text.delta","delta":"开始\n"}),
        json!({"type":"response.completed","response":complete(vec![json!({"type":"reasoning","encrypted_content":"private-blob"}),text("开始\n"),tool_call])}),
    ]);
    let mut second = complete(vec![text("done")]);
    second["usage"]["input_tokens_details"] = json!({"cached_tokens":12,"cache_write_tokens":4});
    let (out, req) = run(d, &["-p", "--json", "--yes", "go"], vec![first, second]).await;
    assert!(out.status.success(), "{out:?}");
    let events = rows(&out);
    let start = &events[0];
    assert_eq!(start["type"], "session");
    assert_eq!(start["schema"], 1);
    assert_eq!(start["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(start["resumed"], false);
    assert_eq!(
        start["id"],
        transcript_path(d)
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert_eq!(start["path"], json!(transcript_path(d).parent().unwrap()));
    assert_eq!(req[0]["reasoning"]["summary"], "auto");
    assert_eq!(one(&events, "reasoning")["delta"], "阅读");
    let types: Vec<_> = events
        .iter()
        .map(|v| v["type"].as_str().unwrap())
        .filter(|t| *t != "usage")
        .collect();
    assert_eq!(
        types,
        [
            "session",
            "model_call",
            "reasoning",
            "text",
            "tool_start",
            "tool_end",
            "model_call",
            "text",
            "result"
        ]
    );
    let tool = one(&events, "tool_start");
    assert_eq!(tool["name"], "bash");
    assert_eq!(tool["args"]["command"], "printf [redacted]");
    assert_eq!(one(&events, "tool_end")["call_id"], tool["call_id"]);
    assert!(
        one(&events, "tool_end")["result"]
            .as_str()
            .unwrap()
            .contains("[redacted]")
    );
    let end = one(&events, "result");
    assert_eq!(end["session"], start["path"]);
    assert_eq!(end["model"], "test-model");
    assert_eq!(end["summary"], "done");
    assert_eq!(end["status"], "done");
    assert_eq!(
        end["usage"],
        json!({"model_calls":2,"tool_calls":1,"input_tokens":60,"cached_tokens":12,"cache_write_tokens":4,"output_tokens":10,"cost_usd":0.02})
    );
    assert!(!String::from_utf8_lossy(&out.stderr).contains("unit-secret"));
    let raw = String::from_utf8(out.stdout).unwrap();
    assert!(!raw.contains("unit-secret") && !raw.contains("private-blob"));
    let (out, _) = run(
        d,
        &["-c", "-p", "--json", "again"],
        vec![complete(vec![text("again")])],
    )
    .await;
    let more = rows(&out);
    assert_eq!(more[0]["resumed"], true);
    assert_eq!(one(&more, "result")["status"], "replied");
    assert_eq!(more[0]["id"], start["id"]);
    assert_eq!(one(&more, "model_call")["turn"], 3);
    assert_eq!(one(&more, "result")["usage"]["cache_write_tokens"], 4);
}
#[tokio::test]
async fn denied_tool_ends_before_failure_without_execution() {
    let home = tempdir().unwrap();
    let (out, _) = run(
        home.path(),
        ARGS,
        vec![complete(vec![call("deny", "touch forbidden")])],
    )
    .await;
    assert!(!out.status.success() && !home.path().join("forbidden").exists());
    let events = rows(&out);
    let tool = one(&events, "tool_end");
    assert_eq!(tool["call_id"], "deny");
    assert!(tool["result"].as_str().unwrap().contains("nothing was run"));
    let end = one(&events, "result");
    assert_eq!(end["status"], "error");
    assert_eq!(end["summary"], end["error"]);
    assert_eq!(end["usage"]["input_tokens"], 30);
    assert_eq!(end["usage"]["tool_calls"], 0);
    let (out, req) = run(
        home.path(),
        &["-p", "-c", "next"],
        vec![complete(vec![text("ok")])],
    )
    .await;
    assert!(out.status.success());
    let result = &req[0]["input"][2];
    assert_eq!(result["call_id"], "deny");
    assert!(
        result["output"].as_str().unwrap().contains("not run"),
        "{result}"
    );
    assert!(!home.path().join("forbidden").exists());
}
#[tokio::test]
async fn retries_and_context_edit_are_structured() {
    let home = tempdir().unwrap();
    let busy = sse(vec![
        json!({"type":"error","code":"server_error","message":"busy unit-secret","retry_after_ms":1}),
    ]);
    let edit = call(
        "edit",
        r#"printf '{"items":[]}' > "$NOVI_SESSION/transcript.json""#,
    );
    let (out, _) = run(
        home.path(),
        &["--yes", "-p", "--json", "go"],
        vec![
            busy,
            complete(vec![]),
            complete(vec![edit]),
            complete(vec![text("done")]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let events = rows(&out);
    let retries: Vec<_> = events.iter().filter(|e| e["type"] == "retry").collect();
    assert_eq!(retries.len(), 2);
    assert_eq!(retries[0]["layer"], "stream");
    assert_eq!(retries[0]["attempt"], 1);
    assert_eq!(retries[0]["wait_s"], 0.001);
    assert_eq!(retries[1]["layer"], "empty");
    assert!(
        !String::from_utf8(out.stdout)
            .unwrap()
            .contains("unit-secret")
    );
    let edit = one(&events, "context_edit");
    assert_eq!(edit["when"], "mid-turn");
    assert_eq!(edit["before"], 1);
    assert_eq!(edit["after"], 0);
    assert_eq!(edit["bytes_after"], 12);
    assert_eq!(edit["tokens_before"], 30);
}
#[tokio::test]
async fn reasoning_is_irreversible_and_opt_out_is_respected() {
    for off in [false, true] {
        let home = tempdir().unwrap();
        let d = home.path();
        fs::create_dir(d.join(".novi")).unwrap();
        fs::write(
            d.join(".novi/config.json"),
            json!({"show_thinking":if off {"off"} else {"full"},"stream_max_retries":1})
                .to_string(),
        )
        .unwrap();
        let mut frames = vec![
            json!({"type":"response.reasoning_summary_text.delta","delta":"visible-fragment"}),
        ];
        if off {
            frames.push(json!({"type":"response.completed","response":complete(vec![text("ok")])}));
        }
        let (out, _) = run(d, ARGS, vec![sse(frames)]).await;
        assert_eq!(out.status.success(), off);
        let events = rows(&out);
        assert_eq!(events.iter().any(|v| v["type"] == "reasoning"), !off);
        assert!(!events.iter().any(|v| v["type"] == "retry"));
    }
}

fn local_child(dir: &std::path::Path, listener: &tokio::net::TcpListener) -> tokio::process::Child {
    use std::process::Stdio;
    tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", dir)
        .current_dir(dir)
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .env("NOVI_MODEL", "test-model")
        .args(ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

#[tokio::test]
async fn truncated_sse_leaves_cost_unknown_without_replaying() {
    for tail in [
        "data: {\"type\":\"response.completed\",\"response\":",
        "data: {\n\n",
    ] {
        let home = tempdir().unwrap();
        let dir = home.path();
        fs::create_dir(dir.join(".novi")).unwrap();
        fs::write(dir.join(".novi/config.json"), r#"{"max_cost_usd":1}"#).unwrap();
        let body = format!(
            "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"part\"}}\n\n{tail}"
        );
        let (out, _) = run(dir, ARGS, vec![body.into()]).await;
        assert!(!out.status.success());
        let events = rows(&out);
        assert!(events.iter().all(|e| e["type"] != "retry"));
        assert!(one(&events, "result")["usage"]["cost_usd"].is_null());
        let (out, _) = run(dir, &["-p", "-c", "continue"], vec![]).await;
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("max_cost_usd"));
    }
}

#[tokio::test]
async fn failed_generation_does_not_restore_the_previous_budget() {
    let delta = json!({"type":"response.output_text.delta","delta":"partial"});
    let failed = json!({"type":"response.failed","response":{"error":{"message":"late failure"},"usage":{"cost_usd":1.25}}});
    for response in [
        sse(vec![delta.clone(), failed.clone()]),
        sse(vec![failed]),
        json!({"status":"failed","error":{"message":"late failure"},"usage":{"cost_usd":1.25}}),
        sse(vec![
            delta,
            json!({"type":"error","message":"late failure"}),
        ]),
        json!({"status":"completed","usage":{"cost_usd":1.25}}),
        json!({"status":"completed"}),
    ] {
        let home = tempdir().unwrap();
        let dir = home.path();
        fs::create_dir(dir.join(".novi")).unwrap();
        fs::write(dir.join(".novi/config.json"), r#"{"max_cost_usd":1}"#).unwrap();
        let (out, _) = run(dir, ARGS, vec![response]).await;
        assert!(!out.status.success());
        let events = rows(&out);
        let cost = &one(&events, "result")["usage"]["cost_usd"];
        assert!(cost.is_null(), "{events:?}");
        let (out, _) = run(dir, &["-p", "-c", "next"], vec![]).await;
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("max_cost_usd"));
    }
}

#[tokio::test]
async fn rejection_before_generation_keeps_the_known_budget() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(dir.join(".novi/config.json"), r#"{"max_cost_usd":1}"#).unwrap();
    let rejected = sse(vec![
        json!({"type":"response.failed","response":{"error":{"code":"invalid_request_error"}}}),
    ]);
    let (out, _) = run(dir, ARGS, vec![rejected]).await;
    assert!(!out.status.success());
    assert_eq!(one(&rows(&out), "result")["usage"]["cost_usd"], 0.0);
    let (out, _) = run(dir, &["-p", "-c", "next"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success());
}

#[tokio::test]
async fn hard_stop_during_generation_blocks_resume() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(dir.join(".novi/config.json"), r#"{"max_cost_usd":1}"#).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut child = local_child(dir, &listener);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut socket = listener.accept().await.unwrap().0;
        common::read_request(&mut socket, None).await;
        child.kill().await.unwrap();
    })
    .await
    .unwrap();
    let meta: Value = serde_json::from_slice(
        &fs::read(transcript_path(dir).with_file_name("session.json")).unwrap(),
    )
    .unwrap();
    assert!(meta["cost_usd"].is_null(), "{meta}");
    assert_resume_blocked(dir, &listener).await;
}

#[tokio::test]
async fn truncated_json_leaves_cost_unknown() {
    use tokio::io::AsyncWriteExt;
    let home = tempdir().unwrap();
    let d = home.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(
        d.join(".novi/config.json"),
        r#"{"stream":false,"max_cost_usd":1}"#,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = local_child(d, &listener);
    let (mut sock, _) = listener.accept().await.unwrap();
    assert_eq!(common::read_request(&mut sock, None).await["stream"], false);
    sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 120\r\n\r\n{\"status\":\"completed\"").await.unwrap();
    drop(sock);
    let out = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(!out.status.success());
    let events = rows(&out);
    assert!(one(&events, "result")["usage"]["cost_usd"].is_null());
    assert!(events.iter().all(|e| e["type"] != "retry"));
    let meta: Value = serde_json::from_slice(
        &fs::read(transcript_path(d).with_file_name("session.json")).unwrap(),
    )
    .unwrap();
    assert!(meta["cost_usd"].is_null());
    assert_resume_blocked(d, &listener).await;
}

#[tokio::test]
async fn explicit_websocket_upgrade_failure_announces_http_fallback_once() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };
    let home = tempdir().unwrap();
    let d = home.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(d.join(".novi/config.json"), r#"{"mid_turn_steering":true}"#).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = local_child(d, &listener);
    let out=tokio::time::timeout(std::time::Duration::from_secs(8),async {
        let mut ws=BufReader::new(listener.accept().await.unwrap().0);
        let mut headers=String::new();
        while !headers.ends_with("\r\n\r\n") {assert!(ws.read_line(&mut headers).await.unwrap()>0);}
        assert!(headers.starts_with("GET /v1/responses "));
        ws.get_mut().write_all(b"HTTP/1.1 426 Upgrade Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        drop(ws);
        let mut socket=listener.accept().await.unwrap().0;
        let req=common::read_request(&mut socket,None).await;
        assert_eq!(req["stream"],true);
        let body=format!("data: {}\n\n",json!({"type":"response.completed","response":complete(vec![text("http answer")])}));
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        child.wait_with_output().await.unwrap()
    }).await.unwrap();
    assert!(out.status.success(), "{out:?}");
    let events = rows(&out);
    let fallback = one(&events, "transport_fallback");
    assert!(fallback["detail"].as_str().unwrap().contains("WebSocket"));
    assert_eq!(one(&events, "result")["summary"], "http answer");
}

#[cfg(unix)]
#[tokio::test]
async fn ctrl_c_while_waiting_flushes_one_interrupted_result() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    use tokio::io::{AsyncBufReadExt, BufReader};
    let home = tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fs::create_dir(home.path().join(".novi")).unwrap();
    fs::write(
        home.path().join(".novi/config.json"),
        r#"{"max_cost_usd":1}"#,
    )
    .unwrap();
    let mut child = local_child(home.path(), &listener);
    let out = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        let mut socket = listener.accept().await.unwrap().0;
        common::read_request(&mut socket, None).await;
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            assert!(stdout.read_line(&mut line).await.unwrap() > 0);
            let event: Value = serde_json::from_str(&line).unwrap();
            if event["type"] == "model_call" {
                break;
            }
        }
        kill(Pid::from_raw(child.id().unwrap() as i32), Signal::SIGINT).unwrap();
        let mut out = child.wait_with_output().await.unwrap();
        use tokio::io::AsyncReadExt;
        stdout.read_to_end(&mut out.stdout).await.unwrap();
        out
    })
    .await
    .unwrap();
    assert_eq!(out.status.code(), Some(130));
    let result = one(&rows(&out), "result").clone();
    assert_eq!(result["status"], "interrupted");
    let meta: Value = serde_json::from_slice(
        &fs::read(transcript_path(home.path()).with_file_name("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(meta["status"], "interrupted");
    assert!(meta["cost_usd"].is_null());
    assert!(result["usage"]["cost_usd"].is_null());
    assert_resume_blocked(home.path(), &listener).await;
}

async fn assert_resume_blocked(dir: &std::path::Path, listener: &tokio::net::TcpListener) {
    let resumed = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", dir)
        .current_dir(dir)
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .env("NOVI_MODEL", "test-model")
        .args(["-p", "-c", "continue"])
        .kill_on_drop(true)
        .output();
    tokio::select! {
        _ = listener.accept() => panic!("resumed with unknown cost"),
        out = resumed => {
            let out = out.unwrap();
            assert!(!out.status.success());
            assert!(String::from_utf8_lossy(&out.stderr).contains("max_cost_usd"));
        },
        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("resume stalled"),
    }
}

#[tokio::test]
async fn secrets_split_across_chunks_and_nonstream_summary_are_handled_once() {
    let home = tempdir().unwrap();
    let stream = sse(vec![
        json!({"type":"response.reasoning_summary_text.delta","delta":"unit-se"}),
        json!({"type":"response.reasoning_summary_text.delta","delta":"cret"}),
        json!({"type":"response.output_text.delta","delta":"ok unit-"}),
        json!({"type":"response.output_text.delta","delta":"secret"}),
        json!({"type":"response.completed","response":complete(vec![text("ok unit-secret")])}),
    ]);
    let (out, _) = run(home.path(), ARGS, vec![stream]).await;
    let events = rows(&out);
    for name in ["text", "reasoning"] {
        let delta: String = events
            .iter()
            .filter(|v| v["type"] == name)
            .map(|v| v["delta"].as_str().unwrap())
            .collect();
        assert_eq!(
            delta,
            if name == "text" {
                "ok [redacted]"
            } else {
                "[redacted]"
            }
        );
    }
    let reason = json!({"type":"reasoning","summary":[{"type":"summary_text","text":"public"}],"encrypted_content":"never-publish"});
    let (out, _) = run(
        home.path(),
        ARGS,
        vec![complete(vec![reason, text("answer")])],
    )
    .await;
    assert!(!String::from_utf8_lossy(&out.stdout).contains("never-publish"));
    assert_eq!(one(&rows(&out), "reasoning")["delta"], "public");
}

#[tokio::test]
async fn early_failure_is_json_without_a_session_or_model_request() {
    let home = tempdir().unwrap();
    let (out, _) = run(home.path(), &["-p", "--json", "-"], vec![]).await;
    assert!(!out.status.success());
    let events = rows(&out);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["status"], "error");
    assert!(!out.stderr.is_empty());
}

#[tokio::test]
async fn legacy_mode_keeps_old_names_status_and_no_extra_events() {
    let home = tempdir().unwrap();
    let (out, req) = run(
        home.path(),
        &["--yes", "-p", "--json-legacy", "go"],
        vec![
            complete(vec![call("x", "echo old")]),
            complete(vec![text("done")]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert!(req[0]["reasoning"]["summary"].is_null());
    let events = rows(&out);
    let names: Vec<_> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "start",
            "usage",
            "tool_request",
            "tool_result",
            "usage",
            "result"
        ]
    );
    assert_eq!(
        events[5],
        json!({"type":"result","status":"ok","summary":"done"})
    );
}

#[tokio::test]
async fn edit_metadata_distinguishes_a_view_from_replacing_history() {
    let home = tempdir().unwrap();
    let d = home.path();
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=";
    let image = json!({"type":"input_image","image_url":format!("data:image/png;base64,{png}")});
    // A known prefix makes this an image-only edit, independent of the cwd and date.
    let session = d.join(".novi/sessions/view");
    fs::create_dir_all(&session).unwrap();
    let prefix = text("ready");
    fs::write(
        session.join("transcript.json"),
        json!({"items":[prefix]}).to_string(),
    )
    .unwrap();
    let items = json!({"items":[prefix,{"type":"message","role":"user","content":[{"type":"input_text","text":"look"},image]}]});
    fs::write(d.join("view.json"), items.to_string()).unwrap();
    let (out, _) = run(
        d,
        &["-p", "--json", "--yes", "--resume", "view", "look"],
        vec![
            complete(vec![call(
                "view",
                r#"cat view.json > "$NOVI_SESSION/transcript.json""#,
            )]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let events = rows(&out);
    let edit = one(&events, "context_edit");
    assert_eq!(edit["viewed"], json!([{"kb":0,"w":1,"h":1}]));
    assert!(!String::from_utf8_lossy(&out.stdout).contains(png));
    let path = transcript_path(d);
    let before = fs::metadata(&path).unwrap().len();
    fs::write(&path, items.to_string()).unwrap();
    let (out, _) = run(
        d,
        &["-p", "-c", "--json", "again"],
        vec![complete(vec![text("ok")])],
    )
    .await;
    let events = rows(&out);
    let edit = one(&events, "context_edit");
    assert_eq!(edit["when"], "between turns");
    assert_eq!(edit["bytes_before"], before);
    assert!(edit["viewed"].is_null());
    assert_eq!(events[0]["type"], "session");
}

#[tokio::test]
async fn rejected_message_redacts_both_streams_and_keeps_accounted_usage() {
    let home = tempdir().unwrap();
    let refusal = json!({"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"rejected unit-secret"}]});
    let (out, _) = run(home.path(), ARGS, vec![complete(vec![refusal])]).await;
    assert!(!out.status.success());
    for bytes in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("unit-secret"));
    }
    let events = rows(&out);
    let result = one(&events, "result");
    assert_eq!(result["status"], "error");
    assert_eq!(result["usage"]["model_calls"], 1);
    assert_eq!(result["usage"]["output_tokens"], 5);
    assert!(!events.iter().any(|e| e["type"] == "text"));
}
