mod common;

use common::{call, complete, run, text, transcript_path};
use serde_json::{Value, json};
use std::{fs, path::Path};
use tempfile::{TempDir, tempdir};

fn user(s: &str) -> Value {
    json!({"type":"message","role":"user","content":[{"type":"input_text","text":s}]})
}

fn session(config: Value, items: Vec<Value>) -> TempDir {
    let home = tempdir().unwrap();
    let path = home.path().join(".novi/sessions/old");
    fs::create_dir_all(&path).unwrap();
    fs::write(
        path.join("transcript.json"),
        json!({"items":items}).to_string(),
    )
    .unwrap();
    fs::write(home.path().join(".novi/config.json"), config.to_string()).unwrap();
    home
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn enabled() -> Value {
    json!({"compaction":{"enabled":true,"threshold_tokens":1000,"keep_recent_tokens":0}})
}

const ARGS: &[&str] = &["--yes", "--resume", "old", "continue"];

#[tokio::test]
async fn summary_is_isolated_and_keeps_the_original_history_and_call_ids() {
    let items = vec![
        user(&"old request".repeat(1000)),
        call("written", "touch marker"),
        json!({"type":"function_call_output","call_id":"written","output":"ok"}),
        text("earlier answer"),
    ];
    let home = session(enabled(), items.clone());
    let dir = home.path();
    let summary = format!(
        "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"hidden summary\"}}\n\ndata: {}\n\n",
        json!({"type":"response.completed","response":complete(vec![text("hidden summary")])})
    );
    let (out, req) = run(
        dir,
        ARGS,
        vec![summary.into(), complete(vec![text("answer")])],
    )
    .await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"answer\n");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("hidden summary"));
    assert_eq!(req[0]["tools"], json!([]));
    assert_eq!(req[0]["model"], req[1]["model"]);
    assert_eq!(req[0]["max_output_tokens"], 16384);
    assert!(req[0]["input"].to_string().contains("earlier answer"));
    assert_eq!(req[1]["tools"][0]["name"], "bash");
    assert!(req[1]["input"][0].to_string().contains("hidden summary"));
    assert_eq!(req[1]["input"][1], user("continue"));
    let path = transcript_path(dir);
    let meta = read(&path.with_file_name("session.json"));
    assert_eq!(meta["input_tokens"], 60);
    let archive = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .flatten()
        .find(|f| f.file_name().to_string_lossy().starts_with("compaction-"))
        .unwrap();
    assert_eq!(read(&archive.path())["items"][0], items[0]);
    let journal = fs::read_to_string(path.with_file_name("history.jsonl")).unwrap();
    assert!(journal.contains("Context compacted"));
    assert!(journal.contains("earlier answer") && !journal.contains("hidden summary"));
    let (out, _) = run(
        dir,
        &["-c", "--yes", "again"],
        vec![complete(vec![call("written", "touch marker")])],
    )
    .await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("duplicate call_id"));
    assert!(!dir.join("marker").exists());
}

fn reply(s: &str) -> Value {
    complete(vec![text(s)])
}

fn old() -> Vec<Value> {
    vec![user(&"x".repeat(8000)), text("old answer")]
}

