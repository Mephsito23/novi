//! FreeHand tests/test_runtime.py scenarios for novi's Responses loop.
//! Only HTTP replies are scripted. The CLI, PTY, Bash, and session files are real.
mod common;

use common::{call, complete, run, run_with, text, transcript_path};
use serde_json::{Value, json};
use std::{fs, io::Write};
use tempfile::tempdir;

#[tokio::test]
async fn removed_yes_option_is_rejected_before_starting_a_session() {
    let dir = tempdir().unwrap();
    for args in [
        &["--yes", "task"][..],
        &["-p", "--yes", "task"],
        &["acp", "--yes"],
        &["goal", "--yes", "task"],
    ] {
        let (out, _) = run(dir.path(), args, vec![]).await;
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("--yes"));
    }
    assert!(!dir.path().join(".novi/sessions").exists());
}

#[tokio::test]
async fn bash_result_and_encrypted_reasoning_reach_the_next_request() {
    let dir = tempdir().unwrap();
    let reasoning =
        json!({"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"opaque"});
    let mut tool = call("write", "echo hello > hello.txt && cat hello.txt");
    tool["status"] = json!("completed");
    tool["id"] = json!("fc_1");
    let mut first = complete(vec![reasoning, text("writing"), tool]);
    first["usage"] = json!({"input_tokens":1000,"input_tokens_details":{"cached_tokens":900},"output_tokens":50});
    let (out, req) = run(
        dir.path(),
        &["create file"],
        vec![first, complete(vec![text("written")])],
    )
    .await;
    assert!(out.status.success());
    assert_eq!(out.stdout, b"written\n");
    assert_eq!(
        fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
        "hello\n"
    );
    assert_eq!(req[0]["input"].as_array().unwrap().len(), 1);
    assert_eq!(common::first_task(&req[0]), "create file");
    assert_eq!(req[0]["store"], false);
    assert_eq!(req[0]["include"], json!(["reasoning.encrypted_content"]));
    let items = req[1]["input"].as_array().unwrap();
    assert_eq!(items[0], req[0]["input"][0]);
    assert_eq!(items[1]["encrypted_content"], "opaque");
    assert_eq!(items[2], text("writing"));
    assert_eq!(items[3]["type"], "function_call");
    assert!(items[3].get("status").is_none());
    assert_eq!(items[3]["call_id"], "write");
    assert_eq!(items[4]["type"], "function_call_output");
    assert_eq!(items[4]["call_id"], "write");
    assert!(
        items[4]["output"]
            .as_str()
            .unwrap()
            .starts_with("hello\n[exit 0,")
    );
    assert!(items.iter().all(|item| item.get("id").is_none()));
    let status = items[5]["content"][0]["text"].as_str().unwrap();
    assert!(status.contains("turn 1 | context 1000 tokens | total in 1000 (cached 900) out 50"));
    assert!(!status.contains('$'), "no price was reported");
    let disk: Value =
        serde_json::from_slice(&fs::read(transcript_path(dir.path())).unwrap()).unwrap();
    assert_eq!(
        disk["items"][1]["id"], "rs_1",
        "retain response IDs locally"
    );
    assert_eq!(disk["items"][3]["id"], "fc_1");
    assert_eq!(disk["items"][6], text("written"));
}

#[tokio::test]
async fn one_text_reply_ends_the_task_without_a_key_or_tool() {
    let dir = tempdir().unwrap();
    let (out, req) = run_with(
        dir.path(),
        &["task"],
        vec![complete(vec![text("done")])],
        |cmd| {
            cmd.env_remove("OPENAI_API_KEY");
        },
    )
    .await;
    assert!(out.status.success());
    assert_eq!(out.stdout, b"done\n");
    let prompt = req[0]["instructions"].as_str().unwrap();
    assert!(prompt.contains(transcript_path(dir.path()).to_str().unwrap()));
    assert!(prompt.contains("an input_image part"));
    assert!(!prompt.contains("{transcript_path}") && !prompt.contains("{image_part}"));
    assert_eq!(req[0]["tools"].as_array().unwrap().len(), 12);
    assert_eq!(req[0]["tools"][0]["name"], "bash");
}

#[tokio::test]
async fn cut_off_text_is_context_not_the_final_answer() {
    let dir = tempdir().unwrap();
    let partial = json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[text("half")]});
    let (out, req) = run(
        dir.path(),
        &["task"],
        vec![partial, complete(vec![text("whole answer")])],
    )
    .await;
    assert!(out.status.success());
    assert_eq!(out.stdout, b"whole answer\n");
    assert_eq!(req[1]["input"][1], text("half"));
    assert_eq!(req[1]["input"][2]["role"], "developer");
}

#[tokio::test]
async fn incomplete_message_never_authorizes_the_accompanying_command() {
    let dir = tempdir().unwrap();
    let mut partial = text("partial");
    partial["status"] = json!("incomplete");
    let (out, req) = run(
        dir.path(),
        &["task"],
        vec![
            complete(vec![partial, call("cut", "touch marker")]),
            complete(vec![text("recovered")]),
        ],
    )
    .await;
    assert_eq!(out.stdout, b"recovered\n");
    assert!(
        !dir.path().join("marker").exists(),
        "command from a partial response ran"
    );
    assert!(!req[1]["input"].to_string().contains("touch marker"));
}

#[tokio::test]
async fn max_turns_stops_after_the_last_allowed_tool_result() {
    let dir = tempdir().unwrap();
    let (out, _) = run_with(
        dir.path(),
        &["task"],
        vec![
            complete(vec![call("one", "echo one >> steps")]),
            complete(vec![call("two", "echo two >> steps")]),
        ],
        |cmd| {
            cmd.env("NOVI_MAX_TURNS", "2");
        },
    )
    .await;
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("max_turns=2 reached"));
    assert_eq!(
        fs::read_to_string(dir.path().join("steps")).unwrap(),
        "one\ntwo\n"
    );
    let saved: Value =
        serde_json::from_slice(&fs::read(transcript_path(dir.path())).unwrap()).unwrap();
    assert!(
        saved["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|it| it["type"] == "function_call_output" && it["call_id"] == "two")
    );
}

