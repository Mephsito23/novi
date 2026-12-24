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
    assert_eq!(prompt, expected);
    assert_eq!(common::first_task(&req[0]), "task");
    assert!(!req[1].to_string().contains("<environment>"));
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
    assert!(items[6].to_string().contains("1 -> 1 items; the 5 items"));
    assert!(items[7].to_string().contains("[harness] turn 1"));
    assert_eq!(saved["items"][8], text("done"));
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
    assert!(
        output.len() < 40200
            && output.contains("truncated; captured output: $NOVI_SESSION/output-")
    );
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

#[tokio::test]
async fn runtime_parity_progress_cache_and_unicode_output() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(
        d.join(".novi/config.json"),
        r#"{"progress_updates":true,"tool_output_max_chars":14}"#,
    )
    .unwrap();
    let mut replies: Vec<_> = (0..5)
        .map(|i| {
            complete(vec![call(
                &i.to_string(),
                "printf 甲乙丙丁戊己庚辛壬癸甲乙丙丁戊己庚",
            )])
        })
        .collect();
    replies.push(complete(vec![text("finished")]));
    let (out, r) = run(d, &["--yes", "task"], replies).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = transcript_path(d)
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(r.iter().all(|q| q["prompt_cache_key"] == id));
    assert!(
        r[1]["input"][2]["output"]
            .as_str()
            .unwrap()
            .contains("甲乙丙丁戊己庚\n…[")
    );
    assert!(!r[4]["input"].to_string().contains("hasn't heard"));
    assert!(r[5]["input"].to_string().contains("hasn't heard"));
}
#[tokio::test]
async fn runtime_parity_budget_stops_next_request() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(
        d.join(".novi/config.json"),
        r#"{"max_cost_usd":0.01,"progress_updates":false,"prompt_cache_key":false}"#,
    )
    .unwrap();
    let (out, r) = run(
        d,
        &["--yes", "task"],
        vec![complete(vec![call("a", "echo ok")])],
    )
    .await;
    assert_eq!(r.len(), 1);
    assert!(r[0].get("prompt_cache_key").is_none());
    assert!(
        !r[0]["instructions"]
            .as_str()
            .unwrap()
            .contains("## Progress updates")
    );
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("max_cost_usd"));
}

#[tokio::test]
async fn first_budget_rejection_leaves_a_resumable_empty_session() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let config = dir.join(".novi/config.json");
    fs::write(&config, r#"{"max_cost_usd":0}"#).unwrap();
    let (out, _) = run(dir, &["-p", "blocked-task"], vec![]).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("max_cost_usd"));
    let path = transcript_path(dir);
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["items"], json!([]));
    fs::write(config, "{}").unwrap();
    let (out, req) = run(dir, &["-p", "-c", "next"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(common::first_task(&req[0]), "next");
    assert!(
        !fs::read_to_string(path.with_file_name("history.jsonl"))
            .unwrap()
            .contains("blocked-task")
    );
}

#[tokio::test]
async fn budget_rejection_never_enters_history_or_later_requests() {
    let home = tempfile::tempdir().unwrap();
    let d = home.path();
    let (out, _) = run(d, &["first"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success());
    let path = transcript_path(d);
    let config = d.join(".novi/config.json");
    fs::write(&config, r#"{"max_cost_usd":0.01}"#).unwrap();
    let (out, _) = run(d, &["-c", "blocked-task"], vec![]).await;
    assert!(!out.status.success());
    fs::write(config, "{}").unwrap();
    let (out, req) = run(d, &["-c", "continue"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success());
    assert!(!req[0].to_string().contains("blocked-task"));
    assert!(
        !fs::read_to_string(path.with_file_name("history.jsonl"))
            .unwrap()
            .contains("blocked-task")
    );
}

#[tokio::test]
async fn short_output_limit_preserves_status_and_locates_redacted_capture() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"tool_output_max_chars":14}"#,
    )
    .unwrap();
    let (out, req) = run(
        dir,
        &["--yes", "test"],
        vec![
            complete(vec![
                call(
                    "a",
                    "printf '甲乙丙丁戊己庚 hidden\nTOKEN=private-value\n辛壬癸甲乙丙丁'; exit 7",
                ),
                call("b", "exit 123"),
            ]),
            complete(vec![text("done")]),
        ],
    )
    .await;
    assert!(out.status.success());
    let result = &req[1]["input"][3];
    let output = result["output"].as_str().unwrap();
    assert!(
        output.starts_with("甲乙丙丁戊己庚\n…[") && output.contains("辛壬癸甲乙丙丁\n[exit 7,"),
        "{output}"
    );
    assert!(result.get("output_file").is_none());
    assert!(!output.contains("hidden"));
    let silent = req[1]["input"][4]["output"].as_str().unwrap();
    assert!(silent.starts_with("[exit 123,") && !silent.contains("truncated"));
    let name = output
        .split_once("$NOVI_SESSION/")
        .unwrap()
        .1
        .split(']')
        .next()
        .unwrap();
    assert!(name.starts_with("output-") && name.ends_with(".txt"));
    let capture = fs::read_to_string(transcript_path(dir).with_file_name(name)).unwrap();
    assert!(
        capture.contains("hidden")
            && capture.contains("[redacted]")
            && !capture.contains("private-value")
    );
}

#[tokio::test]
async fn resuming_a_pending_edit_does_not_acknowledge_it_twice() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    let edit = r#"echo '{"items":[]}' > "$NOVI_SESSION/transcript.json""#;
    let (out, _) = common::run_with(
        dir,
        &["--yes", "start"],
        vec![complete(vec![call("edit", edit)])],
        |cmd| {
            cmd.env("NOVI_MAX_TURNS", "1");
        },
    )
    .await;
    assert!(!out.status.success());
    let (out, req) = run(dir, &["-c", "continue"], vec![complete(vec![text("done")])]).await;
    assert!(out.status.success());
    assert_eq!(
        req[0]["input"]
            .to_string()
            .matches("loaded your edited transcript.json")
            .count(),
        1
    );
}