#[tokio::test]
async fn private_summary_stream_keeps_idle_timer_alive() {
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;
    let home = session(enabled(), old());
    let d = home.path();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .current_dir(d)
        .env("HOME", d)
        .env("NOVI_MODEL", "test-model")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .args([
            "-p",
            "--json",
            "--idle-timeout",
            "1",
            "--resume",
            "old",
            "continue",
        ])
        .kill_on_drop(true)
        .output();
    let server = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let req = common::read_request(&mut socket, None).await;
        assert_eq!(req["tools"], json!([]));
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        for _ in 0..6 {
            let event = json!({"type":"response.output_text.delta","delta":"private-chunk"});
            socket
                .write_all(format!("data: {event}\n\n").as_bytes())
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(225)).await;
        }
        let event = json!({"type":"response.completed","response":reply("private summary")});
        socket
            .write_all(format!("data: {event}\n\n").as_bytes())
            .await
            .unwrap();
        drop(socket);
        let (mut socket, _) = listener.accept().await.unwrap();
        common::read_request(&mut socket, None).await;
        let body = reply("done").to_string();
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    };
    let out = tokio::time::timeout(Duration::from_secs(6), async {
        tokio::join!(child, server).0.unwrap()
    })
    .await
    .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("private-chunk") && !stdout.contains("private summary"));
}
#[tokio::test]
async fn interrupted_summary_invalidates_the_budget_before_fallback() {
    let home = tempdir().unwrap();
    let mut cfg = enabled();
    cfg["max_cost_usd"] = json!(1.0);
    fs::create_dir(home.path().join(".novi")).unwrap();
    fs::write(home.path().join(".novi/config.json"), cfg.to_string()).unwrap();
    let mut first = reply("first");
    first["usage"]["input_tokens"] = json!(2200);
    let (out, _) = run(home.path(), &["-p", &"x".repeat(8000)], vec![first]).await;
    assert!(out.status.success());
    let partial = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n";
    let (out, requests) = run(home.path(), &["-c", "-p", "again"], vec![partial.into()]).await;
    assert_eq!(requests[0]["tools"], json!([]));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("max_cost_usd"));
    let path = transcript_path(home.path());
    assert!(read(&path.with_file_name("session.json"))["cost_usd"].is_null());
    assert!(read(&path).to_string().contains("first"));
}

#[tokio::test]
async fn split_summary_updates_previous_checkpoint_and_keeps_native_parallel_calls() {
    let previous = "The conversation history before this point was compacted into the following summary:\n\n<summary>\nprior checkpoint\n</summary>";
    let mut items = vec![
        user(previous),
        user("earlier task"),
        text("earlier answer"),
        user("current task"),
        json!({"type":"reasoning","encrypted_content":"secret reasoning"}),
        call("old", "cat log"),
        json!({"type":"function_call_output","call_id":"old","output":"旧".repeat(5000)}),
    ];
    let tail = vec![
        json!({"type":"reasoning","encrypted_content":"recent thought"}),
        text("checking"),
        call("a", "echo first"),
        call("b", "echo second"),
        json!({"type":"function_call_output","call_id":"a","output":"a".repeat(500)}),
        json!({"type":"function_call_output","call_id":"b","output":"b".repeat(500)}),
    ];
    items.extend(tail.clone());
    let mut cfg = enabled();
    cfg["compaction"]["model_overrides"] =
        json!({"openai-responses/test-model":{"keep_recent_tokens":100}});
    let home = session(cfg, items);
    let (out, req) = run(
        home.path(),
        ARGS,
        vec![
            reply("updated history"),
            reply("early progress"),
            reply("answer"),
        ],
    )
    .await;
    assert!(out.status.success());
    let history = req[0]["input"].to_string();
    assert!(
        history.contains("prior checkpoint")
            && history.contains("earlier task")
            && !history.contains("current task")
    );
    let prefix = req[1]["input"].to_string();
    assert!(
        prefix.contains("current task")
            && prefix.contains("cat log")
            && prefix.contains("3000 more characters truncated")
    );
    assert!(!prefix.contains("secret reasoning") && !prefix.contains("recent thought"));
    let input = req[2]["input"].as_array().unwrap();
    let summary = input[0].to_string();
    assert!(summary.contains("updated history") && summary.contains("early progress"));
    assert_eq!(input[1..input.len() - 1], tail);
    assert_eq!(input.last().unwrap(), &user("continue"));
}

