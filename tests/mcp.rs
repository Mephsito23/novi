#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

fn cli(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_novi"));
    c.env_clear()
        .env("HOME", dir)
        .env("PATH", "/bin:/usr/bin")
        .current_dir(dir)
        .arg("mcp");
    c
}
fn configured(dir: &Path, script: &str) {
    fs::create_dir_all(dir.join(".novi")).unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        json!({"mcp_servers":{"demo":{"command":"/bin/sh","args":["-c",script]}}}).to_string(),
    )
    .unwrap();
}
fn success(out: Output) -> Value {
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
const START: &str = r#"read init
 echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'
 read ready; read request
"#;
#[test]
fn magpie_servers_are_available_without_overwriting_local_entries() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let path = dir.join(".novi/config.json");
    let script = format!(
        r#"{START}
        test "$VALUE" = expected || exit 1
        echo '{{"jsonrpc":"2.0","id":2,"result":{{"tools":[]}}}}'
    "#
    );
    let mut cfg = json!({"mcp_servers":{"local":{"command":"keep"}},
        "mcpServers":{"remote":{"command":"/bin/sh","args":["-c",script],"env":{"VALUE":"${env:TEST_VALUE}"}}}});
    fs::write(&path, cfg.to_string()).unwrap();
    assert_eq!(
        success(cli(dir).output().unwrap()),
        json!(["local", "remote"])
    );
    let out = cli(dir)
        .args(["tools", "remote"])
        .env("TEST_VALUE", "expected")
        .output()
        .unwrap();
    assert_eq!(success(out)["tools"], json!([]));
    for args in [vec!["add", "remote", "--", "new"], vec!["remove", "remote"]] {
        let out = cli(dir).args(args).output().unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), cfg.to_string());
    }
    cfg["mcp_servers"]["remote"] = json!({"command":"touch","args":["marker"]});
    fs::write(&path, cfg.to_string()).unwrap();
    let out = cli(dir).args(["tools", "remote"]).output().unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("duplicate MCP server"));
    assert!(!dir.join("marker").exists());
}

#[test]
fn finds_tools_after_first_page_in_one_session() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    configured(
        dir,
        &format!(
            "{START}{}",
            r#"
 echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"early"}],"nextCursor":"two"}}'
 read page;echo "$page" > page
 echo '{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"late"}]}}'
 "#
        ),
    );
    let tool = success(cli(dir).args(["tools", "demo", "late"]).output().unwrap());
    assert_eq!(tool["name"], "late");
    let req: Value = serde_json::from_slice(&fs::read(dir.join("page")).unwrap()).unwrap();
    assert_eq!(req["params"]["cursor"], "two");
}
#[test]
fn ping_is_answered_and_sampling_is_refused() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    configured(
        dir,
        &format!(
            "{START}{}",
            r#"
 echo '{"jsonrpc":"2.0","id":"p","method":"ping"}'
 read pong;echo "$pong" > pong
 echo '{"jsonrpc":"2.0","id":7,"method":"sampling/createMessage"}'
 read unsupported;echo "$unsupported" > unsupported
 echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}'
 "#
        ),
    );
    success(cli(dir).args(["tools", "demo"]).output().unwrap());
    let read = |name| serde_json::from_slice::<Value>(&fs::read(dir.join(name)).unwrap()).unwrap();
    assert_eq!(read("pong"), json!({"jsonrpc":"2.0","id":"p","result":{}}));
    assert_eq!(read("unsupported")["error"]["code"], -32601);
}

