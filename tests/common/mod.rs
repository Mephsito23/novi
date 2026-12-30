use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
};

pub fn call(id: &str, command: &str) -> Value {
    json!({"type":"function_call","call_id":id,"name":"bash","arguments":json!({"command":command}).to_string()})
}
pub fn text(text: &str) -> Value {
    json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]})
}
pub fn complete(output: Vec<Value>) -> Value {
    json!({"status":"completed","output":output,"usage":{"input_tokens":30,"output_tokens":5,"cost_usd":0.01}})
}

// Check the first user message separately from its editable context block.
#[allow(dead_code)]
pub fn first_task(request: &Value) -> &str {
    let first = &request["input"][0];
    assert_eq!(first["type"], "message");
    assert_eq!(first["role"], "user");
    assert_eq!(first["content"][0]["type"], "input_text");
    let text = first["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("<context>\n<environment>"));
    text.split_once("</context>\n\n").unwrap().1
}

pub fn transcript_path(dir: &Path) -> PathBuf {
    fs::read_dir(dir.join(".novi/sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("transcript.json")
        .canonicalize()
        .unwrap()
}

pub async fn run(dir: &Path, args: &[&str], responses: Vec<Value>) -> (Output, Vec<Value>) {
    run_with(dir, args, responses, |_| {}).await
}

// Each current-thread test owns one endpoint across child process restarts.
pub fn listener() -> TcpListener {
    thread_local! {
        static SERVER: std::net::TcpListener = {
            let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            socket.set_nonblocking(true).unwrap();
            socket
        };
    }
    TcpListener::from_std(SERVER.with(|s| s.try_clone().unwrap())).unwrap()
}

// Keep listening until the process exits. Extra requests fail immediately, and
// an early exit reports the child's stderr instead of waiting on accept().
pub async fn run_with(
    dir: &Path,
    args: &[&str],
    responses: Vec<Value>,
    configure: impl FnOnce(&mut Command),
) -> (Output, Vec<Value>) {
    let listener = listener();
    let mut child = Command::new(env!("CARGO_BIN_EXE_novi"));
    child
        .current_dir(dir)
        .env_clear()
        .env("HOME", dir)
        .env("PATH", "/bin:/usr/bin")
        .env("OPENAI_API_KEY", "unit-secret")
        .env("NOVI_MODEL", "test-model")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure(&mut child);
    let env = |name: &str| {
        child
            .as_std()
            .get_envs()
            .find(|(k, _)| *k == name)
            .and_then(|(_, v)| v)
    };
    let auth = if env("OPENAI_BASE_URL").is_some() {
        env("OPENAI_API_KEY")
    } else {
        env("TEST_GATEWAY_KEY")
    }
    .map(|s| format!("Bearer {}", s.to_str().unwrap()));
    let output = child.spawn().unwrap().wait_with_output();
    let mut requests = vec![];
    let server = async {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let response = responses
                .get(requests.len())
                .expect("unexpected extra model request");
            if response["data"].is_array() {
                let mut reader = BufReader::new(&mut socket);
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut head).await.unwrap(), 0);
                }
                assert!(head.starts_with("GET /v1/models "));
                requests.push(Value::Null);
            } else {
                requests.push(read_request(&mut socket, auth.as_deref()).await);
            }
            if response["mock_stall"] == true {
                // Leave this request in flight until the child's own deadline expires.
                std::future::pending::<()>().await;
            }
            let status = match response.get("mock_http").and_then(Value::as_u64) {
                Some(422) => "422 Unprocessable Entity",
                Some(429) => "429 Too Many Requests",
                _ if response.get("error").is_some() => "400 Bad Request",
                _ => "200 OK",
            };
            let (content_type, body) = match response {
                Value::String(events) => ("text/event-stream; charset=utf-8", events.clone()),
                _ => ("application/json", response.to_string()),
            };
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    };
    let out = tokio::select! {
        out = output => out.unwrap(),
        _ = server => unreachable!(),
        _ = tokio::time::sleep(Duration::from_secs(10)) => panic!("model loop stalled"),
    };
    assert_eq!(
        requests.len(),
        responses.len(),
        "early exit: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    (out, requests)
}

pub async fn read_request(socket: &mut tokio::net::TcpStream, auth: Option<&str>) -> Value {
    read_request_at(socket, auth, "responses").await
}

pub async fn read_request_at(
    socket: &mut tokio::net::TcpStream,
    auth: Option<&str>,
    endpoint: &str,
) -> Value {
    let mut socket = BufReader::new(socket);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(socket.read_line(&mut headers).await.unwrap(), 0);
    }
    assert!(headers.starts_with(&format!("POST /v1/{endpoint} ")));
    let header = |name: &str| {
        headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
    };
    assert_eq!(header("authorization"), auth);
    let size = header("content-length").unwrap().parse().unwrap();
    let mut body = vec![0; size];
    socket.read_exact(&mut body).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}
