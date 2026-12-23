//! Explicit API rejections may repair history, never repeat a tool execution.
mod common;
use common::{call, complete, run, text, transcript_path};
use serde_json::{Value, json};
use std::{fs, path::Path};
use tempfile::{TempDir, tempdir};

fn history(items: Value) -> TempDir {
    let home = tempdir().unwrap();
    let session = home.path().join(".novi/sessions/old");
    fs::create_dir_all(&session).unwrap();
    fs::write(
        session.join("transcript.json"),
        json!({"items":items}).to_string(),
    )
    .unwrap();
    home
}
fn saved(home: &Path, file: &str) -> Value {
    serde_json::from_slice(&fs::read(transcript_path(home).with_file_name(file)).unwrap()).unwrap()
}
fn failed(code: &str, message: &str) -> Value {
    let failure =
        json!({"type":"response.failed","response":{"error":{"code":code,"message":message}}});
    json!(format!("data: {failure}\n\n"))
}
const RESUME: &[&str] = &["-c", "--yes", "next"];
const LEGACY: &[&str] = &["--resume", "old", "--yes", "next"];

#[tokio::test]
async fn stream_rejects_pending_edit_and_keeps_completed_tool_once() {
    let home = tempdir().unwrap();
    let d = home.path();
    fs::write(d.join("edit"),json!({"items":[{"type":"function_call_output","call_id":"orphan","output":"invalid edit"}]}).to_string()).unwrap();
    let command = r#"cp edit "$NOVI_SESSION/transcript.json"; echo ran >> count"#;
    let (out, requests) = run(
        d,
        &["--yes", "initial"],
        vec![
            complete(vec![call("once", command)]),
            failed(
                "validation_error",
                "No tool call found for function call output with call_id orphan.",
            ),
            complete(vec![text("done")]),
        ],
    )
    .await;
    assert_eq!(out.stdout, b"done\n");
    assert_eq!(requests[1]["input"][0]["call_id"], "orphan");
    assert_eq!(requests[2]["input"][0], requests[0]["input"][0]);
    assert!(!requests[2].to_string().contains("orphan"));
    assert_eq!(requests[2]["input"][2]["type"], "function_call_output");
    assert_eq!(fs::read_to_string(d.join("count")).unwrap(), "ran\n");
}

#[tokio::test]
async fn missing_results_are_paired_in_place_without_executing_history() {
    for error in [
        json!({"error":{"message":"No tool output found for function call b"}}),
        failed(
            "invalid_request_error",
            "`tool_use` ids were found without `tool_result` blocks",
        ),
    ] {
        let home = history(
            json!([call("a","touch forbidden"),call("b","touch forbidden"),{"type":"function_call_output","call_id":"a","output":"real output"},text("old reply")]),
        );
        let (out, req) = run(
            home.path(),
            LEGACY,
            vec![error, complete(vec![text("done")])],
        )
        .await;
        assert!(out.status.success());
        let items = &req[1]["input"];
        assert_eq!(items[2]["output"], "real output");
        assert_eq!(items[3]["call_id"], "b");
        assert!(
            items[3]["output"]
                .as_str()
                .unwrap()
                .contains("result unknown")
        );
        assert_eq!(items[4], text("old reply"));
        assert!(!home.path().join("forbidden").exists());
        let (out, _) = run(
            home.path(),
            RESUME,
            vec![complete(vec![call("b", "touch forbidden")])],
        )
        .await;
        assert!(!out.status.success() && !home.path().join("forbidden").exists());
    }
}

#[tokio::test]
async fn orphan_output_removed_from_context_not_local_journal() {
    let home = history(
        json!([{"type":"function_call_output","call_id":"gone","output":"orphan text"},text("keep")]),
    );
    let (out, req) = run(
        home.path(),
        LEGACY,
        vec![
            failed(
                "validation_error",
                "No tool call found for function call output with call_id gone",
            ),
            complete(vec![text("done")]),
        ],
    )
    .await;
    assert!(out.status.success());
    assert!(!req[1].to_string().contains("orphan text"));
    assert_eq!(req[1]["input"][0], text("keep"));
    let journal =
        fs::read_to_string(transcript_path(home.path()).with_file_name("history.jsonl")).unwrap();
    assert!(journal.contains("orphan text") && journal.contains("tool_result_repair"));
}

