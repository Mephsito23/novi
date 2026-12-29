use serde_json::{Value, json};
use std::{fs, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
};

async fn protocol(anth: bool, cut: bool, reject_reasoning: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let provider = if anth { "anthropic" } else { "openai-chat" };
    fs::write(
        dir.join(".novi/config.json"),
        json!({"provider":provider,"trace_requests":true}).to_string(),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = if anth { "ANTHROPIC" } else { "OPENAI" };
    let route = if anth { "messages" } else { "chat/completions" };
    let model = if anth { "mock" } else { "deepseek-v4-pro" };
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .args(["--yes", "--model", model, "-p", "--json", "run"])
        .env_clear()
        .current_dir(dir)
        .env("HOME", dir)
        .env(
            format!("{base}_BASE_URL"),
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .env(format!("{base}_API_KEY"), "local-test")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let server = async {
        for i in 0..if cut {
            1
        } else if reject_reasoning {
            3
        } else {
            2
        } {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert!(socket.read_line(&mut head).await.unwrap() > 0);
            }
            assert!(head.starts_with(&format!("POST /v1/{route} ")));
            assert!(head.contains(if anth {
                "x-api-key: local-test"
            } else {
                "authorization: Bearer local-test"
            }));
            let len = head
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let mut buf = vec![0; len];
            socket.read_exact(&mut buf).await.unwrap();
            let req: Value = serde_json::from_slice(&buf).unwrap();
            assert_eq!(req["model"], model);
            assert!(!req["messages"].is_null());
            let (mime, body) = if i == 0 {
                let events = if anth {
                    vec![
                        json!({"type":"message_start","message":{"usage":{"input_tokens":20,"cache_read_input_tokens":10}}}),
                        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"turn-only"}}),
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"signed-private"}}),
                        json!({"type":"content_block_stop","index":0}),
                        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"one","name":"bash"}}),
                        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"echo pass"}}),
                        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":" >> marker\"}"}}),
                        json!({"type":"content_block_stop","index":1}),
                        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
                    ]
                } else {
                    vec![
                        json!({"choices":[{"delta":{"reasoning_content":"turn-only"}}]}),
                        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"one","function":{"name":"bash","arguments":"{\"command\":\"echo pass"}}]}}]}),
                        json!({"choices":[{"finish_reason":"tool_calls","delta":{"tool_calls":[{"index":0,"function":{"arguments":" >> marker\"}"}}]}}]}),
                        json!({"choices":[],"usage":{"prompt_tokens":30}}),
                    ]
                };
                let mut stream: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
                if !cut {
                    stream += if anth {
                        "data: {\"type\":\"message_stop\"}\n\n"
                    } else {
                        "data: [DONE]\n\n"
                    };
                }
                ("text/event-stream", stream)
            } else {
                if !anth {
                    let note = req["messages"].as_array().unwrap().last().unwrap();
                    assert_eq!(note["role"], "user");
                    assert!(
                        note["content"]
                            .as_str()
                            .unwrap()
                            .starts_with("[harness] turn ")
                    );
                }
                assert!(req["messages"].to_string().contains("exit 0"));
                assert_eq!(req["messages"].to_string().contains("turn-only"), i == 1);
                if anth {
                    assert_eq!(
                        req["messages"].to_string().contains("signed-private"),
                        i == 1
                    );
                }
                if reject_reasoning && i == 1 {
                    let msg = if anth {
                        "Invalid signature in thinking block"
                    } else {
                        "Invalid reasoning_content"
                    };
                    let body = json!({"error":{"message":msg}}).to_string();
                    socket.get_mut().write_all(format!("HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                    continue;
                }
                assert!(req["messages"].to_string().contains(if anth {
                    "tool_use_id"
                } else {
                    "tool_call_id"
                }));
                let reply = if anth {
                    json!({"stop_reason":"end_turn","content":[{"type":"text","text":"done"}]})
                } else {
                    json!({"choices":[{"finish_reason":"stop","message":{"content":"done"}}]})
                };
                ("application/json", reply.to_string())
            };
            socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        }
    };
    let (out, _) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(child, server)
    })
    .await
    .unwrap();
    let out = out.unwrap();
    assert_eq!(out.status.success(), !cut, "{out:?}");
    assert_eq!(dir.join("marker").exists(), !cut);
    if !cut {
        assert_eq!(fs::read_to_string(dir.join("marker")).unwrap(), "pass\n");
    }
    let session = fs::read_dir(dir.join(".novi/sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let trace = dir.join(".novi").join(format!(
        "trace-{}.jsonl",
        session.file_name().unwrap().to_string_lossy()
    ));
    for file in [
        trace,
        session.join("transcript.json"),
        session.join("history.jsonl"),
    ] {
        let saved = fs::read_to_string(file).unwrap();
        assert!(!saved.contains("turn-only") && !saved.contains("signed-private"));
    }
    let events: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        !events
            .iter()
            .any(|v| v.to_string().contains("signed-private"))
    );
    let summaries: Vec<_> = events.iter().filter(|v| v["type"] == "reasoning").collect();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0]["delta"], "turn-only");
    assert_eq!(
        events.iter().filter(|e| e["type"] == "tool_start").count(),
        usize::from(!cut)
    );
    let result = events.last().unwrap();
    assert_eq!(result["type"], "result");
    if cut {
        assert_eq!(result["status"], "error");
    } else {
        assert_eq!(result["summary"], "done");
        assert!(events.iter().any(|e| e["input_tokens"] == 30));
    }
}
#[tokio::test]
async fn rejected_chat_and_anthropic_continuations_keep_completed_tools() {
    for anth in [false, true] {
        protocol(anth, false, true).await;
    }
}
#[tokio::test]
async fn chat_completions() {
    protocol(false, false, false).await;
    protocol(false, true, false).await;
}
#[tokio::test]
async fn anthropic_messages() {
    protocol(true, false, false).await;
    protocol(true, true, false).await;
}