#[tokio::test]
async fn failed_summaries_fall_back_without_running_summary_tools() {
    for bad in [
        reply(" "),
        reply(&"z".repeat(9000)),
        complete(vec![call("trap", "touch marker")]),
        json!({"status":"incomplete","output":[text("partial")]}),
        json!({"status":"completed","output":[text("partial")],"refusal":"no"}),
        json!({"error":{"message":"unavailable"}}),
        json!("data: [DONE]\n\n"),
    ] {
        let home = session(enabled(), old());
        let (out, req) = run(home.path(), ARGS, vec![bad, reply("original")]).await;
        assert!(out.status.success());
        assert_eq!(out.stdout, b"original\n");
        assert_eq!(req[1]["input"][0], old()[0]);
        assert!(req[1]["tools"][0]["name"] == "bash");
        assert!(!home.path().join("marker").exists());
        assert_eq!(read(&transcript_path(home.path()))["items"][0], old()[0]);
        let events =
            fs::read_to_string(transcript_path(home.path()).with_file_name("history.jsonl"))
                .unwrap();
        assert!(events.contains("compaction_failed") && !events.contains("Context compacted"));
    }
}

#[tokio::test]
async fn window_edge_fallback_clamps_summary_output_even_when_threshold_disabled() {
    let home = session(
        json!({"context_window":4500,"compaction":{"enabled":false,"threshold_tokens":1,"reserve_tokens":3000,"keep_recent_tokens":0}}),
        old(),
    );
    let (out, req) = run(home.path(), ARGS, vec![reply("checkpoint"), reply("ok")]).await;
    assert!(out.status.success());
    assert!((256..2400).contains(&req[0]["max_output_tokens"].as_u64().unwrap()));
    assert_eq!(req[1]["input"][1], user("continue"));
}

#[tokio::test]
async fn overflow_retries_once_for_http_or_stream_even_without_a_window() {
    for error in [
        json!({"error":{"message":"maximum context length exceeded"}}),
        json!(
            "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"too many tokens\"}}}\n\n"
        ),
    ] {
        let home = session(json!({"compaction":{"keep_recent_tokens":0}}), old());
        let (out, req) = run(
            home.path(),
            ARGS,
            vec![error, reply("checkpoint"), reply("ok")],
        )
        .await;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.stdout, b"ok\n");
        assert_eq!(req[0]["input"][0], old()[0]);
        assert_eq!(req[1]["tools"], json!([]));
        assert!(req[2]["input"][0].to_string().contains("checkpoint"));
    }
}

#[tokio::test]
async fn rejected_compacted_input_leaves_the_original_and_stops() {
    for message in ["prompt too long", "bad transcript"] {
        let home = session(enabled(), old());
        let (out, _) = run(
            home.path(),
            ARGS,
            vec![reply("checkpoint"), json!({"error":{"message":message}})],
        )
        .await;
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("original context retained"));
        let path = transcript_path(home.path());
        let saved = read(&path);
        assert_eq!(saved["items"][0], old()[0]);
        assert_eq!(saved["items"][2], user("continue"));
        let events = fs::read_to_string(path.with_file_name("history.jsonl")).unwrap();
        assert!(events.contains("compaction_failed") && !events.contains("Context compacted"));
        assert_eq!(read(&path.with_file_name("last_good.json")), saved);
    }
}

#[tokio::test]
async fn rate_limit_and_small_request_budget_do_not_purchase_summaries() {
    let home = session(
        json!({"compaction":{"keep_recent_tokens":0,"threshold_tokens":1}}),
        old(),
    );
    let (out, req) = run(
        home.path(),
        ARGS,
        vec![json!({"error":{"message":"rate limit: input token count exceeds the maximum"}})],
    )
    .await;
    assert!(!out.status.success());
    assert_eq!(req[0]["input"][0], old()[0]);
    let home = session(enabled(), old());
    let (out, req) = common::run_with(home.path(), ARGS, vec![reply("ok")], |cmd| {
        cmd.env("NOVI_MAX_TURNS", "1");
    })
    .await;
    assert_eq!(out.stdout, b"ok\n");
    assert_eq!(req[0]["input"][0], old()[0]);
}