#[tokio::test]
async fn terminal_resets_budget_but_keeps_history_across_submissions() {
    let dir = tempdir().unwrap();
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut terminal = fs::File::from(pty.master);
    terminal.write_all(b"first\nsecond\n/exit\n").unwrap();
    let (out, req) = run_with(
        dir.path(),
        &[],
        vec![
            complete(vec![call("a", "echo first")]),
            complete(vec![text("answer one")]),
            complete(vec![call("b", "echo second")]),
            complete(vec![text("answer two")]),
        ],
        |cmd| {
            cmd.env("NOVI_MAX_TURNS", "2")
                .stdin(pty.slave.try_clone().unwrap())
                .stderr(pty.slave);
        },
    )
    .await;
    assert!(out.status.success());
    assert_eq!(out.stdout, b"answer one\nanswer two\n");
    let history = req[2]["input"].as_array().unwrap();
    assert!(history.contains(&text("answer one")));
    assert_eq!(
        history.last().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .trim(),
        "second"
    );
    assert_eq!(req[0]["instructions"], req[3]["instructions"]);
    assert!(req[3]["input"].to_string().contains("[harness] turn 3"));
}

#[tokio::test]
async fn editing_history_keeps_prefix_and_new_results_without_reloading_settings() {
    let dir = tempdir().unwrap();
    // Restore the prefix saved before step two. The new tool output summarizes it.
    let snapshot = r#"cp "$NOVI_SESSION/transcript.json" prefix; echo disposable"#;
    let compact = r#"cp prefix "$NOVI_SESSION/transcript.json"
    echo replaced > "$NOVI_SESSION/prompt.md"
    echo '{"model":"other"}' > "$NOVI_SESSION/config.json"
    echo "step two summarized""#;
    let (out, req) = run(
        dir.path(),
        &["task"],
        vec![
            complete(vec![call("one", "echo hello > file")]),
            complete(vec![call("two", snapshot)]),
            complete(vec![call("three", compact)]),
            complete(vec![text("verified")]),
        ],
    )
    .await;
    assert!(out.status.success());
    let prefix = req[1]["input"].as_array().unwrap();
    let items = req[3]["input"].as_array().unwrap();
    assert!(items.starts_with(prefix));
    assert_eq!(items[prefix.len()]["call_id"], "three");
    assert!(!items.iter().any(|it| it["call_id"] == "two"));
    let result = &items[prefix.len() + 1];
    assert_eq!(result["type"], "function_call_output");
    assert_eq!(result["call_id"], "three");
    assert!(
        result["output"]
            .as_str()
            .unwrap()
            .starts_with("step two summarized\n")
    );
    for request in &req {
        assert_eq!(request["model"], "test-model");
        assert_eq!(request["instructions"], req[0]["instructions"]);
    }
}

#[tokio::test]
async fn rejected_image_edit_rolls_back_without_replaying_the_command() {
    let dir = tempdir().unwrap();
    let image = json!({"type":"input_image","image_url":"data:image/png;base64,AAAA"});
    let history = json!({"items":[{"role":"user","content":[image]}]});
    fs::write(dir.path().join("edited.json"), history.to_string()).unwrap();
    let edit = r#"cp edited.json "$NOVI_SESSION/transcript.json"; echo once >> log"#;
    let (out, req) = run(
        dir.path(),
        &["task"],
        vec![
            complete(vec![call("image", edit)]),
            json!({"error":{"message":"invalid image"}}),
            complete(vec![text("recovered")]),
        ],
    )
    .await;
    assert_eq!(out.stdout, b"recovered\n");
    assert_eq!(req[1]["input"][0]["content"][0], image);
    assert_eq!(req[2]["input"][0], req[0]["input"][0]);
    assert!(!req[2]["input"].to_string().contains("input_image"));
    assert_eq!(
        fs::read_to_string(dir.path().join("log")).unwrap(),
        "once\n"
    );
}

#[tokio::test]
async fn unknown_tool_and_invalid_timeout_are_returned_by_call_id() {
    let dir = tempdir().unwrap();
    let mut unknown = call("unknown", "touch forbidden");
    unknown["name"] = json!("unknown_tool");
    let mut invalid = call("invalid", "");
    invalid["arguments"] =
        json!(json!({"command":"touch forbidden","timeout_s":"soon"}).to_string());
    let (out, req) = run(
        dir.path(),
        &["task"],
        vec![
            complete(vec![unknown, invalid, call("valid", "echo ok")]),
            complete(vec![text("done")]),
        ],
    )
    .await;
    assert!(out.status.success());
    assert!(!dir.path().join("forbidden").exists());
    let results: Vec<_> = req[1]["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "function_call_output")
        .collect();
    assert_eq!(results.len(), 3);
    for (item, (id, expected)) in results.iter().zip([
        ("unknown", "Unknown tool"),
        ("invalid", "invalid arguments"),
        ("valid", "ok\n[exit 0"),
    ]) {
        assert_eq!(item["call_id"], id);
        assert!(item["output"].as_str().unwrap().contains(expected));
    }
}

#[tokio::test]
async fn api_failure_without_pending_edit_stops_without_replaying_tools() {
    let dir = tempdir().unwrap();
    let (out, _) = run(
        dir.path(),
        &["task"],
        vec![
            complete(vec![call("a", "echo once >> log")]),
            json!({"error":{"message":"bad request unit-secret"}}),
        ],
    )
    .await;
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("HTTP 400"));
    assert!(!error.contains("unit-secret"));
    assert_eq!(
        fs::read_to_string(dir.path().join("log")).unwrap(),
        "once\n"
    );
}

fn write_config(dir: &std::path::Path, config: Value) {
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(dir.join(".novi/config.json"), config.to_string()).unwrap();
}

#[tokio::test]
async fn config_routes_through_gateway_and_keeps_credentials_separate() {
    for authenticated in [true, false] {
        let dir = tempdir().unwrap();
        let (out, requests) = run_with(dir.path(), &["task"], vec![complete(vec![text("ok")])], |cmd| {
            let url = cmd.as_std().get_envs().find(|(key,_)| *key == "OPENAI_BASE_URL")
                .and_then(|(_,s)| s).unwrap().to_str().unwrap();
            write_config(dir.path(), json!({
                "provider":"openai-responses", "model":"auto/test", "reasoning_effort":"high",
                "context_window":922000, "gateway":{"api_base":format!("{url}/"),"api_key_env":"TEST_GATEWAY_KEY"}
            }));
            cmd.env_remove("OPENAI_BASE_URL").env_remove("NOVI_MODEL");
            if authenticated { cmd.env("TEST_GATEWAY_KEY","only-for-gateway"); }
        }).await;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(requests[0]["model"], "auto/test");
        assert_eq!(requests[0]["reasoning"], json!({"effort":"high"}));
        assert!(String::from_utf8_lossy(&out.stderr).contains("context 30 / 922000 tokens"));
        let disk = fs::read_to_string(transcript_path(dir.path())).unwrap();
        assert!(!disk.contains("only-for-gateway") && !disk.contains("unit-secret"));
    }
}