#[tokio::test]
async fn acp_rejects_other_cwd_routes_updates_and_cancels() {
    tokio::time::timeout(Duration::from_secs(8),async{
 let tmp=tempfile::tempdir().unwrap();let dir=tmp.path();let server=TcpListener::bind("127.0.0.1:0").await.unwrap();
 let mut child=Command::new(env!("CARGO_BIN_EXE_novi")).arg("acp").current_dir(dir).env_clear().env("HOME",dir).env("OPENAI_BASE_URL",format!("http://{}/v1",server.local_addr().unwrap())).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
 let mut input=child.stdin.take().unwrap();let mut output=BufReader::new(child.stdout.take().unwrap()).lines();
 let rpc=|id:i32,method:&str,params:Value|format!("{}\n",json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
 for (id,method,params) in [(1,"initialize",json!({"protocolVersion":1})),(2,"session/new",json!({"cwd":"/"})),(3,"session/new",json!({"cwd":dir}))]{input.write_all(rpc(id,method,params).as_bytes()).await.unwrap();}
 let parse=|s:String|serde_json::from_str::<Value>(&s).unwrap();
 assert_eq!(parse(output.next_line().await.unwrap().unwrap())["result"]["protocolVersion"],1);
 assert!(parse(output.next_line().await.unwrap().unwrap())["error"].is_object());
 let id=parse(output.next_line().await.unwrap().unwrap())["result"]["sessionId"].clone();
 for i in 4..6{
 input.write_all(rpc(i,"session/prompt",json!({"sessionId":id,"prompt":[{"type":"text","text":"test"}]})).as_bytes()).await.unwrap();
 let (socket,_)=server.accept().await.unwrap();let mut socket=BufReader::new(socket);let mut head=String::new();while !head.ends_with("\r\n\r\n"){assert!(socket.read_line(&mut head).await.unwrap()>0);}
 let size:usize=head.lines().find_map(|s|s.strip_prefix("content-length: ")).unwrap().parse().unwrap();let mut bytes=vec![0;size];socket.read_exact(&mut bytes).await.unwrap();
 let req:Value=serde_json::from_slice(&bytes).unwrap();
 assert_eq!(req["input"].to_string().matches("<context>").count(),1);
 assert!(!req["instructions"].to_string().contains("<environment>"));
 if i==4{
 let body=json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}]}).to_string();socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
 let update=parse(output.next_line().await.unwrap().unwrap());assert_eq!(update["method"],"session/update");assert_eq!(update["params"]["update"]["content"]["text"],"hi");
 }else{let cancel=json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}});input.write_all(format!("{cancel}\n").as_bytes()).await.unwrap();}
 let reply=parse(output.next_line().await.unwrap().unwrap());assert_eq!(reply["id"],i);assert_eq!(reply["result"]["stopReason"],if i==4{"end_turn"}else{"cancelled"});
 }
 drop(input);assert!(child.wait().await.unwrap().success());
 }).await.unwrap();
}

