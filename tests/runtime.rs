//! FreeHand tests/test_runtime.py scenarios for novi's non-streaming Responses loop.
//! Only HTTP replies are scripted. The CLI, PTY, Bash, and session files are real.
mod common;

use common::{call, complete, run, run_with, text, transcript_path};
use serde_json::{Value, json};
use std::{fs, io::Write};
use tempfile::tempdir;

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
        &["--yes", "create file"],
        vec![first, complete(vec![text("written")])],
    )
    .await;
    assert!(out.status.success());
    assert_eq!(out.stdout, b"written\n");
    assert_eq!(
        fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        req[0]["input"],
        json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"create file"}]}])
    );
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
    assert_eq!(req[0]["tools"].as_array().unwrap().len(), 1);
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
        &["--yes", "task"],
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
        &["--yes", "task"],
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
        &["--yes"],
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
        &["--yes", "task"],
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
        &["--yes", "task"],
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
    unknown["name"] = json!("view_image");
    let mut invalid = call("invalid", "");
    invalid["arguments"] =
        json!(json!({"command":"touch forbidden","timeout_s":"soon"}).to_string());
    let (out, req) = run(
        dir.path(),
        &["--yes", "task"],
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
        &["--yes", "task"],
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
    assert!(requests[0].get("reasoning").is_none());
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
