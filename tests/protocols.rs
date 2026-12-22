use serde_json::{Value, json};
use std::{fs, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
};

async fn protocol(anth: bool, cut: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let provider = if anth { "anthropic" } else { "openai-chat" };
    fs::write(
        dir.join(".novi/config.json"),
        json!({"provider":provider}).to_string(),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = if anth { "ANTHROPIC" } else { "OPENAI" };
    let route = if anth { "messages" } else { "chat/completions" };
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .args(["--yes", "--model", "mock", "-p", "--json", "run"])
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
        for i in 0..if cut { 1 } else { 2 } {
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
            assert_eq!(req["model"], "mock");
            assert!(!req["messages"].is_null());
            let (mime, body) = if i == 0 {
                let events = if anth {
                    vec![
                        json!({"type":"message_start","message":{"usage":{"input_tokens":20,"cache_read_input_tokens":10}}}),
                        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"one","name":"bash"}}),
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"echo pass"}}),
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":" > marker\"}"}}),
                        json!({"type":"content_block_stop","index":0}),
                        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
                    ]
                } else {
                    vec![
                        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"one","function":{"name":"bash","arguments":"{\"command\":\"echo pass"}}]}}]}),
                        json!({"choices":[{"finish_reason":"tool_calls","delta":{"tool_calls":[{"index":0,"function":{"arguments":" > marker\"}"}}]}}]}),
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
                assert!(req["messages"].to_string().contains("exit 0"));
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
    let events: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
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
async fn chat_completions() {
    protocol(false, false).await;
    protocol(false, true).await;
}
#[tokio::test]
async fn anthropic_messages() {
    protocol(true, false).await;
    protocol(true, true).await;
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
 if i==4{
 let body=json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}]}).to_string();socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
 let update=parse(output.next_line().await.unwrap().unwrap());assert_eq!(update["method"],"session/update");assert_eq!(update["params"]["update"]["content"]["text"],"hi");
 }else{let cancel=json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}});input.write_all(format!("{cancel}\n").as_bytes()).await.unwrap();}
 let reply=parse(output.next_line().await.unwrap().unwrap());assert_eq!(reply["id"],i);assert_eq!(reply["result"]["stopReason"],if i==4{"end_turn"}else{"cancelled"});
 }
 drop(input);assert!(child.wait().await.unwrap().success());
 }).await.unwrap();
}