#[tokio::test]
async fn mcp_http_keeps_session_and_auth_and_stops_at_matching_sse_event() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    fs::write(dir.join(".novi/config.json"),json!({"mcp_servers":{"demo":{"url":url,"headers":{"Authorization":"Bearer ${TEST_TOKEN}"}}}}).to_string()).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", dir)
        .env("TEST_TOKEN", "test-secret")
        .current_dir(dir)
        .args(["mcp", "call", "demo", "echo", "{}"])
        .kill_on_drop(true)
        .output();
    let server = async {
        for (i, method) in ["initialize", "notifications/initialized", "tools/call"]
            .into_iter()
            .enumerate()
        {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(socket);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert!(stream.read_line(&mut head).await.unwrap() > 0);
            }
            assert!(
                head.starts_with("POST /mcp ")
                    && head.contains("authorization: Bearer test-secret")
            );
            if i > 0 {
                assert!(
                    head.contains("mcp-session-id: abc")
                        && head.contains("mcp-protocol-version: 2025-06-18")
                );
            }
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut bytes = vec![0; len];
            stream.read_exact(&mut bytes).await.unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["method"], method);
            let response = match i {
                0 => {
                    "200 OK\r\nMcp-Session-Id: abc\r\nContent-Type: application/json\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-06-18\"}}"
                }
                1 => "202 Accepted\r\n\r\n",
                _ => {
                    "200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"text\":\"ok test-secret\"}}\r\n\r\n"
                }
            };
            stream
                .write_all(format!("HTTP/1.1 {response}").as_bytes())
                .await
                .unwrap();
            if i == 2 {
                let mut buf = [0];
                assert_eq!(stream.read(&mut buf).await.unwrap(), 0);
            }
        }
    };
    let (out, _) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(child, server)
    })
    .await
    .unwrap();
    let out = out.unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["text"],
        "ok [redacted]"
    );
}

#[tokio::test]
async fn mcp_redirect_does_not_forward_headers_or_replay() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    fs::write(dir.join(".novi/config.json"),json!({"mcp_servers":{"demo":{"url":url,"headers":{"Authorization":"Bearer ${TEST_TOKEN}"}}}}).to_string()).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", dir)
        .env("TEST_TOKEN", "test-secret")
        .current_dir(dir)
        .args(["mcp", "tools", "demo"])
        .kill_on_drop(true)
        .output();
    let server = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0; 4096];
        let n = socket.read(&mut buf).await.unwrap();
        assert!(n > 0);
        socket.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {url}/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        drop(socket);
        listener.accept().await.unwrap();
        panic!("unexpected retry");
    };
    tokio::select! {out=child=>{let out=out.unwrap();let err=String::from_utf8(out.stderr).unwrap();assert!(!out.status.success() && out.stdout.is_empty() && err.contains("307")&&!err.contains("test-secret"),"{err}");},_=server=>unreachable!(),_=tokio::time::sleep(Duration::from_secs(5))=>panic!("test timed out")}
}