#[tokio::test]
async fn environment_overrides_model_and_endpoint_without_forwarding_the_gateway_key() {
    let dir = tempdir().unwrap();
    write_config(
        dir.path(),
        json!({"model":"from-file", "gateway":{
        "api_base":"http://127.0.0.1:1/v1", "api_key_env":"TEST_GATEWAY_KEY"}}),
    );
    let (out, requests) = run_with(
        dir.path(),
        &["task"],
        vec![complete(vec![text("ok")])],
        |cmd| {
            cmd.env("TEST_GATEWAY_KEY", "ignored");
        },
    )
    .await;
    assert!(out.status.success());
    assert_eq!(requests[0]["model"], "test-model");
    assert_eq!(requests[0]["reasoning"]["effort"], "high");
    assert!(!requests[0].to_string().contains("ignored"));
}

#[tokio::test]
async fn invalid_settings_fail_before_creating_a_session() {
    for (cfg, expected) in [
        (json!({"provider":"unsupported"}), "openai-responses"),
        (
            json!({"gateway":{"api_base":"http://example.invalid/v1","api_key_env":"TEST_GATEWAY_KEY"}}),
            "HTTPS",
        ),
        (
            json!({"gateway":{"api_base":"https://example.invalid/v1","api_key_env":"TEST_GATEWAY_KEY"}}),
            "set TEST_GATEWAY_KEY",
        ),
        (json!({"context_window":0}), "invalid"),
        (json!({"api_key":"do-not-log-this"}), "unknown field"),
    ] {
        let dir = tempdir().unwrap();
        write_config(dir.path(), cfg);
        let (out, _) = run_with(dir.path(), &["task"], vec![], |cmd| {
            cmd.env_remove("OPENAI_BASE_URL");
        })
        .await;
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && error.contains(expected), "{error}");
        assert!(!error.contains("do-not-log-this"));
        assert!(!dir.path().join(".novi/sessions").exists());
    }
}

#[tokio::test]
async fn trust_gates_instructions_and_templates_but_not_skills() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let repo = home.join("project");
    let cwd = repo.join("sub");
    for d in [".git", ".novi/commands", ".agents/skills/tester", "sub"] {
        fs::create_dir_all(repo.join(d)).unwrap();
    }
    fs::create_dir(home.join(".novi")).unwrap();
    fs::write(home.join(".novi/AGENTS.md"), "always-global").unwrap();
    fs::write(repo.join("AGENTS.md"), "repo-rule").unwrap();
    fs::write(repo.join("CLAUDE.md"), "wrong-fallback").unwrap();
    fs::write(cwd.join("CLAUDE.md"), "inner-rule").unwrap();
    fs::write(
        repo.join(".novi/commands/explain.md"),
        "---\ndescription: demo\n---\nexplain $ARGUMENTS",
    )
    .unwrap();
    fs::write(
        repo.join(".agents/skills/tester/SKILL.md"),
        "---\nname: tester\ndescription: run tests\n---\nread-on-demand",
    )
    .unwrap();
    for (args, expected) in [
        (vec!["/explain main"], "/explain main"),
        (vec!["--trust-project", "/explain main"], "explain main"),
        (vec!["use /tester now"], "read-on-demand"),
    ] {
        let (out, req) = run_with(&cwd, &args, vec![complete(vec![text("ok")])], |cmd| {
            cmd.env("HOME", home);
        })
        .await;
        assert!(out.status.success());
        let message = req[0]["input"][0]["content"][0]["text"].as_str().unwrap();
        let (prompt, task) = message.split_once("</context>\n\n").unwrap();
        assert!(!req[0]["instructions"].to_string().contains("always-global"));
        assert!(prompt.contains("always-global"));
        assert!(!prompt.contains("wrong-fallback") && !prompt.contains("read-on-demand"));
        assert!(prompt.contains("run tests"));
        for note in ["repo-rule", "inner-rule"] {
            assert_eq!(prompt.contains(note), args[0] == "--trust-project");
        }
        assert!(task.contains(expected));
    }
}
#[tokio::test]
async fn hook_blocks_automatic_execution() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    write_config(
        dir,
        json!({"hooks":{"pre_bash":["exit 1"],"post_turn":["cat > receipt"]}}),
    );
    let (out, req) = run(
        dir,
        &["go"],
        vec![
            complete(vec![call("a", "touch forbidden")]),
            complete(vec![text("blocked")]),
        ],
    )
    .await;
    assert!(out.status.success());
    assert!(!dir.join("forbidden").exists());
    assert!(req[1]["input"].to_string().contains("pre_bash rejected"));
    let meta: Value = serde_json::from_slice(
        &fs::read(transcript_path(dir).with_file_name("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(meta["tool_calls"], 0);
    assert!(
        fs::read_to_string(dir.join("receipt"))
            .unwrap()
            .contains("post_turn")
    );
}
#[test]
fn mcp_initializes_then_calls_once() {
    let dir = tempdir().unwrap();
    let script = r#"read init; echo "$init" > handshake
 echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'
 read ready; echo "$ready" >> handshake; read call; echo "$call" >> handshake
 echo '{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"mock answer"}]}}'"#;
    write_config(
        dir.path(),
        json!({"mcp_servers":{"mock":{"command":"/bin/sh","args":["-c",script]}}}),
    );
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_novi"))
        .args(["mcp", "call", "mock", "demo", r#"{"n":4}"#])
        .env_clear()
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("mock answer"));
    let log = fs::read_to_string(dir.path().join("handshake")).unwrap();
    assert!(
        log.contains("notifications/initialized")
            && log.contains("tools/call")
            && log.contains("\"n\":4")
    );
    assert_eq!(log.lines().count(), 3);
}

#[tokio::test]
async fn http_retry_is_bounded_and_does_not_replay_tools() {
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};
    let home = tempdir().unwrap();
    fs::create_dir(home.path().join(".novi")).unwrap();
    fs::write(
        home.path().join(".novi/config.json"),
        r#"{"request_max_retries":2}"#,
    )
    .unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .arg("run")
        .env_clear()
        .env("HOME", home.path())
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .current_dir(home.path())
        .kill_on_drop(true)
        .output();
    let respond = async {
        let mut requests = vec![];
        for i in 0..4 {
            let (mut socket, _) = server.accept().await.unwrap();
            let req = common::read_request(&mut socket, None).await;
            requests.push(req);
            let (status, body) = if i == 0 {
                ("200 OK", complete(vec![call("once", "echo once >> log")]))
            } else {
                ("502 Bad Gateway", json!({"error":{"message":"retryable"}}))
            };
            let body = body.to_string();
            socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        }
        requests
    };
    let (out, requests) = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        tokio::join!(child, respond)
    })
    .await
    .unwrap();
    let out = out.unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("retry 2/2"));
    assert_eq!(requests[1], requests[2]);
    assert_eq!(requests[2], requests[3]);
    assert_eq!(
        fs::read_to_string(home.path().join("log")).unwrap(),
        "once\n"
    );
}