#[tokio::test]
async fn bad_reasoning_retries_without_opaque_items_but_keeps_answers_and_tool_results() {
    let home = tempdir().unwrap();
    let d = home.path();
    let reason = json!({"type":"reasoning","encrypted_content":"stale-private-data"});
    let err = json!({"error":{"message":"Invalid encrypted reasoning item"}});
    let (out, req) = run(
        d,
        &["--yes", "first"],
        vec![
            complete(vec![
                reason,
                text("answer"),
                call("one", "echo once >> count"),
            ]),
            err.clone(),
            err,
        ],
    )
    .await;
    assert!(!out.status.success());
    assert!(req[1].to_string().contains("stale-private-data"));
    assert!(!req[2].to_string().contains("stale-private-data"));
    assert!(
        req[2]["input"]
            .as_array()
            .unwrap()
            .contains(&text("answer"))
    );
    assert!(req[2]["input"].to_string().contains("exit 0"));
    assert_eq!(fs::read_to_string(d.join("count")).unwrap(), "once\n");
    let journal = fs::read_to_string(transcript_path(d).with_file_name("history.jsonl")).unwrap();
    assert_eq!(journal.matches("reasoning_strip").count(), 1);
    assert!(!journal.contains("stale-private-data"));
}

#[tokio::test]
async fn explicit_stream_image_error_removes_only_images() {
    for error in [
        failed(
            "unknown_error",
            "input_image image_url normalization error: must be a base64 data URL",
        ),
        failed("invalid_request_error", "Could not process the image."),
        json!("data: {\"type\":\"error\",\"error\":{\"code\":\"invalid_image_url\"}}\n\n"),
    ] {
        let home = history(
            json!([{"role":"user","content":[{"type":"input_text","text":"investigation"},{"type":"input_image","image_url":"data:image/png;base64,AAAA"}]}]),
        );
        let (out, req) = run(
            home.path(),
            LEGACY,
            vec![error, complete(vec![text("done")])],
        )
        .await;
        assert!(out.status.success());
        let fixed = req[1]["input"].to_string();
        assert!(
            fixed.contains("investigation")
                && fixed.contains("Image omitted")
                && !fixed.contains("input_image")
        );
        assert!(
            fs::read_to_string(transcript_path(home.path()).with_file_name("history.jsonl"))
                .unwrap()
                .contains("image_strip")
        );
    }
}

#[tokio::test]
async fn usage_and_context_stops_reach_json_session_and_hook() {
    let code = "subscription_sharing_usage_limit_exceeded";
    for (failure, status, hint) in [
        (
            failed(code, "limit"),
            "stopped_usage_limit",
            "chatgpt.com/settings/usage",
        ),
        (
            json!({"mock_http":429,"error":{"code":code,"message":"limit"}}),
            "stopped_usage_limit",
            "chatgpt.com/settings/usage",
        ),
        (
            failed("context_length_exceeded", "too long"),
            "context_full",
            "272000",
        ),
    ] {
        let home = tempdir().unwrap();
        let d = home.path();
        fs::create_dir(d.join(".novi")).unwrap();
        fs::write(
            d.join(".novi/config.json"),
            json!({"context_window":272000,"hooks":{"post_turn":"cat > hook"}}).to_string(),
        )
        .unwrap();
        let (out, _) = run(d, &["-p", "--json", "test"], vec![failure]).await;
        assert!(!out.status.success());
        let result: Value = serde_json::from_str(
            String::from_utf8(out.stdout)
                .unwrap()
                .lines()
                .last()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(result["status"], status);
        assert!(result["error"].as_str().unwrap().contains(hint));
        assert_eq!(saved(d, "session.json")["status"], status);
        let hook: Value = serde_json::from_slice(&fs::read(d.join("hook")).unwrap()).unwrap();
        assert_eq!(hook["status"], status);
        assert_eq!(hook["ok"], false);
    }
}

#[tokio::test]
async fn only_indexed_422_schema_failures_revert_an_edit() {
    for (message, revert) in [
        ("messages.1.content: invalid type", true),
        ("input[0]: missing field", true),
        ("tools[0].input.format: unknown field", false),
        ("messages.not_an_index: invalid type", false),
        ("input[0].content: unsupported reasoning_effort", false),
        ("messages[1].content: temporary failure", false),
    ] {
        let home = tempdir().unwrap();
        let d = home.path();
        let (out, _) = run(d, &["first"], vec![complete(vec![text("original")])]).await;
        assert!(out.status.success());
        fs::write(
            transcript_path(d),
            json!({"items":[{"role":"user","content":"revised"}]}).to_string(),
        )
        .unwrap();
        let mut replies = vec![json!({"mock_http":422,"error":{"message":message}})];
        if revert {
            replies.push(complete(vec![text("fixed")]));
        }
        let (out, req) = run(d, RESUME, replies).await;
        assert_eq!(out.status.success(), revert, "{message}");
        assert!(req[0]["input"].to_string().contains("revised"));
        let saved = saved(d, "transcript.json").to_string();
        assert_eq!(saved.contains("original"), revert);
        assert_eq!(saved.contains("revised"), !revert);
    }
}

#[tokio::test]
async fn late_failure_does_not_repair_or_run_partial_commands() {
    let history = history(json!([call("unfinished", "touch forbidden")]));
    let error = failed(
        "validation_error",
        "No tool output found for function call unfinished",
    );
    let part = json!({"type":"response.output_item.done","output_index":0,"item":call("partial","touch forbidden")});
    let stream = format!("data: {part}\n\n{}", error.as_str().unwrap());
    let (out, _) = run(history.path(), LEGACY, vec![stream.into()]).await;
    assert!(!out.status.success() && !history.path().join("forbidden").exists());
    let input = saved(history.path(), "transcript.json").to_string();
    assert!(!input.contains("partial") && !input.contains("function_call_output"));
}

#[tokio::test]
async fn transient_stream_errors_retry_without_removing_input() {
    for (code, msg) in [
        ("unknown_error", "image service temporarily unavailable"),
        ("unknown_error", "Could not process image"),
        ("subscription_sharing_usage_unavailable", "try again"),
    ] {
        let home = history(
            json!([{"role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,AAAA"}]}]),
        );
        let (out, req) = run(
            home.path(),
            LEGACY,
            vec![failed(code, msg), complete(vec![text("ok")])],
        )
        .await;
        assert!(out.status.success());
        assert_eq!(req[0], req[1]);
        assert!(req[1]["input"].to_string().contains("input_image"));
    }
}