#[test]
fn manage_and_reuse_one_stdio_process_without_leaking_credentials() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(d.join(".novi/config.json"), r#"{"model":"keep"}"#).unwrap();
    let cmd = r#"echo $$ >> starts
 read hello; echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'
 read ready
 i=1
 while read msg; do
 i=$((i+1)); echo "$msg" >> requests
 case "$msg" in
 *tools/list*) echo "{\"jsonrpc\":\"2.0\",\"id\":$i,\"result\":{\"tools\":[{\"name\":\"echo\"}]}}";;
 *) echo "{\"jsonrpc\":\"2.0\",\"id\":$i,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"got $TOKEN\"}]}}";;
 esac
 done"#;
    let add = cli(d)
        .args([
            "add",
            "demo",
            "--persistent",
            "--env",
            "TOKEN=${CLIENT_TOKEN}",
            "--",
            "/bin/sh",
            "-c",
            cmd,
        ])
        .output()
        .unwrap();
    assert_eq!(success(add)["added"], "demo");
    assert!(!d.join("starts").exists());
    let run = |args: &[&str]| {
        cli(d)
            .env("CLIENT_TOKEN", "my-test-secret")
            .args(args)
            .output()
            .unwrap()
    };
    let check = run(&["check", "demo", "--timeout", "5"]);
    let call = run(&["call", "demo", "echo", "{}", "--timeout", "5"]);
    let stop = run(&["stop", "demo"]);
    let remove = run(&["remove", "demo"]);
    assert_eq!(success(check)[0]["tools"], 1);
    assert_eq!(success(call)["content"][0]["text"], "got [redacted]");
    assert_eq!(success(stop)["stopped"], "demo");
    assert_eq!(success(remove)["removed"], "demo");
    let log = fs::read_to_string(d.join("requests")).unwrap();
    assert_eq!(log.matches("tools/call").count(), 1);
    assert_eq!(
        fs::read_to_string(d.join("starts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let saved: Value =
        serde_json::from_slice(&fs::read(d.join(".novi/config.json")).unwrap()).unwrap();
    assert_eq!(saved, json!({"model":"keep","mcp_servers":{}}));
}
#[test]
fn repeated_cursors_fail_without_printing_a_partial_list() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    configured(
        dir,
        &format!(
            "{START}{}",
            r#"
 echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[],"nextCursor":"two"}}'
 read page
 echo '{"jsonrpc":"2.0","id":3,"result":{"tools":[],"nextCursor":"two"}}'
 "#
        ),
    );
    let out = cli(dir).args(["tools", "demo"]).output().unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("repeated MCP cursor"));
}
#[test]
fn invalid_configuration_and_missing_env_never_launch_or_overwrite() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    success(
        cli(d)
            .args([
                "add",
                "demo",
                "--env",
                "KEY=${MISSING}",
                "--",
                "/usr/bin/touch",
                "marker",
            ])
            .output()
            .unwrap(),
    );
    let before = fs::read(d.join(".novi/config.json")).unwrap();
    for args in [
        vec!["tools", "demo"],
        vec!["add", "demo", "--", "new"],
        vec!["add", "bad", "--url", "https://user:secret@example.invalid"],
        vec!["add", "mixed", "--url", "https://example.org", "--", "cmd"],
        vec!["call", "demo", "bad", "[]"],
        vec!["call", "demo", "bad", "--timeout", "0"],
    ] {
        let out = cli(d).args(&args).output().unwrap();
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "{args:?} {out:?}"
        );
        assert_eq!(fs::read(d.join(".novi/config.json")).unwrap(), before);
        assert!(!d.join("marker").exists());
    }
}
#[test]
fn media_uses_private_generated_names_and_text_mode_accepts_stdin() {
    use std::{io::Write, process::Stdio};
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    configured(
        d,
        &format!(
            "{START}{}",
            r#"echo "$request" > input
 echo '{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"resource","resource":{"text":"sample"}},{"type":"image","mimeType":"image/../../bad","data":"aGk="}]}}'"#
        ),
    );
    let data = success(cli(d).args(["call", "demo", "read"]).output().unwrap());
    let file = Path::new(data["content"][1]["path"].as_str().unwrap());
    assert_eq!(
        file.parent().unwrap(),
        d.canonicalize().unwrap().join(".novi/mcp-media")
    );
    assert_eq!(file.extension().unwrap(), "bin");
    assert_eq!(fs::read(file).unwrap(), b"hi");
    let mut child = cli(d)
        .args(["call", "demo", "read", "-", "--text"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"n":42}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("sample"));
    assert!(
        fs::read_to_string(d.join("input"))
            .unwrap()
            .contains("\"n\":42")
    );
}