#[tokio::test]
async fn trace_is_opt_in_and_omits_media_reasoning_and_keys() {
    let dir = tempdir().unwrap();
    let path = dir.path();
    write_config(path, json!({"trace_requests":true}));
    let (out, req) = run(
        path,
        &["hello"],
        vec![
            complete(vec![
                json!({"type":"reasoning","encrypted_content":"opaque-secret","summary":[]}),
                call("a", "echo hi"),
            ]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert!(out.status.success());
    let id = transcript_path(path)
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_owned();
    let trace = std::process::Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", path)
        .current_dir(path)
        .arg("trace")
        .arg(id)
        .args(["--request", "2"])
        .output()
        .unwrap();
    assert!(
        trace.status.success() && trace.stderr.is_empty(),
        "{trace:?}"
    );
    let data = String::from_utf8(trace.stdout).unwrap();
    assert!(!data.contains("opaque-secret") && !data.contains("unit-secret"));
    let saved: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(req[1]["model"], saved["model"]);
    assert_eq!(req[1]["input"][0], saved["input"][0]);
    assert_eq!(saved["input"][1]["encrypted_content"], "[redacted]");
}

#[tokio::test]
async fn copilot_adapter_does_not_grant_permission_or_inherit_openai_credentials() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempdir().unwrap();
    let dir = home.path();
    write_config(dir, json!({"provider":"copilot","model":"mock"}));
    let bin = dir.join("mock-sdk");
    let reply = json!({"result":{"status":"completed","usage":{"input_tokens":10},"output":{"role":"assistant","content":"","tool_calls":[{"id":"one","type":"function","function":{"name":"bash","arguments":"{\"command\":\"touch forbidden\"}"}}]}}});
    fs::write(&bin,format!("#!/bin/sh\n[ -z \"$OPENAI_API_KEY\" ] && [ \"$COPILOT_GITHUB_TOKEN\" = mock ] || exit 1\ncat > \"$HOME/request\"\nprintf '%s\\n' '{reply}'\n")).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let (out, _) = run_with(dir, &["--ask", "hi"], vec![], |cmd| {
        cmd.env("NOVI_COPILOT_PYTHON", bin)
            .env("COPILOT_GITHUB_TOKEN", "mock");
    })
    .await;
    assert!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("requires terminal confirmation"),
        "{out:?}"
    );
    assert!(!dir.join("forbidden").exists());
    let req: Value = serde_json::from_slice(&fs::read(dir.join("request")).unwrap()).unwrap();
    assert!(
        req["items"][0]["content"]
            .as_str()
            .unwrap()
            .ends_with("</context>\n\nhi")
    );
}

#[tokio::test]
async fn transcript_local_paths_cannot_authorize_upload_in_headless_mode() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let session = home.join(".novi/sessions/old");
    fs::create_dir_all(&session).unwrap();
    fs::write(session.join("transcript.json"),json!({"items":[{"type":"message","role":"user","content":[{"type":"input_image","path":"shot.png"}]}]}).to_string()).unwrap();
    image::RgbImage::new(1, 1)
        .save(home.join("shot.png"))
        .unwrap();
    let (out, _) = run(home, &["--resume", "old", "continue"], vec![]).await;
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("image paths require terminal confirmation")
    );
}

#[tokio::test]
async fn per_model_options_cannot_replace_tools_or_change_a_different_model() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    write_config(
        dir,
        json!({"model_options":{"test-model":{"max_output_tokens":1234,"reasoning_effort":"low","request_extra":{"temperature":0.4}}}}),
    );
    let (out, req) = run(dir, &["hi"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success());
    assert_eq!(req[0]["reasoning"]["effort"], "low");
    assert_eq!(req[0]["temperature"], 0.4);
    assert_eq!(req[0]["max_output_tokens"], 1234);
    let (_, req) = run(
        dir,
        &["--model", "unrelated", "hi"],
        vec![complete(vec![text("ok")])],
    )
    .await;
    assert_eq!(req[0]["reasoning"]["effort"], "high");
    for key in ["temperature", "max_output_tokens"] {
        assert!(req[0].get(key).is_none(), "{key}");
    }
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"model_options":{"test-model":{"request_extra":{"tools":[]}}}}"#,
    )
    .unwrap();
    let (out, _) = run(dir, &["hi"], vec![]).await;
    assert!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("unsupported request_extra field")
    );
}

#[tokio::test]
async fn retry_after_exceeding_wait_budget_does_not_repeat_request() {
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};
    let home = tempdir().unwrap();
    let d = home.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(d.join(".novi/config.json"), r#"{"retry_budget_s":0.5}"#).unwrap();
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
        s.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 60\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await.unwrap();
        drop(s);
        listener.accept().await.unwrap();
        panic!("request replayed");
    };
    let out = tokio::select! {out=child=>out.unwrap(),_=server=>unreachable!(),_=tokio::time::sleep(std::time::Duration::from_secs(5))=>panic!("waited past retry budget")};
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("retry_budget_s"));
}