#[tokio::test]
async fn window_edge_uses_reported_input_and_logs_the_triggering_estimate() {
    for enabled in [false, true] {
        let home = tempdir().unwrap();
        let dir = home.path();
        fs::create_dir(dir.join(".novi")).unwrap();
        let cfg =
            json!({"context_window":20000,"compaction":{"enabled":enabled,"keep_recent_tokens":0}});
        fs::write(dir.join(".novi/config.json"), cfg.to_string()).unwrap();
        let mut answer = reply("past answer");
        answer["usage"]["input_tokens"] = json!(5000);
        let (out, _) = run(dir, &[&"first".repeat(400)], vec![answer]).await;
        assert!(out.status.success());
        let (out, req) = run(
            dir,
            &["-c", "-p", "--json", "continue"],
            vec![reply("checkpoint"), reply("done")],
        )
        .await;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(req.len(), 2, "enabled={enabled}");
        let start = std::str::from_utf8(&out.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|row| row["type"] == "compaction_start")
            .unwrap();
        let before = start["tokens_before"].as_u64().unwrap();
        assert!(before > 5000);
        let journal =
            fs::read_to_string(transcript_path(dir).with_file_name("history.jsonl")).unwrap();
        assert!(journal.contains(&format!("Context compacted · ≈{before} → 30 tokens")));
    }
}

#[tokio::test]
async fn saved_usage_applies_only_to_the_same_prefix_and_model() {
    for change in ["none", "edit", "model"] {
        let home = tempdir().unwrap();
        let dir = home.path();
        fs::create_dir(dir.join(".novi")).unwrap();
        let cfg =
            json!({"compaction":{"enabled":true,"threshold_tokens":4000,"keep_recent_tokens":0}});
        fs::write(dir.join(".novi/config.json"), cfg.to_string()).unwrap();
        let mut answer = reply("past answer");
        answer["usage"]["input_tokens"] = json!(5000);
        let (out, _) = run(dir, &[&"first".repeat(400)], vec![answer]).await;
        assert!(out.status.success());
        let path = transcript_path(dir);
        if change == "edit" {
            let mut transcript = read(&path);
            transcript["items"][0] = user("edited");
            fs::write(&path, transcript.to_string()).unwrap();
        }
        let mut responses = vec![reply("done")];
        if change == "none" {
            responses.insert(0, reply("checkpoint"));
        }
        let (out, req) = common::run_with(dir, &["-c", "continue"], responses, |cmd| {
            if change == "model" {
                cmd.env("NOVI_MODEL", "different");
            }
        })
        .await;
        assert_eq!(out.stdout, b"done\n");
        assert_eq!(req[0]["tools"] == json!([]), change == "none");
    }
}

#[tokio::test]
async fn no_cut_inside_unpaired_calls_or_a_single_long_user_message() {
    let home = session(
        enabled(),
        vec![
            user("older"),
            call("pending", "touch marker"),
            text(&"later".repeat(2000)),
        ],
    );
    let (out, req) = run(home.path(), ARGS, vec![reply("ok")]).await;
    assert!(out.status.success());
    assert_eq!(req[0]["tools"][0]["name"], "bash");
    assert!(!home.path().join("marker").exists());
    let home = session(enabled(), vec![]);
    let (out, req) = run(home.path(), &[&"a".repeat(6000)], vec![reply("ok")]).await;
    assert!(out.status.success());
    assert_eq!(req[0]["tools"][0]["name"], "bash");
}