#[tokio::test]
async fn duplicate_ids_and_unrelated_rejections_do_not_trigger_repair() {
    for (items, message) in [
        (
            json!([
                call("same", "touch forbidden"),
                call("same", "touch forbidden")
            ]),
            "No tool output found for function call same",
        ),
        (
            json!([text("answer")]),
            "No tool output found for function call absent",
        ),
        (
            json!([{"type":"reasoning","encrypted_content":"keep"}]),
            "Invalid reasoning_effort",
        ),
        (
            json!([{"type":"reasoning","encrypted_content":"keep"}]),
            "Invalid API key",
        ),
    ] {
        let home = history(items.clone());
        let (out, _) = run(
            home.path(),
            LEGACY,
            vec![json!({"error":{"message":message}})],
        )
        .await;
        assert!(!out.status.success() && !home.path().join("forbidden").exists());
        assert!(
            saved(home.path(), "transcript.json")["items"]
                .as_array()
                .unwrap()
                .starts_with(items.as_array().unwrap())
        );
    }
}

#[tokio::test]
async fn usage_limit_during_summary_is_terminal() {
    let home = history(json!([{"role":"user","content":"old".repeat(3000)},text("earlier") ]));
    let d = home.path();
    fs::write(
        d.join(".novi/config.json"),
        r#"{"compaction":{"enabled":true,"threshold_tokens":1000,"keep_recent_tokens":0}}"#,
    )
    .unwrap();
    let (out, req) = run(
        d,
        LEGACY,
        vec![failed("subscription_sharing_usage_limit_exceeded", "limit")],
    )
    .await;
    assert_eq!(req[0]["tools"], json!([]));
    assert!(!out.status.success());
    assert_eq!(saved(d, "session.json")["status"], "stopped_usage_limit");
    assert!(saved(d, "transcript.json").to_string().contains("earlier"));
}

#[tokio::test]
async fn automatic_repairs_respect_request_limit_without_replacing_the_original_error() {
    let home = history(json!([call("missing", "touch forbidden")]));
    let (out, _) = common::run_with(
        home.path(),
        LEGACY,
        vec![failed(
            "validation_error",
            "No tool output found for function call missing",
        )],
        |cmd| {
            cmd.env("NOVI_MAX_TURNS", "1");
        },
    )
    .await;
    assert!(
        !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("No tool output")
    );
    assert!(!home.path().join("forbidden").exists());
    assert!(
        !saved(home.path(), "transcript.json")
            .to_string()
            .contains("function_call_output")
    );
}