#[tokio::test]
async fn inline_skill_boundaries_and_unfinished_examples() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    for name in ["alpha", "example"] {
        let path = d.join(".novi/skills").join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("SKILL.md"), format!("BODY-{name}")).unwrap();
    }
    let prompt = "use /ALPHA? /alpha) /example.rs /example/file\n````rust\n```\n /example\n````\n``x ` /example ` y`` and `unfinished\n /example";
    let (_, r) = run(d, &[prompt], vec![complete(vec![text("ok")])]).await;
    let msg = r[0]["input"][0]["content"][0]["text"].as_str().unwrap();
    assert_eq!(msg.matches("BODY-alpha").count(), 1);
    assert!(!msg.contains("BODY-example"));
}
#[tokio::test]
async fn hook_refusal_explains_why_without_running_or_leaking() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    write_config(
        d,
        json!({"hooks":{"pre_bash":["echo secondary; echo 'policy denied' >&2; echo 'TOKEN=private-value' >&2; exit 9"]}}),
    );
    let (_, r) = run(
        d,
        &["test"],
        vec![
            complete(vec![call("t", "touch forbidden")]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    let s = r[1]["input"].to_string();
    assert!(!d.join("forbidden").exists());
    assert!(
        s.contains("policy denied") && !s.contains("private-value") && !s.contains("secondary")
    );
}

#[tokio::test]
async fn skills_can_be_referenced_without_injecting_partial_bodies() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    let file = d.join(".novi/skills/demo/SKILL.md");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    for (mode, n) in [("reference", 5), ("inline", 41000)] {
        fs::write(&file, format!("private-prefix{}", "x".repeat(n))).unwrap();
        fs::write(
            d.join(".novi/config.json"),
            json!({"skill_mode":mode}).to_string(),
        )
        .unwrap();
        let (out, req) = run(d, &["/demo check"], vec![complete(vec![text("ok")])]).await;
        assert!(out.status.success());
        let msg = &req[0]["input"][0]["content"][0]["text"].as_str().unwrap();
        assert!(
            msg.contains("SKILL.md") && msg.contains("read") && !msg.contains("private-prefix")
        );
    }
}

#[tokio::test]
async fn herdr_context_reaches_hooks_but_not_model_commands() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    let probe = r#"echo "$HERDR_ENV:$HERDR_PANE_ID:$HERDR_BIN_PATH:$HERDR_SOCKET_PATH:$HERDR_SESSION:$HERDR_SECRET:$OPENAI_API_KEY""#;
    write_config(
        d,
        json!({"hooks":{"pre_bash":format!("cat >/dev/null; {probe} > hook")}}),
    );
    let (out, _) = run_with(
        d,
        &["test"],
        vec![
            complete(vec![call("t", &format!("{probe} > bash"))]),
            complete(vec![text("ok")]),
        ],
        |cmd| {
            cmd.env("HERDR_ENV", "1")
                .env("HERDR_PANE_ID", "w1:p2")
                .env("HERDR_BIN_PATH", "/bin/herdr")
                .env("HERDR_SOCKET_PATH", "/tmp/test.sock")
                .env("HERDR_SESSION", "demo")
                .env("HERDR_SECRET", "private");
        },
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        fs::read_to_string(d.join("hook")).unwrap(),
        "1:w1:p2:/bin/herdr:/tmp/test.sock:demo::\n"
    );
    assert_eq!(fs::read_to_string(d.join("bash")).unwrap(), "::::::\n");
}