#[tokio::test]
async fn http_ping_is_replied_to_while_the_paginated_sse_stream_is_open() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };
    async fn receive(listener: &TcpListener) -> (tokio::net::TcpStream, Value, String) {
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(socket.read_line(&mut head).await.unwrap() > 0);
        }
        let size = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut buf = vec![0; size];
        socket.read_exact(&mut buf).await.unwrap();
        (
            socket.into_inner(),
            serde_json::from_slice(&buf).unwrap(),
            head,
        )
    }
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    success(
        cli(d)
            .args([
                "add",
                "local",
                "--url",
                &url,
                "--header",
                "Authorization=Bearer ${KEY}",
            ])
            .output()
            .unwrap(),
    );
    let child = tokio::process::Command::from(cli(d))
        .env("KEY", "test-secret")
        .args(["tools", "local", "late"])
        .kill_on_drop(true)
        .output();
    let respond = async {
        for (index, method) in [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/list",
        ]
        .iter()
        .enumerate()
        {
            let (mut socket, body, headers) = receive(&server).await;
            assert_eq!(body["method"], *method);
            assert!(headers.contains("authorization: Bearer test-secret"));
            if index > 0 {
                assert!(headers.contains("mcp-session-id: sid123"));
            }
            match index {
                0=>socket.write_all(b"HTTP/1.1 200 OK\r\nMcp-Session-Id: sid123\r\nConnection: close\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-06-18\"}}").await.unwrap(),
                1=>socket.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap(),
                2=>{
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n\n").await.unwrap();
                    let (mut pong,reply,headers)=receive(&server).await;assert_eq!(reply,json!({"jsonrpc":"2.0","id":2,"result":{}}));assert!(headers.contains("mcp-session-id: sid123"));
                    pong.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                    socket.write_all(b"data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[],\"nextCursor\":\"more\"}}\n\n").await.unwrap();
                }
                _=>{assert_eq!(body["params"]["cursor"],"more");socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"tools\":[{\"name\":\"late\",\"description\":\"test-secret\"}]}}").await.unwrap();}
            }
        }
    };
    let out = tokio::time::timeout(std::time::Duration::from_secs(6), async {
        tokio::join!(child, respond).0.unwrap()
    })
    .await
    .unwrap();
    assert_eq!(
        success(out),
        json!({"name":"late","description":"[redacted]"})
    );
}
#[test]
fn tool_errors_and_process_timeout_are_not_replayed() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    configured(
        dir,
        &format!(
            "{START}{}",
            r#"echo call >> calls
 echo '{"jsonrpc":"2.0","id":2,"result":{"isError":true,"content":[{"type":"text","text":"bad input"}]}}'"#
        ),
    );
    let out = cli(dir).args(["call", "demo", "example"]).output().unwrap();
    assert!(
        !out.status.success()
            && out.stdout.is_empty()
            && String::from_utf8_lossy(&out.stderr).contains("bad input")
    );
    configured(
        dir,
        &format!(
            "{START}{}",
            r#"echo call >> calls;echo $$ > pid;exec /bin/sleep 30"#
        ),
    );
    let out = cli(dir)
        .args(["call", "demo", "example", "--timeout", "0.5"])
        .output()
        .unwrap();
    assert!(
        !out.status.success()
            && out.stdout.is_empty()
            && String::from_utf8_lossy(&out.stderr).contains("timeout")
    );
    assert_eq!(
        fs::read_to_string(dir.join("calls")).unwrap(),
        "call\ncall\n"
    );
    let pid = fs::read_to_string(dir.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
        Err(nix::errno::Errno::ESRCH)
    );
}

#[test]
fn page_limit_and_redacted_exit_diagnostic() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    configured(
        dir,
        &format!(
            "{START}{}",
            r#"i=1
    while true; do i=$((i+1));echo "$i" >> pages
    echo "{\"jsonrpc\":\"2.0\",\"id\":$i,\"result\":{\"tools\":[],\"nextCursor\":\"p$i\"}}"
    read request || exit 0;done"#
        ),
    );
    let out = cli(dir).args(["tools", "demo"]).output().unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("50 pages"));
    assert_eq!(
        fs::read_to_string(dir.join("pages"))
            .unwrap()
            .lines()
            .count(),
        50
    );
    success(
        cli(dir)
            .args([
                "add",
                "exit",
                "--env",
                "AUTH=${PRIVATE}",
                "--",
                "/bin/sh",
                "-c",
                "read init; echo connection-denied $AUTH >&2; exit 3",
            ])
            .output()
            .unwrap(),
    );
    let out = cli(dir)
        .env("PRIVATE", "sample-private-key")
        .args(["tools", "exit"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success()
            && out.stdout.is_empty()
            && err.contains("connection-denied")
            && !err.contains("sample-private-key"),
        "{err}"
    );
}
