#[allow(dead_code)]
mod common;
use common::{call, complete, run_with, text};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
    time::Duration,
};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn claim(id: &str) -> Value {
    complete(vec![
        json!({"type":"function_call","call_id":id,"name":"goal","arguments":json!({"status":"completed","summary":id}).to_string()}),
    ])
}
fn cli(d: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", d)
        .current_dir(d.join("project"))
        .arg("goal")
        .args(args)
        .arg("--json")
        .output()
        .unwrap()
}
fn api(d: &Path, args: &[&str]) -> Value {
    let o = cli(d, args);
    assert!(o.status.success(), "{o:?}");
    serde_json::from_slice(&o.stdout).unwrap()
}
async fn run(d: &Path, args: &[&str], responses: Vec<Value>) -> (Output, Vec<Value>) {
    fs::create_dir_all(d.join("project")).unwrap();
    run_with(d, args, responses, |cmd| {
        cmd.current_dir(d.join("project"));
    })
    .await
}
fn rows(o: &Output) -> Vec<Value> {
    String::from_utf8(o.stdout.clone())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn steer_stops_the_batch_without_losing_the_prefix() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let steer = r#"echo edited > file; for g in "$HOME"/.novi/goals/*/state.json; do g=${g%/*}; "$NOVI_BIN" goal steer "${g##*/}" 'query only' --command-id s1; done"#;
    let (o, r) = run(
        d,
        &["goal", "fix", "--json"],
        vec![
            complete(vec![
                call("a", "pwd"),
                call("b", steer),
                call("c", "touch forbidden"),
                call("d", "touch bad"),
            ]),
            claim("ok"),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        fs::read_to_string(d.join("project/file")).unwrap(),
        "edited\n"
    );
    assert!(!d.join("project/forbidden").exists() && !d.join("project/bad").exists());
    let items = r[1]["input"].as_array().unwrap();
    assert!(items[0].to_string().contains("query only"));
    let results = items
        .iter()
        .filter(|i| i["type"] == "function_call_output")
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 4);
    assert_eq!(results[2]["call_id"], "c");
    assert_eq!(results[3]["call_id"], "d");
    for result in &results[2..] {
        assert!(result["output"].as_str().unwrap().contains("not run"));
    }
    let events = rows(&o);
    let id = events[0]["goal_id"].as_str().unwrap();
    assert!(events.iter().all(|e| e["goal_id"] == id));
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "control_ack" && e["status"] == "applied")
    );
    assert_eq!(events.last().unwrap()["goal_status"], "completed");
    assert_eq!(events.last().unwrap()["tool_summary"]["requested"], 4);
    assert_eq!(events.last().unwrap()["tool_summary"]["skipped"], 2);
    assert_eq!(
        api(d, &["steer", id, "query only", "--command-id", "s1"])["status"],
        "applied"
    );
    assert!(
        !cli(d, &["steer", id, "other", "--command-id", "s1"])
            .status
            .success()
    );
    assert!(!cli(d, &["review", id]).status.success());
}
#[tokio::test]
async fn review_arriving_during_check_invalidates_completion() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let check = r#"if ! test -f checked; then touch checked; for g in "$HOME"/.novi/goals/*/state.json; do g=${g%/*}; "$NOVI_BIN" goal review "${g##*/}" --command-id audit; done; fi"#;
    let (o, r) = run(
        d,
        &["goal", "fix", "--check", check],
        vec![
            claim("stale"),
            complete(vec![text(r#"{"action":"steer","message":"verify query"}"#)]),
            claim("fresh"),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(o.stdout, b"fresh\n");
    assert_eq!(r[1]["tools"], json!([]));
    assert!(r[2]["input"][0].to_string().contains("verify query"));
    assert_eq!(fs::read_dir(d.join(".novi/sessions")).unwrap().count(), 1);
}
#[tokio::test]
async fn required_review_cannot_execute_or_approve() {
    for bad in [
        complete(vec![call("write", "touch bad")]),
        complete(vec![text(r#"{"action":"approve"}"#)]),
        complete(vec![text(r#"{"action":"continue","message":"pause"}"#)]),
    ] {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let (o, r) = run(
            d,
            &["goal", "review me", "--final-review", "--json"],
            vec![
                claim("candidate"),
                bad,
                claim("fresh"),
                complete(vec![text(r#"{"action":"continue"}"#)]),
            ],
        )
        .await;
        assert!(o.status.success(), "{o:?}");
        assert!(!d.join("project/bad").exists());
        assert_eq!(r[1]["tools"], json!([]));
        assert!(r[2]["input"].to_string().contains("review unavailable"));
        let events = rows(&o);
        let id = events[0]["goal_id"].as_str().unwrap();
        let s = api(d, &["status", id]);
        assert_eq!(s["status"], "completed");
        assert_eq!(s["summary"], "fresh");
        assert_eq!(s["requests"], 4);
        assert_eq!(s["cost_usd"], 0.04);
    }
}
#[tokio::test]
async fn periodic_review_reserves_the_final_slot_and_limit_can_be_raised() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, r) = run(
        d,
        &[
            "goal",
            "fix",
            "--json",
            "--max-reviews",
            "1",
            "--review-every",
            "1",
            "--final-review",
        ],
        vec![
            complete(vec![call("a", "true")]),
            claim("first"),
            complete(vec![text(r#"{"action":"steer","message":"finish test"}"#)]),
            claim("second"),
        ],
    )
    .await;
    assert!(!o.status.success());
    assert_eq!(r[2]["tools"], json!([]));
    let events = rows(&o);
    let id = events[0]["goal_id"].as_str().unwrap();
    assert_eq!(api(d, &["status", id])["reason"], "review_limit");
    let (o, _) = run(
        d,
        &["goal", "resume", id, "--max-reviews", "2"],
        vec![
            claim("third"),
            complete(vec![text(r#"{"action":"continue"}"#)]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
}

#[tokio::test]
async fn offline_review_cannot_spend_a_newly_reserved_final_slot() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &[
            "goal",
            "fix",
            "--json",
            "--max-turns",
            "1",
            "--max-reviews",
            "1",
        ],
        vec![complete(vec![text("progress")])],
    )
    .await;
    let events = rows(&o);
    let id = events[0]["goal_id"].as_str().unwrap();
    assert_eq!(
        api(d, &["review", id, "--command-id", "r"])["status"],
        "queued"
    );
    let args = ["goal", "resume", id, "--max-turns", "4", "--final-review"];
    let (o, _) = run(d, &args, vec![]).await;
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--max-reviews"));
    let state = api(d, &["status", id]);
    assert_eq!(state["reviews"], 0);
    assert_eq!(state["receipts"]["r"]["status"], "queued");

    let review = complete(vec![text(r#"{"action":"continue"}"#)]);
    let (o, _) = run(
        d,
        &[&args[..], &["--max-reviews", "2"]].concat(),
        vec![review.clone(), claim("fresh"), review],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(o.stdout, b"fresh\n");
    assert_eq!(api(d, &["status", id])["reviews"], 2);
}

#[tokio::test]
async fn periodic_review_leaves_requests_for_claim_and_required_review() {
    let dir = tempdir().unwrap();
    let (o, req) = run(
        dir.path(),
        &[
            "goal",
            "fix",
            "--review-every",
            "1",
            "--final-review",
            "--max-turns",
            "3",
        ],
        vec![
            complete(vec![text("progress")]),
            claim("ready"),
            complete(vec![text(r#"{"action":"continue"}"#)]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(o.stdout, b"ready\n");
    assert_eq!(req[2]["tools"], json!([]));
}

#[tokio::test]
async fn periodic_review_is_bounded_and_shares_budget() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let mut replies = vec![];
    for id in ["a", "b", "c"] {
        replies.push(complete(vec![call(id, "true")]));
        replies.push(complete(vec![text(
            r#"{"action":"steer","message":"return to query"}"#,
        )]));
    }
    replies.push(claim("done"));
    let (o, r) = run(
        d,
        &["goal", "fix", "--review-every", "1", "--json"],
        replies,
    )
    .await;
    assert!(o.status.success());
    assert_eq!(r.len(), 7);
    let events = rows(&o);
    let id = events[0]["goal_id"].as_str().unwrap();
    let s = api(d, &["status", id]);
    assert_eq!(s["status"], "completed");
    assert_eq!(s["reviews"], 3);
}

#[tokio::test]
async fn concurrent_offline_senders_are_idempotent_on_resume() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "fix", "--json", "--max-turns", "1"],
        vec![complete(vec![text("progress")])],
    )
    .await;
    let events = rows(&o);
    let id = events[0]["goal_id"].as_str().unwrap();
    std::thread::scope(|scope| {
        for key in ["x", "y", "x", "z"] {
            scope.spawn(move || {
                assert_eq!(
                    api(d, &["steer", id, key, "--command-id", key])["status"],
                    "queued"
                )
            });
        }
    });
    assert_eq!(
        api(d, &["status", id])["receipts"]
            .as_object()
            .unwrap()
            .len(),
        3
    );
    let (o, r) = run(
        d,
        &["goal", "resume", id, "--max-turns", "2"],
        vec![claim("corrected")],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    for key in ["x", "y", "z"] {
        assert_eq!(
            api(d, &["status", id, "--command-id", key])["status"],
            "applied"
        );
        assert_eq!(
            r[0]["input"][0]["content"][0]["text"]
                .as_str()
                .unwrap()
                .matches(&format!("\"{key}\""))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn live_control_handles_pause_resume_and_cancel() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join("project")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"));
    child
        .env_clear()
        .env("HOME", d)
        .env("PATH", "/bin:/usr/bin")
        .env("OPENAI_API_KEY", "unit-secret")
        .env("NOVI_MODEL", "test-model")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .current_dir(d.join("project"))
        .args(["goal", "task", "--control", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = child.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut event = async |kind: &str, status: &str| -> Value {
        loop {
            let line = lines.next_line().await.unwrap().expect("unexpected EOF");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["type"] == kind && (status.is_empty() || v["status"] == status) {
                return v;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(8),async {
        let (mut socket,_)=listener.accept().await.unwrap();common::read_request(&mut socket,Some("Bearer unit-secret")).await;
        input.write_all(b"{\"type\":\"pause\",\"command_id\":\"p\"}\n").await.unwrap();
        let queued=event("control_ack","queued").await;let id=queued["goal_id"].as_str().unwrap();
        let body=complete(vec![call("x","touch forbidden")]).to_string();socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        event("paused","").await;assert!(!d.join("project/forbidden").exists());assert_eq!(api(d,&["status",id])["status"],"paused");
        input.write_all(b"{\"type\":\"steer\",\"command_id\":\"s\",\"text\":\"focus\"}\n{\"type\":\"resume\",\"command_id\":\"r\"}\n").await.unwrap();
        event("resumed","").await;let (mut socket,_)=listener.accept().await.unwrap();let req=common::read_request(&mut socket,Some("Bearer unit-secret")).await;
        assert!(req["input"][0].to_string().contains("focus"));
        input.write_all(b"{\"type\":\"cancel\",\"command_id\":\"cancel1\"}\n").await.unwrap();
        event("result","").await;assert_eq!(child.wait().await.unwrap().code(),Some(130));
        assert_eq!(api(d,&["status",id,"--command-id","cancel1"])["status"],"applied");
    }).await.unwrap();
}