#[tokio::test]
async fn hook_payloads_report_actual_process_and_turn_outcomes() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    write_config(
        d,
        json!({"hooks":{"on_session_start":"cat > start","pre_bash":"cat > pre","post_bash":{"command":"cat > post"},"post_turn":"cat > end"}}),
    );
    let (out, _) = run(
        d,
        &["test"],
        vec![
            complete(vec![call("t", "exit 13")]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let read = |name| serde_json::from_slice::<Value>(&fs::read(d.join(name)).unwrap()).unwrap();
    let id = read("start")["session"].clone();
    assert!(id.is_string());
    for name in ["start", "pre", "post", "end"] {
        let v = read(name);
        assert_eq!(v["session"], id);
        assert_eq!(v["cwd"], json!(d.canonicalize().unwrap()));
    }
    assert_eq!(read("post")["exit_code"], 13);
    assert!(read("post")["duration_s"].is_number());
    assert_eq!(read("end")["status"], "done");
    assert!(read("end")["elapsed_s"].is_number());
}

#[tokio::test]
async fn local_hook_checks_original_command_even_if_it_contains_a_sensitive_label() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    write_config(
        d,
        json!({"hooks":{"pre_bash":"s=$(cat); case $s in *'touch blocked'*) echo blocked-by-rule >&2; exit 1;; esac"}}),
    );
    let (_, requests) = run(
        d,
        &["task"],
        vec![
            complete(vec![call("a", "TOKEN=dummy touch blocked")]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert!(!d.join("blocked").exists());
    assert!(requests[1]["input"].to_string().contains("blocked-by-rule"));
}

#[tokio::test]
async fn account_status_and_login_never_send_tasks_to_the_model() {
    let dir = tempdir().unwrap();
    for action in ["status", "login", "logout"] {
        let (out, _) = run(dir.path(), &[action], vec![]).await;
        if action == "status" {
            assert!(out.status.success() && out.stderr.is_empty());
            let status = String::from_utf8(out.stdout).unwrap();
            assert!(status.contains("OPENAI_API_KEY") && !status.contains("unit-secret"));
        } else {
            assert!(!out.status.success() && out.stdout.is_empty());
            assert!(String::from_utf8_lossy(&out.stderr).contains("terminal"));
        }
    }
    assert!(!dir.path().join(".novi/sessions").exists());
}

#[tokio::test]
async fn named_gateway_refuses_address_overrides_and_explicit_empty_keys() {
    let dir = tempdir().unwrap();
    write_config(
        dir.path(),
        json!({"service":{"name":"gateway","alias":"test","model":"demo","key_env":"TEST_GATEWAY_KEY","custom":{"api_base":"http://127.0.0.1:1/v1","provider":"openai-responses"}}}),
    );
    for empty in [false, true] {
        let (out, _) = run_with(dir.path(), &["task"], vec![], |cmd| {
            if empty {
                cmd.env_remove("OPENAI_BASE_URL")
                    .env("TEST_GATEWAY_KEY", "");
            } else {
                cmd.env("TEST_GATEWAY_KEY", "private-test-key");
            }
        })
        .await;
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && out.stdout.is_empty() && !err.contains("private-test-key")
        );
        assert!(
            err.contains(if empty {
                "empty TEST_GATEWAY_KEY"
            } else {
                "unset OPENAI_BASE_URL"
            }),
            "{err}"
        );
    }
}

#[tokio::test]
async fn magpie_skill_links_are_scoped_to_user_skills_and_the_library() {
    use std::os::unix::fs::symlink;
    let home = tempdir().unwrap();
    let dir = home.path();
    let repo = dir.join("project");
    write_config(
        dir,
        json!({"mcpServers":{"routed":{"url":"http://127.0.0.1:1/mcp"}}}),
    );
    let skills = dir.join(".novi/skills");
    let library = dir.join(".config/magpie/library/skills");
    for (base, target, name) in [
        (&skills, &library, "shared"),
        (&skills, &repo, "outside"),
        (&repo.join(".novi/skills"), &library, "projectlink"),
    ] {
        fs::create_dir_all(base).unwrap();
        let folder = target.join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("SKILL.md"), format!("{name} body")).unwrap();
        symlink(&folder, base.join(name)).unwrap();
    }
    let (out, req) = run_with(
        dir,
        &["--trust-project", "use /shared /outside /projectlink"],
        vec![complete(vec![text("ok")])],
        |cmd| {
            cmd.current_dir(&repo);
        },
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let task = common::first_task(&req[0]);
    assert!(
        req[0]["input"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("<mcp_servers>\n[\"routed\"]")
    );
    assert!(task.contains("shared body"), "{task}");
    assert!(!task.contains("outside body") && !task.contains("projectlink body"));
}

#[cfg(unix)]
#[tokio::test]
async fn first_shared_shell_has_session_mcp_binding() {
    let home = tempdir().unwrap();
    write_config(
        home.path(),
        json!({"mcp_servers":{"demo":{"command":"/bin/true","env":{"OPT":"${DEMO_VALUE}"}}}}),
    );
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut master = fs::File::from(pty.master);
    writeln!(master, "!\"$NOVI_BIN\" mcp list\n/exit").unwrap();
    let (out, _) = run_with(home.path(), &[], vec![], |cmd| {
        cmd.stdin(pty.slave.try_clone().unwrap()).stderr(pty.slave);
    })
    .await;
    assert!(out.status.success(), "{out:?}");
    let saved: Value =
        serde_json::from_slice(&fs::read(transcript_path(home.path())).unwrap()).unwrap();
    let output = saved["items"][0]["content"][0]["text"].as_str().unwrap();
    assert!(
        output.contains("demo") && output.contains("[exit 0,"),
        "{output}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn global_mcp_resolves_variables_outside_bash() {
    let home = tempdir().unwrap();
    let script = r#"test "$OPT" = local-fixture || exit 1
read init
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'
read ready; read tools
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"ping","description":"local-fixture"}]}}'"#;
    write_config(
        home.path(),
        json!({"mcp_servers":{"demo":{"command":"/bin/sh","args":["-c",script],"env":{"OPT":"${DEMO_VALUE}"}}}}),
    );
    let cmd = r#"test -z "${DEMO_VALUE+x}" && "$NOVI_BIN" mcp tools demo"#;
    let (out, req) = run_with(
        home.path(),
        &["inspect"],
        vec![
            complete(vec![call("tools", cmd)]),
            complete(vec![text("done")]),
        ],
        |cmd| {
            cmd.env("DEMO_VALUE", "local-fixture");
        },
    )
    .await;
    assert!(out.status.success());
    let output = req[1]["input"][2]["output"].as_str().unwrap();
    assert!(
        output.contains("ping") && output.contains("[redacted]"),
        "{output}"
    );
    assert!(!req[1].to_string().contains("local-fixture"));
}

#[tokio::test]
async fn manual_reference_is_readable_only_on_explicit_invocation() {
    let home = tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    write_config(&root, json!({"skill_mode":"reference"}));
    let file = root.join(".novi/skills/demo/SKILL.md");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        "---\ndisable-model-invocation: true\n---\nmanual body",
    )
    .unwrap();
    for (id, args, allowed) in [
        ("a", vec!["/demo check"], true),
        ("b", vec!["-c", "again"], false),
        ("c", vec!["-c", "use /demo now"], true),
    ] {
        if id == "c" {
            fs::write(root.join(".novi/config.json"), "{}").unwrap();
            fs::write(
                &file,
                format!(
                    "---\ndisable-model-invocation: true\n---\nmanual body\n{}",
                    "x".repeat(40000)
                ),
            )
            .unwrap();
        }
        let read = json!({"type":"function_call","call_id":id,"name":"read","arguments":json!({"path":file}).to_string()});
        let (out, req) = run_with(
            &root,
            &args,
            vec![complete(vec![read]), complete(vec![text("ok")])],
            |cmd| {
                cmd.current_dir(&repo);
            },
        )
        .await;
        assert!(out.status.success());
        let result = req[1]["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["type"] == "function_call_output" && i["call_id"] == id)
            .unwrap();
        assert_eq!(
            result["output"].as_str().unwrap().contains("manual body"),
            allowed,
            "{result}"
        );
    }
}

#[tokio::test]
async fn session_read_accepts_only_discovered_skill_paths_outside_project() {
    let home = tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let repo = root.join("repo");
    let skill = root.join(".novi/skills/demo/SKILL.md");
    let other = root.join("other/SKILL.md");
    let hidden = root.join(".novi/skills/hidden/SKILL.md");
    fs::create_dir(&repo).unwrap();
    for (path, body) in [
        (&skill, "approved body"),
        (&other, "unlisted body"),
        (
            &hidden,
            "---\ndisable-model-invocation: true\n---\nmanual body",
        ),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let read = json!({"type":"function_call", "call_id":"skill", "name":"read",
        "arguments":json!({"files":[skill,other,hidden]}).to_string()});
    let (out, req) = run_with(
        &root,
        &["inspect"],
        vec![complete(vec![read]), complete(vec![text("ok")])],
        |cmd| {
            cmd.current_dir(&repo);
        },
    )
    .await;
    assert!(out.status.success());
    assert!(
        req[0]["input"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(skill.to_str().unwrap())
    );
    let result = req[1]["input"][2]["output"].as_str().unwrap();
    assert!(result.contains("approved body"), "{result}");
    assert!(!result.contains("unlisted body") && !result.contains("manual body"));
    assert!(result.contains("project-relative"));
    let (out, _) = run_with(
        &root,
        &["tool", "read", skill.to_str().unwrap()],
        vec![],
        |cmd| {
            cmd.current_dir(&repo);
        },
    )
    .await;
    assert!(!out.status.success() && out.stdout.is_empty());
}

#[tokio::test]
async fn project_skills_follow_the_path_to_the_working_directory_by_default() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let repo = dir.join("project");
    let cwd = repo.join("app/src");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    for (base, name, label) in [
        (".novi", "demo", "global"),
        ("project", "root-skill", "root"),
        ("project/.github", "github-skill", "github"),
        ("project/.cursor", "cursor-skill", "cursor"),
        ("project/.claude", "claude-skill", "claude"),
        ("project/.codex", "codex-skill", "codex"),
        ("project/.novi", "demo", "parent"),
        ("project/app/.agents", "demo", "nearer"),
        ("project/app/src/.agents", "local", "agents"),
        ("project/app/src/.novi", "local", "novi"),
        ("project/other", "unrelated", "sibling"),
        (".", "unrelated", "above"),
    ] {
        let folder = dir.join(base).join("skills").join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("SKILL.md"),
            format!("---\ndescription: about-{label}\n---\nbody-{label}"),
        )
        .unwrap();
    }
    let (out, req) = run_with(
        dir,
        &["use /root-skill /claude-skill /codex-skill /github-skill /cursor-skill /demo /local"],
        vec![complete(vec![text("ok")])],
        |cmd| {
            cmd.current_dir(&cwd);
        },
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let message = req[0]["input"][0]["content"][0]["text"].as_str().unwrap();
    let (context, task) = message.split_once("</context>\n\n").unwrap();
    for label in [
        "root", "claude", "codex", "github", "cursor", "nearer", "novi",
    ] {
        assert!(context.contains(&format!("about-{label}")), "{context}");
        assert!(task.contains(&format!("body-{label}")), "{task}");
    }
    for label in ["global", "parent", "agents", "sibling", "above"] {
        assert!(!message.contains(&format!("about-{label}")), "{message}");
    }
}

#[tokio::test]
async fn skills_command_respects_project_skills_without_model_requests() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let repo = dir.join("project");
    for (root, name) in [(dir, "user-skill"), (&repo, "local-skill")] {
        let path = root.join(".novi/skills").join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: example\n---\nprivate body"),
        )
        .unwrap();
    }
    for (args, config, enabled) in [
        (vec!["skills"], json!({}), true),
        (vec!["skills"], json!({"project_skills": true}), true),
        (vec!["skills"], json!({"project_skills": false}), false),
        (
            vec!["--trust-project", "skills"],
            json!({"project_skills": false}),
            false,
        ),
    ] {
        fs::write(dir.join(".novi/config.json"), config.to_string()).unwrap();
        let (out, _) = run_with(dir, &args, vec![], |cmd| {
            cmd.current_dir(&repo);
        })
        .await;
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            stdout.contains("user-skill")
                && stdout.contains("SKILL.md")
                && !stdout.contains("private body")
        );
        assert_eq!(stdout.contains("local-skill"), enabled);
        assert!(!stdout.contains("--trust-project"));
    }
    assert!(!dir.join(".novi/sessions").exists());
}

