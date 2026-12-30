#[allow(dead_code)]
mod common;
use common::{call, complete, first_task, run_with, text};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

fn report(outcome: &str, summary: &str) -> Value {
    complete(vec![text(
        &json!({"outcome":outcome,"summary":summary}).to_string(),
    )])
}
fn cli(d: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", d)
        .current_dir(d.join("project"))
        .args(["goal", "supervisor"])
        .args(args)
        .arg("--json")
        .output()
        .unwrap()
}
fn api(d: &Path, args: &[&str]) -> Value {
    let out = cli(d, args);
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
fn goal_id(d: &Path) -> String {
    fs::read_dir(d.join(".novi/goals"))
        .unwrap()
        .flatten()
        .find(|e| e.path().join("state.json").is_file())
        .unwrap()
        .file_name()
        .into_string()
        .unwrap()
}

#[tokio::test]
async fn external_steering_is_idempotent_and_read_only_until_resume() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    let project = d.join("project");
    fs::create_dir(&project).unwrap();
    let plan = complete(vec![text(
        r#"{"outcome":"plan","summary":"baseline","tasks":["one","two"]}"#,
    )]);
    let (out, _) = run_with(
        d,
        &["goal", "build it", "--max-iterations", "1"],
        vec![plan],
        |cmd| {
            cmd.current_dir(&project);
        },
    )
    .await;
    assert!(!out.status.success());
    let id = goal_id(d);
    let path = d.join(".novi/goals").join(&id).join("state.json");
    let before = fs::read(&path).unwrap();
    let state = api(d, &["status", &id]);
    assert_eq!(state["schema"], 1);
    assert_eq!(state["goal"], "build it");
    assert_eq!(state["pending"][1]["id"], 2);
    assert!(state.get("binding").is_none());
    let send = [
        "steer",
        &id,
        "prioritize second",
        "--request-id",
        "issue-42",
    ];
    for _ in 0..2 {
        assert_eq!(api(d, &send)["request"]["status"], "queued");
    }
    for invalid in [
        vec!["review", &id, "--request-id", "issue-42"],
        vec!["steer", &id, "other", "--request-id", "issue-42"],
        vec!["steer", &id, "  ", "--request-id", "empty"],
        vec!["review", &id, "--request-id", "../x"],
    ] {
        assert!(!cli(d, &invalid).status.success());
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    let reorder = complete(vec![text(
        r#"{"outcome":"schedule","summary":"start from two","ready":[2]}"#,
    )]);
    let inspect = complete(vec![
        json!({"type":"function_call","name":"read","call_id":"inspect","arguments":"{\"path\":\"result\"}"}),
    ]);
    let (out, r) = run_with(
        d,
        &["goal", "resume", &id, "--max-iterations", "8"],
        vec![
            reorder,
            complete(vec![call("two", "echo two > result")]),
            report("done", "second done"),
            complete(vec![call("one", "echo one >> result")]),
            report("done", "first done"),
            inspect,
            report("approved", "reviewed"),
        ],
        |cmd| {
            cmd.current_dir(&project);
        },
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        fs::read_to_string(project.join("result")).unwrap(),
        "two\none\n"
    );
    assert!(first_task(&r[0]).contains("Goal mode · supervisor"));
    assert!(first_task(&r[0]).contains("prioritize second"));
    assert!(first_task(&r[1]).contains("start from two"));
    assert!(
        !r[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| matches!(t["name"].as_str(), Some("bash" | "edit" | "write")))
    );
    let state = api(d, &["status", &id]);
    assert_eq!(state["status"], "completed");
    assert_eq!(state["requests"].as_array().unwrap().len(), 1);
    assert_eq!(state["requests"][0]["decision"], "schedule");
    assert_eq!(state["requests"][0]["ready"], json!([2]));
    let receipt = api(d, &["status", &id, "--request-id", "issue-42"]);
    assert!(receipt.get("recent").is_none());
    assert_eq!(receipt["request"], state["requests"][0]);
    assert_eq!(api(d, &send)["request"]["status"], "decided");
    assert!(
        !cli(d, &["review", &id, "--request-id", "late"])
            .status
            .success()
    );
}

#[tokio::test]
async fn concurrent_senders_and_stdin_survive_blocking_without_replay() {
    use std::io::Write;
    use std::process::Stdio;
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    let project = d.join("project");
    fs::create_dir(&project).unwrap();
    let plan = complete(vec![text(
        r#"{"outcome":"plan","summary":"baseline","tasks":["one"]}"#,
    )]);
    run_with(
        d,
        &["goal", "build", "--max-iterations", "1"],
        vec![plan],
        |cmd| {
            cmd.current_dir(&project);
        },
    )
    .await;
    let id = goal_id(d);
    let mut child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", d)
        .current_dir(&project)
        .args([
            "goal",
            "supervisor",
            "steer",
            &id,
            "--request-id",
            "first",
            "--stdin",
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all("先确认范围\n再执行".as_bytes())
        .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    std::thread::scope(|scope| {
        for rid in ["x", "y", "x", "z"] {
            let id = &id;
            scope.spawn(move || {
                api(d, &["review", id, "--request-id", rid]);
            });
        }
    });
    let (out, r) = run_with(
        d,
        &["goal", "resume", &id, "--max-iterations", "8"],
        vec![report("blocked", "confirm scope")],
        |cmd| {
            cmd.current_dir(&project);
        },
    )
    .await;
    assert!(!out.status.success());
    assert!(first_task(&r[0]).contains("先确认范围\\n再执行"));
    let state = api(d, &["status", &id]);
    assert_eq!(state["status"], "blocked");
    assert_eq!(state["requests"].as_array().unwrap().len(), 4);
    assert_eq!(state["requests"][0]["decision"], "blocked");
    assert_eq!(state["requests"][1]["status"], "queued");
    let (out, r) = run_with(
        d,
        &["goal", "resume", &id, "--max-iterations", "5"],
        vec![report("continue", "ok"); 3],
        |cmd| {
            cmd.current_dir(&project);
        },
    )
    .await;
    assert!(!out.status.success());
    assert!(
        r.iter()
            .all(|r| first_task(r).contains("Goal mode · supervisor"))
    );
    let state = api(d, &["status", &id]);
    assert_eq!(state["status"], "budget_limit");
    assert!(
        state["requests"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "decided")
    );
}

#[tokio::test]
async fn review_arriving_during_final_check_requires_a_new_audit() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    let project = d.join("project");
    fs::create_dir(&project).unwrap();
    let check = r#"if test -f checked; then for g in "$HOME"/.novi/goals/*/state.json; do g=${g%/*}; "$NOVI_BIN" goal supervisor review "${g##*/}" --request-id final --json; done; else touch checked; fi"#;
    let inspect = || {
        complete(vec![
            json!({"type":"function_call","name":"glob","call_id":"g","arguments":"{\"pattern\":\"*\"}"}),
        ])
    };
    let (out, r) = run_with(
        d,
        &["goal", "build it", "--check", check],
        vec![
            complete(vec![text(
                r#"{"outcome":"plan","summary":"baseline","tasks":["build"]}"#,
            )]),
            complete(vec![call("build", "echo ok > result")]),
            report("done", "done"),
            inspect(),
            report("approved", "stale"),
            report("guide", "double check result"),
            inspect(),
            report("approved", "fresh"),
        ],
        |cmd| {
            cmd.current_dir(&project);
        },
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "fresh");
    assert!(first_task(&r[5]).contains("Goal mode · supervisor"));
    assert!(first_task(&r[6]).contains("double check result"));
    let state = api(d, &["status", &goal_id(d)]);
    assert_eq!(state["requests"][0]["decision"], "guide");
    assert_eq!(state["requests"][0]["summary"], "double check result");
}