#[tokio::test]
async fn anthropic_keepalive_reuses_prefix_and_never_generates_output() {
    for limit in [2, 3] {
        check_keepalive(limit).await;
    }
}
async fn check_keepalive(limit: usize) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    fs::create_dir(root.join(".novi")).unwrap();
    fs::write(root.join(".novi/config.json"),json!({"provider":"anthropic","model":"mock","gateway":{"api_base":base,"api_key_env":"SOURCE_A"},"cache_keepalive_s":0.001,"cache_keepalive_max":1}).to_string()).unwrap();
    let (seed,_)=probe(root,&listener,&["models"],vec![(200,json!({"data":[{"id":"mock","cost":{"cache_read":1,"input":10,"cache_write":20,"output":30}}]}))]).await;
    assert!(seed.status.success(), "{seed:?}");
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", root)
        .env("SOURCE_A", "token-a")
        .current_dir(root)
        .args([
            "--yes",
            "-p",
            "--json",
            "--max-turns",
            &limit.to_string(),
            "--max-cost-usd",
            "1",
            "run",
        ])
        .kill_on_drop(true)
        .output();
    let server = async {
        let mut original = Value::Null;
        for i in 0..limit {
            let mut sock = BufReader::new(listener.accept().await.unwrap().0);
            let mut h = String::new();
            while !h.ends_with("\r\n\r\n") {
                assert!(sock.read_line(&mut h).await.unwrap() > 0);
            }
            let len = h
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut data = vec![0; len];
            sock.read_exact(&mut data).await.unwrap();
            let req: Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(req["cache_control"]["type"], "ephemeral");
            let command = if limit == 2 {
                "sleep 0.1; echo finished"
            } else {
                "while [ ! -e release ]; do sleep 0.05; done; echo finished"
            };
            let body=match i {
                0=>{original=req; json!({"stop_reason":"tool_use","content":[{"type":"tool_use","name":"bash","id":"call","input":{"command":command,"timeout_s":5}}],"usage":{"input_tokens":1,"cache_creation_input_tokens":100,"output_tokens":1}})},
                1 if limit==3=>{assert_eq!(req["max_tokens"],0);assert!(req.get("stream").is_none());assert_eq!(req["messages"],original["messages"]);json!({"usage":{"cache_read_input_tokens":100,"output_tokens":0}})},
                _=>{assert!(req["messages"].to_string().contains("finished"));json!({"stop_reason":"end_turn","content":[{"type":"text","text":"done"}],"usage":{"input_tokens":1,"output_tokens":1}})}
            }.to_string();
            sock.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            if i == 1 {
                fs::write(root.join("release"), "").unwrap();
            }
        }
    };
    let out = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(child, server).0.unwrap()
    })
    .await
    .unwrap();
    let last: Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).lines().last().unwrap()).unwrap();
    assert_eq!(last["summary"], "done", "{last}");
    assert_eq!(last["run_usage"]["model_calls"], limit);
    assert_eq!(last["session_usage"]["model_calls"], limit);
}

#[tokio::test]
async fn text_stream_restarts_before_stop_and_keeps_confirmed_text_at_eof() {
    for anth in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = if anth { "anthropic" } else { "openai-chat" };
        let base = if anth {
            "ANTHROPIC_BASE_URL"
        } else {
            "OPENAI_BASE_URL"
        };
        fs::create_dir(root.join(".novi")).unwrap();
        fs::write(
            root.join(".novi/config.json"),
            json!({"provider":provider,"model":"mock","stream_max_retries":1}).to_string(),
        )
        .unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_novi"))
            .env_clear()
            .env("HOME", root)
            .env(
                base,
                format!("http://{}/v1", listener.local_addr().unwrap()),
            )
            .current_dir(root)
            .arg("task")
            .kill_on_drop(true)
            .output();
        let serve = async {
            let mut original = Value::Null;
            for (index, answer) in ["unconfirmed", "complete"].into_iter().enumerate() {
                let mut socket = BufReader::new(listener.accept().await.unwrap().0);
                let mut header = String::new();
                while !header.ends_with("\r\n\r\n") {
                    assert_ne!(socket.read_line(&mut header).await.unwrap(), 0);
                }
                let len = header
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut bytes = vec![0; len];
                socket.read_exact(&mut bytes).await.unwrap();
                let req: Value = serde_json::from_slice(&bytes).unwrap();
                if index == 0 {
                    original = req;
                } else {
                    assert_eq!(req, original);
                }
                let mut events = if anth {
                    vec![
                        json!({"type":"message_start","message":{"usage":{"input_tokens":1}}}),
                        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":answer}}),
                        json!({"type":"content_block_stop","index":0}),
                    ]
                } else {
                    vec![json!({"choices":[{"delta":{"content":answer}}]})]
                };
                if index == 1 {
                    events.push(if anth {json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}})}else{json!({"choices":[{"delta":{},"finish_reason":"stop"}]})});
                }
                let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
                socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        };
        let out = tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(child, serve).0.unwrap()
        })
        .await
        .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"complete\n");
    }
}