#[tokio::test]
async fn print_dash_reads_standard_input_and_runs_tools_by_default() {
    let home = tempdir().unwrap();
    let file = home.path().join("input");
    fs::write(&file, "hello\nworld\n").unwrap();
    let (out, req) = run_with(
        home.path(),
        &["-p", "-"],
        vec![
            complete(vec![call("write", "printf done > marker")]),
            complete(vec![text("ok")]),
        ],
        |cmd| {
            cmd.stdin(fs::File::open(&file).unwrap());
        },
    )
    .await;
    assert_eq!(out.stdout, b"ok\n");
    assert!(out.status.success());
    assert_eq!(common::first_task(&req[0]), "hello\nworld");
    assert_eq!(
        fs::read_to_string(home.path().join("marker")).unwrap(),
        "done"
    );
    let (out, _) = run(home.path(), &["-p", "-"], vec![]).await;
    assert!(!out.status.success() && out.stdout.is_empty());
}

#[tokio::test]
async fn gateway_deployment_and_parallel_setting_are_wire_only() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let (out,req)=run_with(dir,&["test"],vec![complete(vec![text("ok")])],|cmd| {
        let url=cmd.as_std().get_envs().find(|(k,_)| *k=="OPENAI_BASE_URL").unwrap().1.unwrap().to_str().unwrap();
        write_config(dir,json!({"model":"gw-gpt-6-astra","parallel_tool_calls":false,"gateway":{"api_base":url,"api_key_env":"TEST_GATEWAY_KEY","accounts":{"gw-":"team-a"}}}));
        cmd.env_remove("OPENAI_BASE_URL").env_remove("NOVI_MODEL").env("TEST_GATEWAY_KEY","fake");
    }).await;
    assert!(out.status.success());
    assert_eq!(req[0]["model"], "gw/gpt-6-astra@team-a");
    assert_eq!(req[0]["parallel_tool_calls"], false);
    let saved: Value = serde_json::from_slice(
        &fs::read(transcript_path(dir).with_file_name("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["model"], "gw-gpt-6-astra");
}

#[tokio::test]
async fn gateway_route_changes_require_confirmation_before_history_is_sent() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let file = dir.join(".novi/config.json");
    let configure = |cmd: &mut tokio::process::Command| {
        let url = cmd
            .as_std()
            .get_envs()
            .find(|(k, _)| *k == "OPENAI_BASE_URL")
            .unwrap()
            .1
            .unwrap()
            .to_str()
            .unwrap();
        if !file.exists() {
            write_config(
                dir,
                json!({"gateway":{"api_base":url,"api_key_env":"TEST_GATEWAY_KEY","auto_route":true,"anthropic_api_base":format!("{url}/claude")}}),
            );
        }
        cmd.env_remove("OPENAI_BASE_URL")
            .env("TEST_GATEWAY_KEY", "mock");
    };
    let (out, _) = run_with(dir, &["hello"], vec![complete(vec![text("ok")])], configure).await;
    assert!(out.status.success());
    let original: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for (key, value) in [
        ("anthropic_api_base", json!("http://127.0.0.1:1")),
        ("accounts", json!({"test-":"other"})),
    ] {
        let mut cfg = original.clone();
        cfg["gateway"][key] = value;
        fs::write(&file, cfg.to_string()).unwrap();
        let (out, _) = run_with(dir, &["-c", "continue"], vec![], configure).await;
        assert!(
            !out.status.success()
                && String::from_utf8_lossy(&out.stderr).contains("session connection changed")
        );
    }
}

#[tokio::test]
async fn custom_cli_address_does_not_inherit_a_key_or_persist_overrides() {
    let home = tempdir().unwrap();
    let dir = home.path();
    write_config(
        dir,
        json!({"gateway":{"api_base":"http://127.0.0.1:1/v1","api_key_env":"TEST_GATEWAY_KEY"}}),
    );
    let file = dir.join(".novi/config.json");
    let before = fs::read(&file).unwrap();
    let (out, _) = run_with(
        dir,
        &["--api-base", "https://other.invalid/v1", "task"],
        vec![],
        |cmd| {
            cmd.env("TEST_GATEWAY_KEY", "gateway-secret")
                .env("NOVI_MAX_TURNS", "1");
        },
    )
    .await;
    assert!(
        !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("--api-key-env")
    );
    assert_eq!(fs::read(&file).unwrap(), before);
    assert!(!dir.join(".novi/sessions").exists());
}

#[tokio::test]
async fn print_parses_options_after_the_prompt_and_honours_separator() {
    let dir = tempdir().unwrap();
    for (args, want) in [
        (vec!["-p", "hello", "--model", "other", "--json"], "hello"),
        (
            vec![
                "--json", "--model", "other", "-p", "--", "hello", "--model", "literal",
            ],
            "hello --model literal",
        ),
    ] {
        let (out, req) = run(dir.path(), &args, vec![complete(vec![text("ok")])]).await;
        assert_eq!(common::first_task(&req[0]), want);
        assert_eq!(req[0]["model"], "other");
        assert!(out.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(out.stdout.split(|&c| c == b'\n').next().unwrap())
                .unwrap()["type"],
            "session"
        );
    }
}
#[tokio::test]
async fn print_stdin_with_trailing_json_reads_the_pipe() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("input");
    fs::write(&file, "from stdin").unwrap();
    let (out, req) = run_with(
        dir.path(),
        &["-p", "-", "--json"],
        vec![complete(vec![text("ok")])],
        |cmd| {
            cmd.stdin(fs::File::open(&file).unwrap());
        },
    )
    .await;
    assert_eq!(common::first_task(&req[0]), "from stdin");
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("\"type\":\"result\"")
    );
}
#[tokio::test]
async fn print_treats_subcommand_names_as_tasks() {
    let dir = tempdir().unwrap();
    for args in [
        &["-p", "skills"][..],
        &["--print", "--json", "status"],
        &["-p", "login", "--json"],
    ] {
        let (out, req) = run(dir.path(), args, vec![complete(vec![text("ok")])]).await;
        assert!(out.status.success());
        assert_eq!(
            common::first_task(&req[0]),
            args.iter()
                .find(|a| !a.starts_with('-'))
                .unwrap()
                .to_string()
        );
    }
}
#[tokio::test]
async fn responses_defaults_and_explicit_options_are_distinct() {
    for (cfg, model, effort) in [
        (json!({}), "gpt-6.1-sol", json!("high")),
        (
            json!({"model":"custom","reasoning_effort":"low"}),
            "custom",
            json!("low"),
        ),
        (
            json!({"model":"custom","model_options":{"custom":{"reasoning_effort":"default"}}}),
            "custom",
            Value::Null,
        ),
    ] {
        let dir = tempdir().unwrap();
        write_config(dir.path(), cfg);
        let (out, req) = run_with(
            dir.path(),
            &["-p", "hello"],
            vec![complete(vec![text("ok")])],
            |c| {
                c.env_remove("NOVI_MODEL");
            },
        )
        .await;
        assert!(out.status.success());
        assert_eq!(req[0]["model"], model);
        assert_eq!(req[0]["reasoning"]["effort"], effort);
    }
}