#[tokio::test]
async fn invalid_compaction_configuration_fails_before_any_request() {
    for invalid in [
        json!(true),
        json!([]),
        json!({"enabled":"true"}),
        json!({"threshold_tokens":0}),
        json!({"keep_recent_tokens":-1}),
        json!({"reserve_tokens":null}),
        json!({"threshold_tokens":9007199254740992u64}),
        json!({"model_overrides":{"bad":{}}}),
        json!({"model_overrides":{"p/m":{"enabled":true}}}),
        json!({"unknown":1}),
    ] {
        let home = session(json!({"compaction":invalid}), old());
        let path = transcript_path(home.path());
        let before = fs::read(&path).unwrap();
        let (out, _) = run(home.path(), ARGS, vec![]).await;
        assert!(!out.status.success() && out.stdout.is_empty(), "{invalid}");
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

#[tokio::test]
async fn edited_context_and_compaction_use_the_same_estimate() {
    let home = session(enabled(), vec![]);
    let dir = home.path();
    fs::write(dir.join("edited"), json!({"items":old()}).to_string()).unwrap();
    let edit = call("edit", r#"cp edited "$NOVI_SESSION/transcript.json""#);
    let (out, _) = run(
        dir,
        &["-p", "--json", "--yes", "--resume", "old", "go"],
        vec![complete(vec![edit]), reply("checkpoint"), reply("done")],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let rows: Vec<Value> = std::str::from_utf8(&out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let event = |name: &str| rows.iter().find(|e| e["type"] == name).unwrap();
    assert_eq!(
        event("context_edit")["tokens_after_est"],
        event("compaction_start")["tokens_before"]
    );
}

#[tokio::test]
async fn tool_progress_can_trigger_compaction_without_replaying_the_command() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(dir.join(".novi/config.json"), enabled().to_string()).unwrap();
    let mut first = complete(vec![call("one", "echo once >> log")]);
    first["usage"]["input_tokens"] = json!(1500);
    let (out, req) = run(
        dir,
        &["--yes", &"request ".repeat(200)],
        vec![first, reply("task so far"), reply("finished")],
    )
    .await;
    assert_eq!(out.stdout, b"finished\n");
    assert_eq!(req[1]["tools"], json!([]));
    assert!(req[1]["input"].to_string().contains("<environment>"));
    assert!(!req[2].to_string().contains("<environment>"));
    assert!(req[2]["input"][0].to_string().contains("task so far"));
    assert_eq!(req[2]["input"][1]["call_id"], "one");
    assert_eq!(req[2]["input"][2]["call_id"], "one");
    assert_eq!(fs::read_to_string(dir.join("log")).unwrap(), "once\n");
    let meta = read(&transcript_path(dir).with_file_name("session.json"));
    assert_eq!(meta["input_tokens"], 1560);
    assert_eq!(meta["cost_usd"], 0.03);
    assert_eq!(meta["turns"], 2);
}

#[tokio::test]
async fn json_compaction_reports_commit_or_failure_but_not_private_summary() {
    for mode in ["accepted", "empty", "rejected"] {
        let home = session(enabled(), old());
        let summary = if mode == "empty" {
            complete(vec![])
        } else {
            reply("private compaction summary")
        };
        let validation = if mode == "rejected" {
            json!({"error":{"message":"bad transcript"}})
        } else {
            reply("ok")
        };
        let (out, _) = run(
            home.path(),
            &["-p", "--json", "--resume", "old", "continue"],
            vec![summary, validation],
        )
        .await;
        assert_eq!(out.status.success(), mode != "rejected", "{out:?}");
        let raw = String::from_utf8(out.stdout).unwrap();
        assert!(!raw.contains("private compaction summary"));
        let rows: Vec<Value> = raw
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        let events: Vec<_> = rows
            .iter()
            .filter(|e| e["type"].as_str().unwrap().starts_with("compaction"))
            .collect();
        assert_eq!(
            events.len(),
            if mode == "rejected" { 3 } else { 2 },
            "{raw}"
        );
        assert_eq!(events[0]["type"], "compaction_start");
        if mode != "accepted" {
            let failure = events.last().unwrap();
            assert_eq!(failure["type"], "compaction_failed");
            assert!(failure["error"].is_string());
            assert_eq!(
                failure["stage"],
                if mode == "rejected" {
                    "validation"
                } else {
                    "summary"
                }
            );
        }
        if mode != "empty" {
            let pos = |name: &str| rows.iter().position(|e| e["type"] == name).unwrap();
            assert!(
                pos("compaction_start") < pos("compaction")
                    && pos("compaction") < pos("model_call")
            );
            assert_eq!(events[1]["type"], "compaction");
            assert_eq!(events[1]["tokens_before"], events[0]["tokens_before"]);
            assert!(Path::new(events[1]["archive"].as_str().unwrap()).is_file());
        }
        assert_eq!(
            rows.last().unwrap()["session_usage"]["model_calls"],
            if mode == "rejected" { 1 } else { 2 }
        );
    }
}