#[tokio::test]
async fn cli_connection_overrides_are_request_scoped() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .current_dir(dir)
        .env("HOME", dir)
        .env("OPENAI_BASE_URL", "http://127.0.0.1:1/v1")
        .env("OPENAI_API_KEY", "must-not-forward")
        .env("PRIVATE_KEY", "test-credential")
        .args([
            "--provider",
            "openai-responses",
            "--api-base",
            &base,
            "--api-key-env",
            "PRIVATE_KEY",
            "--model",
            "demo",
            "--effort",
            "low",
            "-p",
            "hello",
        ])
        .kill_on_drop(true)
        .output();
    tokio::pin!(child);
    let (mut sock, _) = tokio::select! {r=&mut child=>panic!("early exit: {r:?}"),r=listener.accept()=>r.unwrap(),_=tokio::time::sleep(Duration::from_secs(5))=>panic!("no request")};
    let mut sock = BufReader::new(&mut sock);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(sock.read_line(&mut head).await.unwrap() > 0);
    }
    assert!(
        head.starts_with("POST /v1/responses ")
            && head.contains("authorization: Bearer test-credential")
            && !head.contains("must-not-forward")
    );
    let size = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut buf = vec![0; size];
    sock.read_exact(&mut buf).await.unwrap();
    let req: Value = serde_json::from_slice(&buf).unwrap();
    assert_eq!(req["reasoning"]["effort"], "low");
    let result=json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"}]}]}).to_string();
    sock.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result}", result.len()).as_bytes()).await.unwrap();
    let out = child.await.unwrap();
    assert_eq!(out.stdout, b"answer\n");
    assert!(!dir.join(".novi/config.json").exists());
}