#[tokio::test]
async fn logout_by_variable_requires_terminal_without_model_or_config_changes() {
    let home = tempdir().unwrap();
    let (out, _) = run(home.path(), &["logout", "--key-env", "WORK_KEY"], vec![]).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("interactive terminal"));
    assert!(!home.path().join(".novi/config.json").exists());
}

#[tokio::test]
async fn project_context_is_editable_once_and_stays_out_of_replay() {
    let home = tempdir().unwrap();
    let d = home.path();
    fs::write(d.join("AGENTS.md"), "project-rule").unwrap();
    let edit =
        r#"echo '{"items":[{"role":"user","content":"short"}]}' > "$NOVI_SESSION/transcript.json""#;
    let (out, r) = run(
        d,
        &["--trust-project", "task"],
        vec![complete(vec![call("a", edit)]), complete(vec![text("ok")])],
    )
    .await;
    assert!(out.status.success());
    assert!(!r[0]["instructions"].to_string().contains("project-rule"));
    let first = r[0]["input"][0]["content"][0]["text"].as_str().unwrap();
    assert!(
        first.starts_with("<context>\n<environment>")
            && first.contains("project-rule")
            && first.ends_with("</context>\n\ntask")
    );
    assert!(!r[1].to_string().contains("project-rule"));
    assert_eq!(r[1]["input"][2]["type"], "function_call_output");
    assert!(
        r[1]["input"]
            .to_string()
            .contains("loaded your edited transcript.json")
    );
    let path = transcript_path(d);
    assert!(
        !fs::read_to_string(path.with_file_name("history.jsonl"))
            .unwrap()
            .contains("project-rule")
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(path.with_file_name("session.json")).unwrap())
            .unwrap()["title"],
        "task"
    );
    fs::write(d.join("AGENTS.md"), "changed-rule").unwrap();
    for args in [
        vec!["--trust-project", "-c", "next"],
        vec!["--trust-project", "-c", "--fork", "branch"],
    ] {
        let (out, r) = run(d, &args, vec![complete(vec![text("ok")])]).await;
        assert!(out.status.success());
        assert!(
            !r[0].to_string().contains("changed-rule") && !r[0].to_string().contains("<context>")
        );
    }
}
