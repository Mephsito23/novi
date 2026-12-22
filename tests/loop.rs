mod common;

use common::{call, complete, run, text, transcript_path};
use serde_json::{Value, json};
use std::fs;

#[tokio::test]
async fn ordered_calls_edit_context_and_finish_only_on_text() {
    let dir = tempfile::tempdir().unwrap();
    let edit = r#"printf '{"items":[{"role":"user","content":"short"}]}' > "$NOVI_SESSION/transcript.json"; printf ok > marker"#;
    let (out, req) = run(
        dir.path(),
        &["--yes", "task"],
        vec![
            complete(vec![
                text("working"),
                call("a", edit),
                call("b", "cat marker; echo ${OPENAI_API_KEY-unset} >&2; exit 7"),
            ]),
            complete(vec![text("done")]),
        ],
    )
    .await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"done\n");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("total in 60 (cached 0) out 10 | $0.0200")
    );
    assert_eq!(req[0]["model"], "test-model");
    assert_eq!(req[0]["tools"][0]["name"], "bash");
    let path = transcript_path(dir.path());
    let expected = include_str!("../src/prompt.md")
        .replace("{transcript_path}", path.to_str().unwrap())
        .replace("{image_part}", "an input_image part");
    let prompt = req[0]["instructions"].as_str().unwrap();
    assert!(prompt.starts_with(&expected));
    assert!(prompt.contains("<environment>") && prompt.contains("cwd: "));
    let items = &req[1]["input"];
    assert_eq!(items[0]["content"], "short");
    assert_eq!(items[4]["call_id"], "a");
    assert_eq!(items[5]["call_id"], "b");
    assert!(
        items[5]["output"]
            .as_str()
            .unwrap()
            .starts_with("okunset\n[exit 7,")
    );
    assert_eq!(items[6]["role"], "developer");
    let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["items"][7], text("done"));
    assert!(!saved.to_string().contains("unit-secret"));
}

#[tokio::test]
async fn rollback_does_not_repeat_tool() {
    let dir = tempfile::tempdir().unwrap();
    let edit =
        r#"echo '{"items":[{"bad":true}]}' > "$NOVI_SESSION/transcript.json"; echo run >> marker"#;
    let (out, req) = run(
        dir.path(),
        &["--yes", "task"],
        vec![
            complete(vec![call("one", edit)]),
            json!({"error":{"message":"bad history"}}),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert!(out.status.success());
    assert_eq!(req[1]["input"][0]["bad"], true);
    assert_eq!(req[2]["input"][0], req[0]["input"][0]);
    assert_eq!(req[2]["input"][2]["type"], "function_call_output");
    assert_eq!(
        fs::read_to_string(dir.path().join("marker")).unwrap(),
        "run\n"
    );
}

#[tokio::test]
async fn unapproved_noninteractive_command_never_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = run(
        dir.path(),
        &["task"],
        vec![complete(vec![call("a", "touch marker")])],
    )
    .await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("requires terminal confirmation"));
    assert!(out.stdout.is_empty());
    assert!(!dir.path().join("marker").exists());
}

#[tokio::test]
async fn incomplete_and_malformed_calls_never_run() {
    let dir = tempfile::tempdir().unwrap();
    let incomplete =
        json!({"status":"incomplete","output":[text("partial"),call("cut","touch marker")]});
    let mut bad = call("b", "touch marker");
    bad["arguments"] = json!("{invalid");
    let (out, req) = run(
        dir.path(),
        &["--yes", "task"],
        vec![incomplete, complete(vec![bad]), complete(vec![text("ok")])],
    )
    .await;
    assert_eq!(out.stdout, b"ok\n");
    assert!(!dir.path().join("marker").exists());
    assert!(!req[1].to_string().contains("touch marker"));
    assert!(req[2].to_string().contains("invalid arguments"));
}

#[tokio::test]
async fn three_empty_responses_stop_without_polluting_history() {
    let dir = tempfile::tempdir().unwrap();
    let (out, req) = run(dir.path(), &["task"], vec![complete(vec![]); 3]).await;
    assert!(!out.status.success());
    assert_eq!(req[2]["input"], req[0]["input"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("3 empty responses"));
}

#[tokio::test]
async fn timeout_and_output_limits_are_visible_to_model() {
    let dir = tempfile::tempdir().unwrap();
    let mut slow = call("s", "");
    slow["arguments"] = json!(json!({"command":"sleep 30", "timeout_s":1}).to_string());
    let (out, req) = run(
        dir.path(),
        &["--yes", "task"],
        vec![
            complete(vec![slow, call("big", "printf '%080000d' 0")]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert!(out.status.success());
    let items = &req[1]["input"];
    assert!(items[3]["output"].as_str().unwrap().contains("timeout"));
    let output = items[4]["output"].as_str().unwrap();
    assert!(output.len() < 40100 && output.contains("truncated"));
}

#[tokio::test]
async fn duplicate_call_id_cannot_replay_an_operation() {
    let dir = tempfile::tempdir().unwrap();
    let step = complete(vec![call("same", "echo once >> marker")]);
    let (out, _) = run(dir.path(), &["--yes", "task"], vec![step.clone(), step]).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("duplicate call_id"));
    assert_eq!(
        fs::read_to_string(dir.path().join("marker")).unwrap(),
        "once\n"
    );
}

#[tokio::test]
async fn malformed_edit_keeps_prior_context_and_hides_secret_output() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("settings"), "API_KEY=local-secret\n").unwrap();
    let command = r#"echo broken > "$NOVI_SESSION/transcript.json"; cat settings"#;
    let (out, req) = run(
        dir.path(),
        &["--yes", "task"],
        vec![
            complete(vec![call("a", command)]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert!(out.status.success());
    assert_eq!(req[1]["input"][0], req[0]["input"][0]);
    assert!(req[1].to_string().contains("Invalid transcript"));
    assert!(!req[1].to_string().contains("local-secret"));
}