// A single loopback endpoint across processes lets two credential sources
// advertise different metadata without using a real account or key store.
async fn probe(
    root: &std::path::Path,
    listener: &TcpListener,
    args: &[&str],
    replies: Vec<(u16, Value)>,
) -> (std::process::Output, Vec<Value>) {
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .args(args)
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("SOURCE_A", "token-a")
        .env("SOURCE_B", "token-b")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let mut requests = vec![];
    let serve = async {
        loop {
            let mut socket = BufReader::new(listener.accept().await.unwrap().0);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(socket.read_line(&mut headers).await.unwrap() > 0);
            }
            let entry = if headers.starts_with("GET /v1/models ") {
                json!("list")
            } else {
                assert!(headers.starts_with("POST /v1/"));
                let len = headers
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut buf = vec![0; len];
                socket.read_exact(&mut buf).await.unwrap();
                serde_json::from_slice(&buf).unwrap()
            };
            let (status, body) = &replies[requests.len()];
            requests.push(entry);
            let (mime, body) = if let Some(s) = body.as_str() {
                ("text/event-stream", s.to_string())
            } else {
                ("application/json", body.to_string())
            };
            socket.get_mut().write_all(format!("HTTP/1.1 {status} Mock\r\nConnection: close\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        }
    };
    let out = tokio::select! {out=child=>out.unwrap(),_=serve=>unreachable!(),_=tokio::time::sleep(Duration::from_secs(8))=>panic!("probe stalled")};
    (out, requests)
}
fn probe_cfg(
    root: &std::path::Path,
    listener: &TcpListener,
    source: &str,
    provider: &str,
    model: &str,
) {
    fs::create_dir_all(root.join(".novi")).unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    fs::write(root.join(".novi/config.json"),json!({"provider":provider,"model":model,"gateway":{"api_base":base,"api_key_env":source},"model_options":{(model):{"max_output_tokens":777}}}).to_string()).unwrap();
}
fn probe_answer() -> Value {
    json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}],"usage":{"input_tokens":10,"output_tokens":2}})
}
#[tokio::test]
async fn catalogs_are_isolated_and_retained_per_credential_source() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for (key, price, effort) in [("SOURCE_A", 1., "low"), ("SOURCE_B", 2., "medium")] {
        probe_cfg(d, &listener, key, "openai-responses", "demo");
        let (out,_)=probe(d,&listener,&["models"],vec![(200,json!({"data":[{"id":"demo","reasoning_efforts":[effort],"pricing":{"prompt":price,"completion":price}}]}))]).await;
        assert!(out.status.success(), "{out:?}");
    }
    for (key, price, effort) in [("SOURCE_A", 12., "low"), ("SOURCE_B", 24., "medium")] {
        probe_cfg(d, &listener, key, "openai-responses", "demo");
        let (out, req) = probe(
            d,
            &listener,
            &["--json", "-p", "test"],
            vec![(200, probe_answer())],
        )
        .await;
        let result: Value =
            serde_json::from_str(String::from_utf8_lossy(&out.stdout).lines().last().unwrap())
                .unwrap();
        assert_eq!(result["run_usage"]["cost_usd"], price);
        assert_eq!(req[0]["reasoning"]["effort"], effort);
    }
}
#[tokio::test]
async fn chat_token_cap_uses_model_family() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for (model, modern) in [
        ("vendor/mistral-small", false),
        ("o3-mini", true),
        ("vendor/gpt-6.1-sol", true),
        ("deepseek-chat", false),
    ] {
        probe_cfg(d, &listener, "SOURCE_A", "openai-chat", model);
        let (out, req) = probe(
            d,
            &listener,
            &["-p", "test"],
            vec![(
                200,
                json!({"choices":[{"finish_reason":"stop","message":{"content":"ok"}}]}),
            )],
        )
        .await;
        assert!(out.status.success());
        assert_eq!(
            req[0][if modern {
                "max_completion_tokens"
            } else {
                "max_tokens"
            }],
            777
        );
        assert!(
            req[0][if modern {
                "max_tokens"
            } else {
                "max_completion_tokens"
            }]
            .is_null()
        );
    }
}
#[tokio::test]
async fn chat_retries_only_an_explicit_stream_options_rejection_once() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    probe_cfg(d, &listener, "SOURCE_A", "openai-chat", "test");
    let reject =
        json!({"error":{"message":"unsupported parameter","param":"stream_options.include_usage"}});
    let answer = json!({"choices":[{"finish_reason":"stop","message":{"content":"ok"}}]});
    let (out, mut req) = probe(
        d,
        &listener,
        &["-p", "test"],
        vec![(400, reject.clone()), (200, answer)],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(req.len(), 2);
    assert_eq!(
        req[0]
            .as_object_mut()
            .unwrap()
            .remove("stream_options")
            .unwrap()["include_usage"],
        true
    );
    assert_eq!(req[0], req[1]);
    let (out, req) = probe(
        d,
        &listener,
        &["-p", "test"],
        vec![(400, reject.clone()), (400, reject)],
    )
    .await;
    assert!(!out.status.success());
    assert_eq!(req.len(), 2);
    let (out, req) = probe(
        d,
        &listener,
        &["-p", "test"],
        vec![(400, json!({"error":{"message":"unknown model"}}))],
    )
    .await;
    assert!(!out.status.success());
    assert_eq!(req.len(), 1);
}
#[tokio::test]
async fn check_validates_a_tool_round_trip_without_running_model_commands() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    probe_cfg(d, &listener, "SOURCE_A", "openai-responses", "test");
    let list = json!({"data":[{"id":"test"}]});
    let frame = |r: Value| {
        json!(format!(
            "data: {}\n\n",
            json!({"type":"response.completed","response":r})
        ))
    };
    let tool = |cmd: &str| json!({"status":"completed","output":[{"type":"function_call","name":"bash","call_id":"check-call","arguments":json!({"command":cmd}).to_string()}]});
    let (out, req) = probe(
        d,
        &listener,
        &["check"],
        vec![
            (200, list.clone()),
            (200, frame(tool("printf novi-check"))),
            (200, frame(probe_answer())),
        ],
    )
    .await;
    assert_eq!(req.len(), 3, "{out:?}");
    assert!(out.status.success(), "{out:?}");
    assert!(!req[1].to_string().contains(d.to_str().unwrap()));
    assert!(
        req[2]["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["type"] == "function_call_output" && v["call_id"] == "check-call")
    );
    let (out, req) = probe(
        d,
        &listener,
        &["check"],
        vec![(200, list.clone()), (200, frame(tool("touch forbidden")))],
    )
    .await;
    assert!(!out.status.success() && !d.join("forbidden").exists());
    assert_eq!(req.len(), 2);
    let config = d.join(".novi/config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    cfg["max_cost_usd"] = json!(0.25);
    fs::write(&config, cfg.to_string()).unwrap();
    for cost in [Value::Null, json!(0.25)] {
        let mut first = tool("printf novi-check");
        first["usage"] = json!({"cost_usd":cost});
        let (out, req) = probe(
            d,
            &listener,
            &["check"],
            vec![(200, list.clone()), (200, frame(first))],
        )
        .await;
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("max_cost_usd"));
        assert_eq!(req.len(), 2);
    }
    let (out, req) = probe(d, &listener, &["check", "--list-only"], vec![(200, list)]).await;
    assert!(out.status.success());
    assert_eq!(req, [json!("list")]);
    assert!(!d.join(".novi/sessions").exists());
}

#[tokio::test]
async fn chat_remembers_rejected_usage_option_without_replaying_tools() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    probe_cfg(d, &listener, "SOURCE_A", "openai-chat", "demo");
    let rejection = json!({"error":{"message":"stream_options not supported"}});
    let tool = json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{
        "id":"probe-one","type":"function","function":{"name":"bash","arguments":json!({"command":"echo once >> marker"}).to_string()}
    }]}}]});
    let done = json!({"choices":[{"finish_reason":"stop","message":{"content":"ok"}}]});
    let (out, req) = probe(
        d,
        &listener,
        &["-p", "test", "--yes", "--json"],
        vec![(400, rejection), (200, tool), (200, done)],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(req.len(), 3);
    assert!(req[0]["stream_options"].is_object());
    assert!(req[1].get("stream_options").is_none() && req[2].get("stream_options").is_none());
    assert_eq!(fs::read_to_string(d.join("marker")).unwrap(), "once\n");
    let events: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.iter().filter(|v| v["type"] == "retry").count(), 1);
    assert_eq!(events.last().unwrap()["run_usage"]["model_calls"], 2);
}

#[tokio::test]
async fn models_sync_applies_prices_and_keeps_previous_on_failure() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    probe_cfg(d, &listener, "SOURCE_A", "openai-responses", "test");
    let url = format!("http://{}/v1/models", listener.local_addr().unwrap());
    let args = ["models", "--sync", "--catalog-url", &url];
    let public = json!({"example":{"api":url,"models":{"test":{"limit":{"context":32000,"output":5000},"reasoning_options":[{"type":"effort","values":["low"]}],"cost":{"input":1000000,"output":1000000}}}}});
    let (out, _) = probe(d, &listener, &args, vec![(200, public)]).await;
    assert!(out.status.success(), "{out:?}");
    let (out, _) = probe(d, &listener, &args, vec![(200, json!({"invalid":true}))]).await;
    assert!(!out.status.success());
    let (out, req) = probe(
        d,
        &listener,
        &["-p", "test", "--json"],
        vec![(200, probe_answer())],
    )
    .await;
    assert_eq!(req[0]["reasoning"]["effort"], "low");
    let result: Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).lines().last().unwrap()).unwrap();
    assert_eq!(result["run_usage"]["cost_usd"], 12.0);
}
#[tokio::test]
async fn models_provider_and_check_service() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    for args in [
        vec!["models", "--provider", "openai-chat", "--api-base", &base],
        vec!["check", "deepseek", "--api-base", &base, "--list-only"],
    ] {
        let (out, req) = probe(
            d,
            &listener,
            &args,
            vec![(200, json!({"data":[{"id":"dummy"}]}))],
        )
        .await;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(req, [json!("list")]);
    }
}
#[tokio::test]
async fn mistral_maps_both_sides_without_collision() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    probe_cfg(d, &listener, "SOURCE_A", "openai-chat", "mistral-small");
    let tool = |id: &str| json!({"id":id,"type":"function","function":{"name":"bash","arguments":json!({"command":"printf ok"}).to_string()}});
    let first = json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[tool("call_1234567890"),tool("call_1234567891")]}}]});
    let done = json!({"choices":[{"finish_reason":"stop","message":{"content":"ok"}}]});
    let (out, req) = probe(
        d,
        &listener,
        &["-p", "--yes", "test"],
        vec![(200, first), (200, done)],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let msgs = req[1]["messages"].as_array().unwrap();
    let calls = &msgs.iter().find(|m| m["role"] == "assistant").unwrap()["tool_calls"];
    assert_ne!(calls[0]["id"], calls[1]["id"]);
    for (i, m) in msgs.iter().filter(|m| m["role"] == "tool").enumerate() {
        let id = m["tool_call_id"].as_str().unwrap();
        assert_eq!(id, calls[i]["id"]);
        assert!(id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric()));
    }
}

#[tokio::test]
async fn static_credentials_never_retry_unauthorized_requests() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    probe_cfg(d, &listener, "SOURCE_A", "openai-responses", "demo");
    for args in [vec!["models"], vec!["-p", "hi"]] {
        let (out, req) = probe(
            d,
            &listener,
            &args,
            vec![(401, json!({"error":{"message":"unauthorized token-a"}}))],
        )
        .await;
        assert!(!out.status.success());
        assert_eq!(req.len(), 1);
        assert!(!String::from_utf8_lossy(&out.stderr).contains("token-a"));
    }
}

#[tokio::test]
async fn anthropic_compaction_keeps_tools_without_reusing_old_thinking() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    fs::create_dir(root.join(".novi")).unwrap();
    fs::write(root.join(".novi/config.json"), json!({
        "provider":"anthropic", "model":"mock", "stream":false,
        "gateway":{"api_base":format!("http://{}/v1",server.local_addr().unwrap()),"api_key_env":"SOURCE_A"},
        "compaction":{"enabled":true,"threshold_tokens":1500,"keep_recent_tokens":100}
    }).to_string()).unwrap();
    let tool = json!({"stop_reason":"tool_use","usage":{"input_tokens":2000},"content":[
        {"type":"thinking","thinking":"earlier","signature":"old-signature"},
        {"type":"redacted_thinking","data":"old-redaction"},
        {"type":"tool_use","id":"one","name":"bash","input":{"command":"echo once >> marker; printf '%02000d' 1"}}
    ]});
    let reply = |s: &str| json!({"stop_reason":"end_turn","content":[{"type":"text","text":s}]});
    let (out, requests) = probe(
        root,
        &server,
        &["-p", "--yes", &"x".repeat(4000)],
        vec![
            (200, tool),
            (200, reply("checkpoint")),
            (200, reply("done")),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read_to_string(root.join("marker")).unwrap(), "once\n");
    assert!(requests[1].get("tools").is_none());
    let kept = requests[2]["messages"].to_string();
    assert!(
        kept.contains("<summary>") && kept.contains("tool_use") && kept.contains("tool_result")
    );
    assert!(!kept.contains("old-signature") && !kept.contains("old-redaction"));
}
