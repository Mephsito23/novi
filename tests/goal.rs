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

async fn run(d: &Path, args: &[&str], responses: Vec<Value>) -> (Output, Vec<Value>) {
    let project = d.join("project");
    fs::create_dir_all(&project).unwrap();
    run_with(d, args, responses, |cmd| {
        cmd.current_dir(&project);
    })
    .await
}
fn local(d: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", d)
        .current_dir(d.join("project"))
        .args(args)
        .output()
        .unwrap()
}
fn status(d: &Path) -> Value {
    let dir = fs::read_dir(d.join(".novi/goals"))
        .unwrap()
        .flatten()
        .find(|e| e.path().join("state.json").exists())
        .unwrap();
    let id = dir.file_name();
    let out = local(d, &["goal", "status", id.to_str().unwrap(), "--json"]);
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
fn report(outcome: &str, tasks: &[&str]) -> Value {
    complete(vec![text(
        &json!({"outcome":outcome,"summary":format!("{outcome} evidence"),"tasks":tasks})
            .to_string(),
    )])
}
fn read() -> Value {
    complete(vec![
        json!({"type":"function_call","name":"read","call_id":"r","arguments":json!({"path":"result"}).to_string()}),
    ])
}
fn offline_plan() -> Value {
    complete(vec![text(
        r#"{"outcome":"plan","summary":"baseline","tasks":[{"title":"check origin","kind":"verify"},"build offline checker","gated deployment"]}"#,
    )])
}
fn schedule(ids: &[usize]) -> Value {
    complete(vec![text(
        &json!({"outcome":"schedule","summary":"independent work only","ready":ids}).to_string(),
    )])
}

#[tokio::test]
async fn deferred_verification_allows_offline_changes_but_keeps_the_gate() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, r) = run(
        d,
        &["goal", "build", "--max-stagnation", "1"],
        vec![
            offline_plan(),
            complete(vec![call("check", "test -s result")]),
            report("blocked", &[]),
            schedule(&[2]),
            complete(vec![call("change", "echo ok > result")]),
            report("done", &[]),
            schedule(&[1]),
            complete(vec![call("unrelated", "pwd")]),
            report("done", &[]),
        ],
    )
    .await;
    assert!(!o.status.success());
    assert_eq!(
        fs::read_to_string(d.join("project/result")).unwrap(),
        "ok\n"
    );
    assert!(first_task(&r[3]).contains("replanner"));
    assert!(first_task(&r[3]).contains("blocked evidence"));
    assert!(
        !r[3]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| matches!(t["name"].as_str(), Some("bash" | "write" | "edit")))
    );
    let s = status(d);
    assert_eq!(s["status"], "blocked");
    assert_eq!(s["done"], json!(["build offline checker"]));
    assert_eq!(s["pending"], json!(["check origin", "gated deployment"]));
    assert_eq!(s["history"][1]["outcome"], "blocked");
    assert_eq!(s["history"][3]["task_id"], 2);
    assert_eq!(
        s["history"][5]["evidence"]["unresolved"],
        s["history"][1]["evidence"]["unresolved"]
    );
    assert!(
        s["history"][5]["check_error"]
            .as_str()
            .unwrap()
            .contains("Unresolved")
    );
    let (o, _) = run(
        d,
        &["goal", "resume", s["id"].as_str().unwrap()],
        vec![
            complete(vec![call("check", "test -s result")]),
            report("done", &[]),
            complete(vec![call("final", "echo ok > final")]),
            report("done", &[]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(status(d)["status"], "completed");
}

#[tokio::test]
async fn deferred_legacy_resume_schedules_once_and_honors_budget() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "build", "--max-iterations", "2"],
        vec![offline_plan(), report("blocked", &[])],
    )
    .await;
    assert!(!o.status.success());
    let s = status(d);
    assert_eq!(s["status"], "budget_limit");
    let id = s["id"].as_str().unwrap();
    let path = d.join(".novi/goals").join(id).join("state.json");
    let mut legacy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    legacy["status"] = json!("blocked");
    legacy["pending"][0]
        .as_object_mut()
        .unwrap()
        .remove("deferred_at");
    fs::write(&path, legacy.to_string()).unwrap();
    let (o, r) = run(
        d,
        &["goal", "resume", id, "--max-iterations", "4"],
        vec![
            schedule(&[2]),
            complete(vec![call("change", "echo ok > result")]),
            report("done", &[]),
        ],
    )
    .await;
    assert!(!o.status.success());
    assert!(first_task(&r[0]).contains("replanner"));
    let s = status(d);
    assert_eq!(s["status"], "budget_limit");
    assert_eq!(s["milestones"][1]["id"], 1);
    assert_eq!(s["milestones"][1]["deferred_at"], 2);
    let (o, r) = run(
        d,
        &["goal", "resume", id, "--max-iterations", "6"],
        vec![report("blocked", &[])],
    )
    .await;
    assert!(!o.status.success());
    assert!(first_task(&r[0]).contains("replanner"));
    assert_eq!(status(d)["status"], "blocked");
}

#[tokio::test]
async fn deferred_batch_preserves_decision_and_original_evidence_past_recent_history() {
    let dir = tempdir().unwrap();
    let reason = format!("{}need isolated test data", "inventory ".repeat(40));
    let ids = [3, 2, 4, 5, 6];
    let mut replies = vec![
        report("plan", &["live check", "a", "b", "c", "d", "e"]),
        complete(vec![call("check", "test -s missing")]),
        complete(vec![text(
            &json!({"outcome":"blocked","summary":reason}).to_string(),
        )]),
        schedule(&ids),
    ];
    for _ in ids {
        replies.extend([inventory(), report("already_satisfied", &[])]);
    }
    replies.extend([report("resume", &[]), report("blocked", &[])]);
    let (out, r) = run(
        dir.path(),
        &["goal", "offline first", "--max-iterations", "10"],
        replies,
    )
    .await;
    assert!(!out.status.success());
    let s = status(dir.path());
    assert_eq!(s["history"][2]["ready"], json!(ids));
    assert_eq!(s["done"], json!(["b", "a", "c", "d", "e"]));
    assert!(first_task(&r[12]).contains("independent work only"));
    assert_eq!(s["status"], "budget_limit");
    assert_eq!(s["stagnant"], 0);
    for (request, phase) in r[14..].iter().zip(["replanner", "worker"]) {
        let prompt = first_task(request);
        assert!(prompt.starts_with(&format!("Goal mode · {phase}")));
        assert!(
            prompt.contains(&reason),
            "missing original report for {phase}"
        );
        assert!(
            prompt.contains("failed exit 1"),
            "missing failure for {phase}"
        );
    }
    assert_eq!(r.len(), 16);
}

#[tokio::test]
async fn repeated_blockers_stop_even_when_replanner_keeps_retrying() {
    for decision in [report("resume", &[]), schedule(&[1])] {
        let dir = tempdir().unwrap();
        let (out, requests) = run(
            dir.path(),
            &[
                "goal",
                "build",
                "--max-stagnation",
                "2",
                "--max-iterations",
                "6",
            ],
            vec![
                report("plan", &["build"]),
                report("blocked", &[]),
                decision.clone(),
                report("blocked", &[]),
                decision,
                report("blocked", &[]),
            ],
        )
        .await;
        assert!(!out.status.success());
        assert_eq!(requests.len(), 6);
        let s = status(dir.path());
        assert_eq!(s["status"], "blocked");
        assert_eq!(s["stagnant"], 2);
        assert_eq!(s["pending"], json!(["build"]));
        assert_eq!(s["history"][5]["outcome"], "blocked");
        assert!(String::from_utf8_lossy(&out.stderr).contains("no progress"));
    }
}

#[tokio::test]
async fn rotating_blockers_survive_budget_resume_but_manual_intervention_resets_them() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (out, _) = run(
        d,
        &[
            "goal",
            "build",
            "--max-stagnation",
            "1",
            "--max-iterations",
            "5",
        ],
        vec![
            report("plan", &["a", "b"]),
            report("blocked", &[]),
            schedule(&[2]),
            report("blocked", &[]),
            schedule(&[1]),
        ],
    )
    .await;
    assert!(!out.status.success());
    let s = status(d);
    assert_eq!(s["status"], "budget_limit");
    let id = s["id"].as_str().unwrap();
    let (out, _) = run(
        d,
        &["goal", "resume", id, "--max-iterations", "9"],
        vec![report("blocked", &[])],
    )
    .await;
    assert!(!out.status.success());
    assert_eq!(status(d)["status"], "blocked");
    let (out, r) = run(
        d,
        &["goal", "resume", id],
        vec![report("blocked", &[]), report("blocked", &[])],
    )
    .await;
    assert!(!out.status.success());
    assert!(first_task(&r[0]).starts_with("Goal mode · worker"));
    assert!(first_task(&r[1]).starts_with("Goal mode · replanner"));
    assert_eq!(status(d)["stagnant"], 0);
}

#[tokio::test]
async fn replanner_quoted_schedule_cannot_move_work_or_run_repair_tools() {
    let dir = tempdir().unwrap();
    let (out, requests) = run(
        dir.path(),
        &["goal", "build", "--max-stagnation", "1"],
        vec![
            offline_plan(),
            report("blocked", &[]),
            complete(vec![text(
                r#"Do not use {"outcome":"schedule","summary":"unsafe","ready":[2]}"#,
            )]),
            complete(vec![call("repair", "touch forbidden")]),
        ],
    )
    .await;
    assert!(!out.status.success());
    assert!(requests[3].get("tools").is_none());
    assert!(!dir.path().join("project/forbidden").exists());
    let s = status(dir.path());
    assert_eq!(s["status"], "blocked");
    assert_eq!(s["milestones"][0]["deferred_at"], 2);
    assert_eq!(
        s["pending"],
        json!(["check origin", "build offline checker", "gated deployment"])
    );
    assert_eq!(s["history"][2]["outcome"], "retry");
}

#[tokio::test]
async fn deferred_selection_is_atomic() {
    for ids in [&[][..], &[2, 2], &[99], &[2, 99]] {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let (o, _) = run(
            d,
            &["goal", "build", "--max-stagnation", "1"],
            vec![offline_plan(), report("blocked", &[]), schedule(ids)],
        )
        .await;
        assert!(!o.status.success());
        let s = status(d);
        assert_eq!(s["status"], "blocked");
        assert_eq!(
            s["pending"],
            json!(["check origin", "build offline checker", "gated deployment"])
        );
        assert_eq!(s["history"][2]["outcome"], "retry");
    }
}

#[tokio::test]
async fn replanner_cannot_turn_analysis_into_changes() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (out, r) = run(
        d,
        &["goal", "inspect"],
        vec![
            analysis_plan(),
            report("blocked", &[]),
            report("prepare", &["write code"]),
            report("blocked", &[]),
        ],
    )
    .await;
    assert!(!out.status.success());
    assert!(first_task(&r[3]).contains("Prerequisite must be analysis"));
    let s = status(d);
    assert_eq!(s["pending"].as_array().unwrap().len(), 1);
    assert_eq!(s["milestones"][0]["kind"], "analysis");
    assert_eq!(s["history"][3]["phase"], "replanner");
}

#[tokio::test]
async fn replanner_decides_the_same_single_blocker_differently() {
    for proceed in [true, false] {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let mut replies = vec![
            report("plan", &["build"]),
            report("blocked", &[]),
            inventory(),
        ];
        if proceed {
            replies.extend([
                report("resume", &[]),
                complete(vec![call("build", "echo ok > result")]),
                report("done", &[]),
                read(),
                report("approved", &[]),
            ]);
        } else {
            replies.push(complete(vec![text(
                r#"{"outcome":"blocked","summary":"need user input"}"#,
            )]));
        }
        let (out, r) = run(d, &["goal", "implement approved scope"], replies).await;
        let prompt = first_task(&r[2]);
        for part in [
            "replanner",
            "implement approved scope",
            "blocked evidence",
            "build",
        ] {
            assert!(prompt.contains(part));
        }
        let s = status(d);
        assert_eq!(s["history"][2]["phase"], "replanner");
        assert_ne!(s["history"][1]["session"], s["history"][2]["session"]);
        assert_eq!(out.status.success(), proceed, "{out:?}");
        assert_eq!(d.join("project/result").exists(), proceed);
        if proceed {
            assert!(first_task(&r[4]).contains("resume evidence"));
            assert_eq!(s["status"], "completed");
        } else {
            assert_eq!(s["status"], "blocked");
            assert!(String::from_utf8_lossy(&out.stderr).contains("need user input"));
        }
    }
}

#[tokio::test]
async fn replanner_can_insert_a_prerequisite_and_revisit_original_work() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (out, r) = run(
        d,
        &["goal", "build"],
        vec![
            report("blocked", &[]),
            report("resume", &[]),
            report("plan", &["build"]),
            report("blocked", &[]),
            report("prepare", &["create fixture"]),
            complete(vec![call("fixture", "echo ok > fixture")]),
            report("done", &[]),
            report("resume", &[]),
            complete(vec![call("build", "cp fixture result")]),
            report("done", &[]),
            report("blocked", &[]),
            report("resume", &[]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let s = status(d);
    assert_eq!(s["done"], json!(["create fixture", "build"]));
    assert_eq!(s["milestones"][0]["id"], 2);
    assert_eq!(s["milestones"][1]["id"], 1);
    for i in [1, 4, 7, 11] {
        assert!(first_task(&r[i]).contains("replanner"));
    }
    assert!(first_task(&r[12]).contains("reviewer"));
}

#[tokio::test]
async fn independent_audit_can_reopen_work() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (out, requests) = run(
        d,
        &["goal", "build it", "--check", "test -s result"],
        vec![
            report("plan", &["create file"]),
            complete(vec![call("a", "echo first > result")]),
            report("done", &[]),
            read(),
            report("revise", &["include second line"]),
            complete(vec![call("b", "echo second >> result")]),
            report("done", &[]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "approved evidence\n"
    );
    assert_eq!(
        fs::read_to_string(d.join("project/result")).unwrap(),
        "first\nsecond\n"
    );
    for i in [0, 3, 7] {
        assert!(
            !requests[i]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == "bash" || t["name"] == "edit")
        );
    }
    assert!(first_task(&requests[5]).contains("include second line"));
    let s = status(d);
    assert_eq!(s["status"], "completed");
    assert_eq!(s["cost_usd"], 0.09);
    let sessions = s["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["session"].as_str().unwrap())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(sessions.len(), 5);
}
#[tokio::test]
async fn check_failure_is_not_completion_and_stagnation_stops() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, r) = run(
        d,
        &[
            "goal",
            "build",
            "--max-stagnation",
            "2",
            "--check",
            "echo missing; exit 1",
        ],
        vec![
            report("plan", &["fix"]),
            complete(vec![call("a", "true")]),
            report("done", &[]),
            complete(vec![call("b", "true")]),
            report("done", &[]),
        ],
    )
    .await;
    assert!(!o.status.success() && o.stdout.is_empty());
    assert!(first_task(&r[3]).contains("Controller check failed: missing"));
    assert!(first_task(&r[3]).contains("done evidence"));
    let s = status(d);
    assert_eq!(s["status"], "blocked");
    assert_eq!(s["pending"], json!(["fix"]));
    let (o, _) = run(d, &["goal", "resume", s["id"].as_str().unwrap()], vec![]).await;
    assert!(String::from_utf8_lossy(&o.stderr).contains("original --check"));
}
#[tokio::test]
async fn resume_keeps_plan_and_total_budget() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "go", "--max-cost-usd", "0.01"],
        vec![report("plan", &["first"])],
    )
    .await;
    assert!(!o.status.success());
    let s = status(d);
    assert_eq!(s["status"], "budget_limit");
    let id = s["id"].as_str().unwrap();
    let (o, _) = run(d, &["goal", "resume", id], vec![]).await;
    assert!(!o.status.success());
    let (o, r) = run(
        d,
        &["goal", "resume", id, "--max-cost-usd", "0.05"],
        vec![
            complete(vec![call("a", "echo ok > result")]),
            report("done", &[]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert!(first_task(&r[0]).contains("first"));
    assert_eq!(status(d)["cost_usd"], 0.05);
}
#[tokio::test]
async fn pause_happens_at_boundary_and_resume_rechecks_before_approval() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    // Ask the real CLI to pause while its parent is still executing a worker tool.
    let cmd = r#"echo ok > result; for g in "$HOME"/.novi/goals/*/state.json; do g=${g%/*}; "$NOVI_BIN" goal pause "${g##*/}"; done"#;
    let (o, _) = run(
        d,
        &["goal", "build", "--check", "test -s result"],
        vec![
            report("plan", &["create file"]),
            complete(vec![call("pause", cmd)]),
            report("done", &[]),
        ],
    )
    .await;
    assert!(!o.status.success(), "{o:?}");
    let s = status(d);
    assert_eq!(s["status"], "paused", "{o:?}");
    assert_eq!(s["done"], json!(["create file"]));
    fs::write(d.join("project/result"), "").unwrap();
    let (o, _) = run(
        d,
        &[
            "goal",
            "resume",
            s["id"].as_str().unwrap(),
            "--check",
            "test -s result",
            "--max-stagnation",
            "1",
        ],
        vec![read(), report("approved", &[])],
    )
    .await;
    assert!(!o.status.success(), "{o:?}");
    let s = status(d);
    assert_eq!(s["status"], "blocked");
    assert_eq!(s["history"][2]["check_passed"], false);
}
#[tokio::test]
async fn turn_limit_rotates_session_and_does_not_accept_unverified_work() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, r) = run(
        d,
        &["goal", "build", "--max-turns", "2"],
        vec![
            report("plan", &["create result"]),
            complete(vec![call("write", "echo ok > result")]),
            read(),
            read(),
            report("done", &[]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert!(first_task(&r[3]).contains("Session step limit"));
    assert!(first_task(&r[3]).contains("\"changed\":[\"result\"]"));
    assert_eq!(status(d)["history"].as_array().unwrap().len(), 4);
}
#[tokio::test]
async fn restricted_policy_and_stagnation_limit() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::write(
        d.join("policy.json"),
        r#"{"tools":{"read":"allow","write":"allow"}}"#,
    )
    .unwrap();
    let (o, _) = run(
        d,
        &[
            "goal",
            "go",
            "--policy",
            "../policy.json",
            "--check",
            "touch forbidden",
        ],
        vec![],
    )
    .await;
    assert!(!o.status.success() && !d.join("project/forbidden").exists());
    let (o, r) = run(
        d,
        &[
            "goal",
            "go",
            "--policy",
            "../policy.json",
            "--max-stagnation",
            "1",
        ],
        vec![report("plan", &["test"]), report("done", &[])],
    )
    .await;
    assert!(!o.status.success());
    assert_eq!(r[0]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(r[1]["tools"].as_array().unwrap().len(), 2);
    assert_eq!(status(d)["status"], "blocked");
}
#[cfg(unix)]
#[tokio::test]
async fn active_goal_holds_workspace_and_sigterm_marks_uncertain_spend() {
    use std::{process::Stdio, time::Duration};
    use tokio::{net::TcpListener, time::timeout};
    let dir = tempdir().unwrap();
    let d = dir.path();
    let project = d.join("project");
    fs::create_dir(&project).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"));
    cmd.env_clear()
        .env("HOME", d)
        .env("OPENAI_API_KEY", "unit-secret")
        .env("NOVI_MODEL", "test-model")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .current_dir(&project)
        .args(["goal", "build", "--max-cost-usd", "1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().unwrap();
    let (mut socket, _) = timeout(Duration::from_secs(10), listener.accept())
        .await
        .unwrap()
        .unwrap();
    timeout(
        Duration::from_secs(10),
        common::read_request(&mut socket, Some("Bearer unit-secret")),
    )
    .await
    .unwrap();
    let o = timeout(Duration::from_secs(10), cmd.output())
        .await
        .unwrap()
        .unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("another goal"));
    assert_eq!(status(d)["status"], "running");
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child.id().unwrap() as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    let o = timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(o.status.code(), Some(130));
    let s = status(d);
    assert_eq!(s["status"], "interrupted");
    assert!(s["cost_usd"].is_null());
    let mut resume = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"));
    resume
        .env_clear()
        .env("HOME", d)
        .env("OPENAI_API_KEY", "unit-secret")
        .env("NOVI_MODEL", "test-model")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .current_dir(&project)
        .args([
            "goal",
            "resume",
            s["id"].as_str().unwrap(),
            "--ack-interrupted",
        ])
        .kill_on_drop(true);
    let o = timeout(Duration::from_secs(10), resume.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        !o.status.success()
            && String::from_utf8_lossy(&o.stderr).contains("past spending is unknown")
    );
}
#[tokio::test]
async fn fixed_failures_can_pass_after_reverification() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, r) = run(
        d,
        &["goal", "build"],
        vec![
            report("plan", &["create result"]),
            complete(vec![
                call("bad", "test -s result"),
                call("change", "echo ok > result"),
            ]),
            report("done", &[]),
            complete(vec![call("fixed", "test -s result")]),
            report("done", &[]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert!(first_task(&r[3]).contains("Unresolved tool failures"));
    let s = status(d);
    assert_eq!(s["history"][2]["evidence"]["unresolved"], json!({}));
}
#[tokio::test]
async fn useful_rotations_do_not_count_as_stalls() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let mut replies = vec![report("plan", &["create result"])];
    for i in 0..4 {
        replies.extend([
            complete(vec![call("append", &format!("echo {i} >> result"))]),
            read(),
        ]);
    }
    replies.extend([read(), report("done", &[]), read(), report("approved", &[])]);
    let (o, _) = run(
        d,
        &["goal", "build", "--max-turns", "2", "--max-stagnation", "1"],
        replies,
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        fs::read_to_string(d.join("project/result")).unwrap(),
        "0\n1\n2\n3\n"
    );
}
#[tokio::test]
async fn timed_out_tool_stops_before_the_rest_of_the_batch() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let timed = json!({"type":"function_call","name":"bash","call_id":"a","arguments":json!({"command":"sleep 30","timeout_s":1}).to_string()});
    let (o, _) = run(
        d,
        &["goal", "go"],
        vec![
            report("plan", &["start"]),
            complete(vec![timed, call("b", "touch forbidden")]),
        ],
    )
    .await;
    assert!(!o.status.success() && !d.join("project/forbidden").exists());
    assert!(String::from_utf8_lossy(&o.stderr).contains("uncertain tool outcome"));
    assert_eq!(status(d)["status"], "interrupted");
}
#[tokio::test]
async fn total_timeout_stops_work_and_requires_an_increased_budget() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "go", "--max-runtime", "2"],
        vec![
            report("plan", &["build"]),
            complete(vec![call("a", "sleep 30; touch forbidden")]),
        ],
    )
    .await;
    assert!(!o.status.success() && !d.join("project/forbidden").exists());
    let s = status(d);
    assert_eq!(s["status"], "interrupted");
    let (o, _) = run(
        d,
        &[
            "goal",
            "resume",
            s["id"].as_str().unwrap(),
            "--ack-interrupted",
        ],
        vec![],
    )
    .await;
    assert!(String::from_utf8_lossy(&o.stderr).contains("budget exhausted"));
}
#[tokio::test]
async fn older_checkpoint_resumes_with_higher_iteration_limit_and_native_edits() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "go", "--max-iterations", "1"],
        vec![report("plan", &["write result"])],
    )
    .await;
    assert!(!o.status.success());
    let s = status(d);
    let id = s["id"].as_str().unwrap();
    let file = d.join(".novi/goals").join(id).join("state.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    saved["pending"] = json!(["write result"]);
    for k in ["evidence", "outcome", "task_id", "check_error"] {
        saved["history"][0].as_object_mut().unwrap().remove(k);
    }
    fs::write(file, saved.to_string()).unwrap();
    fs::write(
        d.join("policy.json"),
        r#"{"tools":{"read":"allow","write":"allow"}}"#,
    )
    .unwrap();
    let write = json!({"type":"function_call","name":"write","call_id":"write","arguments":json!({"path":"result","content":"ok"}).to_string()});
    let (o, r) = run(
        d,
        &[
            "goal",
            "resume",
            id,
            "--policy",
            "../policy.json",
            "--max-iterations",
            "3",
        ],
        vec![
            complete(vec![write]),
            report("done", &[]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert!(first_task(&r[2]).contains("\"changed\":[\"result\"]"));
    assert_eq!(status(d)["milestones"][0]["id"], 1);
}
#[tokio::test]
async fn repeated_reviews_stop_even_if_the_title_changes() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let mut replies = vec![report("plan", &["create file"])];
    for i in 0..2 {
        let revise = json!({"outcome":"revise","summary":"missing requirement","tasks":[{"id":1,"title":format!("rename {i}")}]});
        replies.extend([
            complete(vec![call("append", &format!("echo {i} >> result"))]),
            report("done", &[]),
            read(),
            complete(vec![text(&revise.to_string())]),
        ]);
    }
    let (o, _) = run(
        d,
        &[
            "goal",
            "go",
            "--max-stagnation",
            "2",
            "--max-iterations",
            "5",
        ],
        replies,
    )
    .await;
    assert!(!o.status.success());
    let s = status(d);
    assert_eq!(s["status"], "blocked");
    assert_eq!(s["pending"], json!(["rename 1"]));
    assert_eq!(s["done"], json!([]));
}
#[tokio::test]
async fn pause_does_not_erase_previous_stalls() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let cmd = r#"for g in "$HOME"/.novi/goals/*/state.json; do g=${g%/*}; "$NOVI_BIN" goal pause "${g##*/}"; done"#;
    let (o, _) = run(
        d,
        &[
            "goal",
            "build",
            "--max-stagnation",
            "2",
            "--max-iterations",
            "3",
        ],
        vec![
            report("plan", &["fix"]),
            complete(vec![call("pause", cmd)]),
            report("retry", &[]),
        ],
    )
    .await;
    assert!(!o.status.success());
    let s = status(d);
    assert_eq!(s["status"], "paused");
    let (o, _) = run(
        d,
        &["goal", "resume", s["id"].as_str().unwrap()],
        vec![report("retry", &[])],
    )
    .await;
    assert!(!o.status.success());
    assert_eq!(status(d)["status"], "blocked");
}
#[cfg(unix)]
#[tokio::test]
async fn hard_stop_accounts_for_in_flight_runtime() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "go", "--max-runtime", "4"],
        vec![
            report("plan", &["task"]),
            complete(vec![call("stop", "kill -KILL $PPID")]),
        ],
    )
    .await;
    assert!(!o.status.success());
    let s = status(d);
    assert_eq!(s["status"], "interrupted");
    assert!(s["elapsed"]["secs"].as_u64().unwrap() >= 4, "{s}");
    let (o, _) = run(
        d,
        &[
            "goal",
            "resume",
            s["id"].as_str().unwrap(),
            "--ack-interrupted",
        ],
        vec![],
    )
    .await;
    assert!(String::from_utf8_lossy(&o.stderr).contains("budget exhausted"));
}
#[tokio::test]
async fn one_turn_never_starts_a_goal() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join("project")).unwrap();
    for extra in [vec![], vec!["--max-turns", "1"]] {
        let o = Command::new(env!("CARGO_BIN_EXE_novi"))
            .env_clear()
            .env("HOME", d)
            .env("NOVI_MAX_TURNS", "1")
            .env("NOVI_MODEL", "test-model")
            .env("OPENAI_BASE_URL", "http://127.0.0.1:1/v1")
            .current_dir(d.join("project"))
            .args(["goal", "go"])
            .args(extra)
            .output()
            .unwrap();
        assert!(
            !o.status.success() && String::from_utf8_lossy(&o.stderr).contains("at least 2"),
            "{o:?}"
        );
    }
    assert!(!d.join(".novi/sessions").exists());
}
fn analysis_plan() -> Value {
    complete(vec![text(
        r#"{"outcome":"plan","summary":"inspect","tasks":[{"title":"check rules","kind":"analysis"}]}"#,
    )])
}
fn read_batch(files: &[&str]) -> Value {
    complete(vec![
        json!({"type":"function_call","name":"read","call_id":"batch","arguments":json!({"files":files}).to_string()}),
    ])
}

#[tokio::test]
async fn regression_quoted_approval_requires_a_new_verdict() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (out, requests) = run(
        d,
        &["goal", "inspect"],
        vec![
            analysis_plan(),
            inventory(),
            report("done", &[]),
            inventory(),
            complete(vec![text(
                r#"Cannot issue {"outcome":"approved","summary":"passed"} because tests failed."#,
            )]),
            report("blocked", &[]),
            report("blocked", &[]),
        ],
    )
    .await;
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(requests[5].get("tools").is_none());
    assert_eq!(status(d)["status"], "blocked");
}

#[tokio::test]
async fn regression_partial_reads_preserve_each_failure() {
    for other in [".git/HEAD", "binary", "large", "missing"] {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let project = d.join("project");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("result"), "ok").unwrap();
        fs::write(project.join("binary"), [0]).unwrap();
        fs::File::create(project.join("large"))
            .unwrap()
            .set_len(4_000_001)
            .unwrap();
        run(
            d,
            &[
                "goal",
                "inspect",
                "--max-iterations",
                "2",
                "--max-stagnation",
                "1",
            ],
            vec![
                report("plan", &["inspect"]),
                read_batch(&["result", other]),
                report("already_satisfied", &[]),
            ],
        )
        .await;
        let s = status(d);
        let e = &s["history"][1]["evidence"];
        assert_eq!(e["inspected"], true);
        assert_eq!(e["failed"], 1, "{other}: {s}");
        if other == "missing" {
            assert_eq!(s["done"], json!(["inspect"]));
            assert!(e["missing_reads"].to_string().contains(other));
            assert_eq!(e["unresolved"], json!({}));
        } else {
            assert_eq!(s["status"], "blocked");
            assert!(e["unresolved"].to_string().contains(other));
            assert!(!e["unresolved"].to_string().contains("result"));
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn regression_first_checkpoint_keeps_inherited_failures() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (out, _) = run(
        d,
        &["goal", "inspect"],
        vec![
            report("plan", &["check"]),
            complete(vec![call("bad", "false")]),
            report("retry", &[]),
            complete(vec![call("stop", "kill -KILL $PPID")]),
        ],
    )
    .await;
    assert!(!out.status.success());
    let s = status(d);
    assert_eq!(s["status"], "interrupted");
    let previous = &s["history"][1]["evidence"]["unresolved"];
    assert!(previous.to_string().contains("false"));
    assert_eq!(&s["history"][2]["evidence"]["unresolved"], previous);
    let (out, _) = run(
        d,
        &[
            "goal",
            "resume",
            s["id"].as_str().unwrap(),
            "--ack-interrupted",
            "--max-stagnation",
            "1",
        ],
        vec![inventory(), report("already_satisfied", &[])],
    )
    .await;
    assert!(!out.status.success());
    assert_eq!(status(d)["status"], "blocked");
}

#[tokio::test]
async fn regression_completed_bash_survives_request_failure() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (out, _) = run(
        d,
        &["goal", "write once"],
        vec![
            report("plan", &["create result"]),
            complete(vec![call("write", "echo once >> result")]),
            json!({"error":{"message":"bad request"}}),
        ],
    )
    .await;
    assert!(String::from_utf8_lossy(&out.stderr).contains("HTTP 400"));
    let s = status(d);
    assert_eq!(s["status"], "interrupted");
    assert_eq!(s["history"][1]["evidence"]["changed"], json!(["result"]));
    let (out, _) = run(
        d,
        &[
            "goal",
            "resume",
            s["id"].as_str().unwrap(),
            "--ack-interrupted",
        ],
        vec![
            read(),
            report("already_satisfied", &[]),
            read(),
            report("done", &[]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert!(
        status(d)["history"][2]["check_error"]
            .as_str()
            .unwrap()
            .contains("unchanged")
    );
    assert_eq!(
        fs::read_to_string(d.join("project/result")).unwrap(),
        "once\n"
    );
}

#[tokio::test]
async fn regression_more_than_sixteen_failures_can_be_reverified() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let reads = |range: std::ops::Range<usize>| {
        complete(
            range
                .map(|i| {
                    json!({
                        "type":"function_call", "name":"read", "call_id":format!("read{i}"),
                        "arguments":json!({"path":format!("file{i}")}).to_string()
                    })
                })
                .collect(),
        )
    };
    let project = d.join("project");
    fs::create_dir(&project).unwrap();
    for i in 0..17 {
        fs::write(project.join(format!("file{i}")), [0]).unwrap();
    }
    run(
        d,
        &["goal", "inspect", "--max-iterations", "2"],
        vec![
            report("plan", &["inspect"]),
            reads(0..17),
            report("retry", &[]),
        ],
    )
    .await;
    let s = status(d);
    assert_eq!(s["history"][1]["evidence"]["failed"], 17);
    for i in 0..17 {
        fs::write(project.join(format!("file{i}")), "ok").unwrap();
    }
    assert_eq!(
        s["history"][1]["evidence"]["unresolved"]
            .as_object()
            .unwrap()
            .len(),
        17
    );
    let (out, requests) = run(
        d,
        &[
            "goal",
            "resume",
            s["id"].as_str().unwrap(),
            "--max-iterations",
            "5",
        ],
        vec![
            reads(0..16),
            report("already_satisfied", &[]),
            reads(16..17),
            report("already_satisfied", &[]),
            inventory(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let s = status(d);
    assert!(first_task(&requests[0]).contains("\"more_failures\":1"));
    assert_eq!(s["history"][2]["outcome"], "retry");
    assert_eq!(s["history"][3]["evidence"]["unresolved"], json!({}));
}

#[tokio::test]
async fn partial_batch_failure_can_be_retried_as_a_single_read() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let project = d.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("other"), "ok").unwrap();
    fs::write(project.join("result"), [0]).unwrap();
    run(
        d,
        &["goal", "inspect", "--max-stagnation", "1"],
        vec![
            analysis_plan(),
            read_batch(&["other", "result", "absent"]),
            report("done", &[]),
        ],
    )
    .await;
    let s = status(d);
    assert_eq!(s["status"], "blocked");
    let e = &s["history"][1]["evidence"];
    assert_eq!(e["unresolved"].as_object().unwrap().len(), 1);
    assert!(e["missing_reads"].to_string().contains("absent"));
    fs::write(project.join("result"), "ok").unwrap();
    let (out, _) = run(
        d,
        &["goal", "resume", s["id"].as_str().unwrap()],
        vec![
            read(),
            report("done", &[]),
            inventory(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
}

#[tokio::test]
async fn failed_repairs_keep_the_original_summary_and_evidence() {
    for (reply, expected, cost) in [
        (complete(vec![]), "blocked", json!(0.04)),
        (
            json!({"error":{"message":"request rejected"}}),
            "interrupted",
            json!(0.03),
        ),
        (json!({"mock_stall":true}), "interrupted", Value::Null),
    ] {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let (out, requests) = run(
            d,
            &[
                "goal",
                "inspect",
                "--max-stagnation",
                "1",
                "--max-runtime",
                "2",
            ],
            vec![
                analysis_plan(),
                inventory(),
                complete(vec![text("Partial findings")]),
                reply,
            ],
        )
        .await;
        assert!(!out.status.success());
        assert!(requests[3].get("tools").is_none());
        let s = status(d);
        assert_eq!(s["status"], expected, "{out:?}");
        assert_eq!(s["cost_usd"], cost);
        assert_eq!(s["history"][1]["summary"], "Partial findings");
        assert_eq!(s["history"][1]["evidence"]["succeeded"], 1);
        assert!(
            s["history"][1]["check_error"]
                .as_str()
                .unwrap()
                .contains("Invalid report")
        );
    }
}

#[tokio::test]
async fn verify_analysis_rejects_other_kinds_and_states() {
    for (replies, expected) in [
        (
            vec![
                report("plan", &["change"]),
                report("blocked", &[]),
                report("blocked", &[]),
            ],
            "blocked",
        ),
        (vec![analysis_plan(), report("retry", &[])], "budget_limit"),
        (
            vec![
                analysis_plan(),
                inventory(),
                report("done", &[]),
                inventory(),
                report("approved", &[]),
            ],
            "completed",
        ),
    ] {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let limit = if expected == "budget_limit" { "2" } else { "3" };
        run(d, &["goal", "inspect", "--max-iterations", limit], replies).await;
        let before = status(d);
        assert_eq!(before["status"], expected);
        let (out, _) = run(
            d,
            &[
                "goal",
                "resume",
                before["id"].as_str().unwrap(),
                "--max-iterations",
                "4",
                "--verify-analysis",
            ],
            vec![],
        )
        .await;
        assert!(!out.status.success());
        assert_eq!(status(d), before);
    }
}

#[tokio::test]
async fn missing_read_probes_are_findings_and_not_successes() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join("project")).unwrap();
    fs::write(d.join("project/result"), "ok").unwrap();
    let (o, r) = run(
        d,
        &["goal", "inventory", "--max-stagnation", "1"],
        vec![
            analysis_plan(),
            read_batch(&["AGENTS.md", "reference/PROJECT_RULES.md"]),
            read(),
            report("done", &[]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    let s = status(d);
    let e = &s["history"][1]["evidence"];
    assert_eq!(e["succeeded"], 1);
    assert_eq!(e["failed"], 1);
    assert_eq!(e["unresolved"], json!({}));
    assert!(first_task(&r[4]).contains("AGENTS.md"));
    assert!(first_task(&r[4]).contains("not found"));
}

#[tokio::test]
async fn missing_only_and_restricted_reads_do_not_pass_analysis() {
    for (files, why) in [
        (vec!["absent"], "No successful tool evidence"),
        (vec!["absent", ".git/HEAD"], "Unresolved tool failures"),
    ] {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let mut replies = vec![analysis_plan(), read_batch(&files)];
        if files.len() > 1 {
            replies.push(inventory());
        }
        replies.push(report("done", &[]));
        let (o, _) = run(d, &["goal", "inventory", "--max-stagnation", "1"], replies).await;
        assert!(!o.status.success());
        let s = status(d);
        assert_eq!(s["status"], "blocked");
        assert!(
            s["history"][1]["check_error"]
                .as_str()
                .unwrap()
                .contains(why)
        );
        if files.len() > 1 {
            assert!(String::from_utf8_lossy(&o.stderr).contains(".git/HEAD"));
        }
    }
}

#[tokio::test]
async fn legacy_analysis_resumes_after_stale_batch_read_failures() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "inventory", "--max-stagnation", "1"],
        vec![analysis_plan(), inventory(), report("retry", &[])],
    )
    .await;
    assert!(!o.status.success());
    let mut s = status(d);
    let id = s["id"].as_str().unwrap().to_owned();
    let file = d.join(".novi/goals").join(&id).join("state.json");
    s = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let entry = &mut s["history"][1];
    assert_eq!(entry["task_kind"], "analysis");
    entry["evidence"]["unresolved"] = json!({"old1":"read ", "old2":"read "});
    entry["check_error"] =
        json!("Unresolved tool failures: retry the failed operation and verify the fix.");
    fs::write(file, s.to_string()).unwrap();
    let (o, _) = run(
        d,
        &["goal", "resume", &id],
        vec![
            inventory(),
            report("done", &[]),
            inventory(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    let s = status(d);
    assert_eq!(s["history"][1]["evidence"]["unresolved"]["old1"], "read ");
    assert_eq!(s["history"][2]["evidence"]["unresolved"], json!({}));
}

#[tokio::test]
async fn mixed_failure_needs_reverification_even_after_a_successful_read() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, r) = run(
        d,
        &["goal", "modify result", "--max-iterations", "3"],
        vec![
            report("plan", &["modify result"]),
            complete(vec![call("a", "echo ok > result"), call("b", "exit 1")]),
            read(),
            report("done", &[]),
            read(),
            report("done", &[]),
        ],
    )
    .await;
    assert!(!o.status.success());
    assert!(first_task(&r[4]).contains("worker"));
    let s = status(d);
    assert_eq!(s["pending"], json!(["modify result"]));
    assert_eq!(s["status"], "budget_limit");
    assert_eq!(s["history"][1]["evidence"]["failed"], 1);
    assert_eq!(s["history"][1]["summary"], "done evidence");
    assert!(
        s["history"][2]["check_error"]
            .as_str()
            .unwrap()
            .contains("bash exit")
    );
}
#[tokio::test]
async fn unchanged_files_cannot_complete_a_change_task() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "modify", "--max-iterations", "2"],
        vec![
            report("plan", &["modify"]),
            complete(vec![call("a", "true")]),
            report("done", &[]),
        ],
    )
    .await;
    assert!(!o.status.success());
    assert_eq!(status(d)["pending"], json!(["modify"]));
}
#[tokio::test]
async fn already_satisfied_preserves_files_and_still_requires_check_and_review() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join("project")).unwrap();
    let path = d.join("project/result");
    fs::write(&path, "ok").unwrap();
    let (o, requests) = run(
        d,
        &["goal", "ensure result is ok", "--check", "test -s result"],
        vec![
            report("plan", &["ensure result"]),
            read(),
            report("already_satisfied", &[]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(requests.len(), 5);
    assert!(first_task(&requests[1]).contains("already_satisfied"));
    assert!(first_task(&requests[3]).contains("Independent read-only"));
    let s = status(d);
    let worker = &s["history"][1];
    assert_eq!(worker["outcome"], "already_satisfied");
    assert_eq!(worker["evidence"]["changed"], json!([]));
    assert_eq!(worker["check_passed"], true);
    assert_eq!(s["history"][2]["check_passed"], true);
    assert_eq!(fs::read_to_string(path).unwrap(), "ok");
}

#[tokio::test]
async fn already_satisfied_cannot_bypass_evidence_or_failed_checks() {
    let plan = report("plan", &["ensure result"]);
    for (start, calls, check, expected) in [
        (plan.clone(), vec![], "true", "No successful tool evidence"),
        (
            plan.clone(),
            vec![complete(vec![call("noop", "true")])],
            "true",
            "native inspection",
        ),
        (
            plan.clone(),
            vec![read()],
            "false",
            "Controller check failed",
        ),
        (
            plan.clone(),
            vec![read(), complete(vec![call("fail", "false")])],
            "true",
            "Unresolved tool failures",
        ),
        (
            plan,
            vec![
                read(),
                complete(vec![call("write", "echo changed >> result")]),
            ],
            "true",
            "unchanged",
        ),
        (analysis_plan(), vec![read()], "true", "change milestone"),
    ] {
        let dir = tempdir().unwrap();
        let d = dir.path();
        fs::create_dir(d.join("project")).unwrap();
        fs::write(d.join("project/result"), "ok").unwrap();
        let mut replies = vec![start];
        replies.extend(calls);
        replies.push(report("already_satisfied", &[]));
        let (o, _) = run(
            d,
            &[
                "goal",
                "ensure result",
                "--check",
                check,
                "--max-stagnation",
                "1",
            ],
            replies,
        )
        .await;
        assert!(!o.status.success());
        let s = status(d);
        assert_eq!(s["done"], json!([]));
        assert_eq!(s["status"], "blocked");
        assert!(
            s["history"][1]["check_error"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{s}"
        );
    }
}

#[tokio::test]
async fn analysis_can_finish_and_reopen_by_id_after_a_renamed_review() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join("project")).unwrap();
    fs::write(d.join("project/result"), "ok").unwrap();
    let (o,r)=run(d,&["goal","inspect"],vec![
        complete(vec![text(r#"{"outcome":"plan","summary":"initial","tasks":[{"title":"inspect result","kind":"analysis"}]}"#)]),
        read(),report("done",&[]),read(),complete(vec![text(r#"{"outcome":"revise","summary":"recheck","tasks":[{"id":1,"title":"verify again"}]}"#)]),
        read(),report("done",&[]),read(),report("approved",&[])]).await;
    assert!(o.status.success(), "{o:?}");
    assert!(first_task(&r[5]).contains("verify again"));
    let s = status(d);
    assert_eq!(s["done"], json!(["verify again"]));
    assert_eq!(s["history"][3]["task_id"], 1);
    assert_eq!(s["stagnant"], 0);
}
#[tokio::test]
async fn wrapped_reports_need_no_extra_model_call() {
    let dir = tempdir().unwrap();
    let plan =
        r#"{"outcome":"plan","summary":"keep {API}","tasks":[{"title":"build","kind":"change"}]}"#;
    let (o, _) = run(
        dir.path(),
        &["goal", "build", "--max-stagnation", "1"],
        vec![
            complete(vec![text(&format!(
                "计划如下：\n```JSON\n{plan}\n```\n以上。"
            ))]),
            complete(vec![call("a", "echo ok > result")]),
            complete(vec![text(
                r#"Report: {"outcome":"done","summary":"saved"} (verified)"#,
            )]),
            read(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    assert_eq!(status(dir.path())["cost_usd"], 0.05);
}

#[tokio::test]
async fn repair_keeps_original_session_evidence_and_budgets() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join(".novi")).unwrap();
    fs::write(
        dir.path().join(".novi/config.json"),
        r#"{"hooks":{"on_session_start":"echo start >> ../hooks","post_turn":"echo end >> ../hooks"}}"#,
    ).unwrap();
    let (o, r) = run(
        dir.path(),
        &[
            "goal",
            "build",
            "--max-stagnation",
            "1",
            "--max-iterations",
            "3",
            "--check",
            "test -s result",
        ],
        vec![
            complete(vec![text("Plan: write result, preserve API")]),
            report("plan", &["write result"]),
            complete(vec![call("a", "echo once >> result")]),
            complete(vec![text(r#"{"outcome":"done"}"#)]),
            report("done", &[]),
            read(),
            complete(vec![text("Verified result")]),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    for i in [1, 4, 7] {
        assert!(r[i].get("tools").is_none());
        assert_eq!(first_task(&r[i]), first_task(&r[i - 1]));
    }
    assert!(r[1]["input"].to_string().contains("preserve API"));
    assert!(
        r[4]["input"]
            .to_string()
            .contains("missing field `summary`")
    );
    let s = status(dir.path());
    assert_eq!(s["history"].as_array().unwrap().len(), 3);
    assert_eq!(s["history"][1]["evidence"]["succeeded"], 1);
    assert_eq!(s["history"][1]["check_passed"], true);
    assert_eq!(s["cost_usd"], 0.08);
    // Only the original worker turn runs hooks, never read-only sessions or format repair.
    assert_eq!(
        fs::read_to_string(dir.path().join("hooks")).unwrap(),
        "start\nend\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("project/result")).unwrap(),
        "once\n"
    );
}

#[tokio::test]
async fn ambiguous_report_does_not_approve_or_replay_tools() {
    let dir = tempdir().unwrap();
    let (o, r) = run(
        dir.path(),
        &[
            "goal",
            "build",
            "--max-iterations",
            "2",
            "--max-stagnation",
            "1",
        ],
        vec![
            report("plan", &["write result"]),
            complete(vec![call("a", "echo once >> result")]),
            complete(vec![text(
                r#"{"outcome":"done","summary":"first"} {"outcome":"blocked","summary":"second"}"#,
            )]),
            complete(vec![call("b", "touch forbidden")]),
        ],
    )
    .await;
    assert!(!o.status.success());
    assert!(r[3].get("tools").is_none());
    assert!(!dir.path().join("project/forbidden").exists());
    let s = status(dir.path());
    assert_eq!(s["status"], "blocked");
    assert_eq!(s["history"][1]["evidence"]["succeeded"], 1);
    assert_eq!(s["done"], json!([]));
}

#[tokio::test]
async fn invalid_report_retains_redacted_work_and_counts_one_stall() {
    let dir = tempdir().unwrap();
    let (o, _) = run(
        dir.path(),
        &["goal", "plan", "--max-stagnation", "1"],
        vec![
            complete(vec![text("Keep legacy exports. unit-secret")]),
            complete(vec![text(
                r#"{"outcome":"plan","summary":"   ","tasks":["wrong"]}"#,
            )]),
        ],
    )
    .await;
    assert!(!o.status.success());
    let s = status(dir.path());
    assert_eq!(s["status"], "blocked");
    assert_eq!(s["stagnant"], 1);
    assert_eq!(
        s["history"][0]["summary"],
        "Keep legacy exports. [redacted]"
    );
    assert!(
        s["history"][0]["check_error"]
            .as_str()
            .unwrap()
            .contains("summary")
    );
    assert!(!s.to_string().contains("unit-secret"));
    assert!(!String::from_utf8_lossy(&o.stderr).contains("In progress at last checkpoint"));
}

#[tokio::test]
async fn repair_respects_the_cost_cap() {
    let dir = tempdir().unwrap();
    let (o, _) = run(
        dir.path(),
        &["goal", "plan", "--max-cost-usd", "0.01"],
        vec![complete(vec![text("Partial plan")])],
    )
    .await;
    assert!(!o.status.success());
    let s = status(dir.path());
    assert_eq!(s["status"], "budget_limit");
    assert_eq!(s["cost_usd"], 0.01);
    assert_eq!(s["history"][0]["summary"], "Partial plan");
}

#[cfg(unix)]
mod probe_rechecks {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const BAD: &str = "node <<'NODE'\nconst core = require('browser-core/lib/bundle'); core.registry.findExecutable('headless-shell');\nNODE";
    const FIXED: &str = "node <<'NODE'\nconst core = require('browser-core/lib/bundle'); console.log(core.registry.registry.findExecutable('headless-shell'));\nNODE";
    const ALTERNATIVE: &str =
        "node -e 'const fs = require(\"node:fs\"); console.log(fs.statSync(\"headless-shell\"))'";
    const DYNAMIC: &str = "node <<'NODE'\nconst core=require('browser-core/lib/bundle'); const pkg=path.dirname(require.resolve('browser-core/package.json')); const list=JSON.parse(fs.readFileSync(path.join(pkg,'browsers.json'))); for(const b of list) {const exe=core.registry?.findExecutable(b.name); fs.accessSync(exe.executablePath(),fs.constants.X_OK)}\nNODE";
    const DYNAMIC_FIXED: &str = "node <<'NODE'\nconst {registry}=require('browser-core/lib/bundle').registry; const list=require('./node_modules/browser-core/browsers.json'); for(const name of ['headless-shell','ffmpeg']) {const exe=registry.findExecutable(name); fs.accessSync(exe.executablePath(),fs.constants.X_OK)}\nNODE";
    const PUBLIC_API: &str = r#"node -e 'const pw=require("browser"); const list=JSON.parse(fs.readFileSync(p.join(p.dirname(require.resolve("browser-core/package.json")),"browsers.json"))); for(const b of list) fs.accessSync(pw[b.name].executablePath(),fs.constants.X_OK)'"#;
    fn plan() -> Value {
        complete(vec![text(
            r#"{"outcome":"plan","summary":"inspect","tasks":[{"title":"check browser installation","kind":"verify"}]}"#,
        )])
    }
    async fn verify(d: &Path, args: &[&str], replies: Vec<Value>) -> (Output, Vec<Value>) {
        let project = d.join("project");
        fs::create_dir_all(&project).unwrap();
        // Exercise the actual Bash and journal paths without depending on a Node installation.
        let node = d.join("node");
        fs::write(&node, r#"#!/bin/sh
if [ "$1" = -e ]; then src=$2; else src=$(cat); fi
case "$src" in
  *core.registry.findExecutable*|*core.registry\?.findExecutable*) echo 'TypeError: core.registry.findExecutable is not a function' >&2; exit 1;;
  *assert.fail*) echo 'AssertionError: missing headless-shell' >&2; exit 1;;
  *headless-shell*) echo 'headless-shell installed and executable';;
  *) echo 'other probe';;
esac
"#).unwrap();
        fs::set_permissions(&node, fs::Permissions::from_mode(0o700)).unwrap();
        run_with(d, args, replies, |cmd| {
            cmd.current_dir(project)
                .env("PATH", format!("{}:/bin:/usr/bin", d.display()));
        })
        .await
    }

    const BATCH: &str = "set -eu\nnode -e 'const core=require(\"browser-core\");core.registry.findExecutable(\"headless-shell\")'\ncat package.json";
    const SPLIT: &str = "node - <<'NODE'\nconst core=require('browser-core');console.log(core.registry.registry.findExecutable('headless-shell'))\nNODE";

    fn verdict(citations: &[usize]) -> Value {
        complete(vec![text(&json!({"outcome":"reverified","summary":"fixed registry and separately checked package", "citations":citations}).to_string())])
    }

    #[tokio::test]
    async fn compound_probe_is_reviewed_with_real_evidence_and_moves_on() {
        for legacy in [false, true] {
            let dir = tempdir().unwrap();
            let d = dir.path();
            fs::create_dir(d.join("project")).unwrap();
            fs::write(d.join("project/package.json"), "{\"name\":\"fixture\"}").unwrap();
            let mut replies = vec![offline_plan(), complete(vec![call("bad", BATCH)])];
            let mut args = vec!["goal", "verify", "--max-iterations", "4"];
            let state;
            if legacy {
                replies.push(report("done", &[]));
                verify(d, &["goal", "verify", "--max-stagnation", "1"], replies).await;
                state = status(d);
                assert_eq!(state["status"], "blocked");
                args = vec![
                    "goal",
                    "resume",
                    state["id"].as_str().unwrap(),
                    "--max-iterations",
                    "5",
                ];
                replies = vec![];
            }
            let review = replies.len() + 3;
            replies.extend([
                complete(vec![call("corrected", SPLIT)]),
                complete(vec![call("tail", "cat package.json")]),
                report("done", &[]),
                inventory(),
                verdict(&[1, 2]),
                complete(vec![call("next", "echo built > result")]),
                report("done", &[]),
            ]);
            let (out, requests) = verify(d, &args, replies).await;
            assert!(!out.status.success());
            if legacy {
                let worker = first_task(&requests[0]);
                assert!(worker.contains("TypeError:") && worker.contains("cat package.json"));
            }
            let prompt = first_task(&requests[review]);
            for fact in [
                "replanner",
                "TypeError:",
                "cat package.json",
                "headless-shell installed and executable",
                "fixture",
                "citations",
            ] {
                assert!(prompt.contains(fact), "missing {fact}");
            }
            assert!(
                !requests[review]["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|t| t["name"] == "bash")
            );
            assert_eq!(
                fs::read_to_string(d.join("project/result")).unwrap(),
                "built\n"
            );
            let s = status(d);
            assert_eq!(s["done"], json!(["check origin", "build offline checker"]));
            assert_eq!(s["stagnant"], 0);
            let history = s["history"].as_array().unwrap();
            let decision = &history[history.len() - 2];
            assert_eq!(decision["outcome"], "reverified");
            assert_eq!(decision["task_id"], 1);
            assert_eq!(decision["citations"].as_array().unwrap().len(), 2);
            assert_eq!(history[1]["evidence"]["failed"], 1);
            assert!(!s.to_string().contains("core.registry"));
        }
    }

    #[tokio::test]
    async fn stale_verify_failure_gets_replanning_but_no_waiver() {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let (out, requests) = verify(
            d,
            &["goal", "verify", "--max-iterations", "5"],
            vec![
                offline_plan(),
                complete(vec![call("fail", "test -s missing"), call("ok", "pwd")]),
                report("done", &[]),
                complete(vec![call("other", "pwd")]),
                report("done", &[]),
                schedule(&[2]),
                complete(vec![call("build", "echo built > result")]),
                report("done", &[]),
            ],
        )
        .await;
        assert!(!out.status.success());
        let prompt = first_task(&requests[5]);
        assert!(prompt.contains("Goal mode · replanner"));
        assert!(!prompt.contains("verification_dispute"));
        let s = status(d);
        assert_eq!(s["done"], json!(["build offline checker"]));
        assert_eq!(s["pending"][0], "check origin");
        assert_eq!(
            s["history"][2]["evidence"]["unresolved"],
            s["history"][1]["evidence"]["unresolved"]
        );
    }

    #[tokio::test]
    async fn compound_review_cannot_skip_inspection_checks_or_fresh_evidence() {
        for case in [
            "no inspection",
            "check",
            "later failure",
            "workspace change",
            "assertion",
        ] {
            let dir = tempdir().unwrap();
            let mut args = vec!["goal", "verify", "--max-stagnation", "1"];
            let bad = if case == "assertion" {
                "set -eu\nnode -e 'assert.fail(\"headless-shell\")'"
            } else {
                BATCH
            };
            let mut replies = vec![
                plan(),
                complete(vec![call("failed", bad)]),
                complete(vec![call("fixed", SPLIT)]),
            ];
            match case {
                "check" => args.extend(["--check", "false"]),
                "later failure" => replies.push(complete(vec![call("failure", BATCH)])),
                "workspace change" => replies.push(complete(vec![call("write", "touch changed")])),
                _ => (),
            }
            replies.push(report("done", &[]));
            if case == "no inspection" {
                replies.push(verdict(&[1]));
            }
            let (out, _) = verify(dir.path(), &args, replies).await;
            assert!(!out.status.success(), "{case}");
            let s = status(dir.path());
            assert_eq!(s["status"], "blocked", "{case}");
            assert_eq!(s["done"], json!([]));
            assert_eq!(
                s["history"][1]["evidence"]["unresolved"]
                    .as_object()
                    .unwrap()
                    .len(),
                1
            );
        }
    }

    #[tokio::test]
    async fn disputed_probe_requires_valid_citations_and_can_defer_instead() {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let (out, requests) = verify(
            d,
            &["goal", "verify", "--max-iterations", "5"],
            vec![
                offline_plan(),
                complete(vec![call("bad", BATCH)]),
                complete(vec![call("fixed", SPLIT)]),
                report("done", &[]),
                inventory(),
                verdict(&[99]),
                schedule(&[2]),
                complete(vec![call("next", "echo built > result")]),
                report("done", &[]),
            ],
        )
        .await;
        assert!(!out.status.success());
        assert!(first_task(&requests[6]).contains("citations"));
        let s = status(d);
        assert_eq!(s["done"], json!(["build offline checker"]));
        assert_eq!(s["pending"][0], "check origin");
        assert_eq!(s["history"][1]["evidence"]["failed"], 1);
    }

    #[tokio::test]
    async fn corrected_and_equivalent_probes_recheck_the_failed_target() {
        for (failed, replacement) in [
            (BAD, FIXED),
            (BAD, ALTERNATIVE),
            (DYNAMIC, DYNAMIC_FIXED),
            (DYNAMIC, PUBLIC_API),
        ] {
            let dir = tempdir().unwrap();
            let d = dir.path();
            let (o, _) = verify(
                d,
                &["goal", "verify", "--max-stagnation", "1"],
                vec![
                    plan(),
                    complete(vec![call("bad", failed)]),
                    complete(vec![call("fixed", replacement)]),
                    report("done", &[]),
                    inventory(),
                    report("approved", &[]),
                ],
            )
            .await;
            let s = status(d);
            let e = &s["history"][1]["evidence"];
            assert_eq!(e["failed"], 1, "{e}");
            assert_eq!(e["succeeded"], 1);
            assert!(o.status.success(), "{e}");
            assert_eq!(e["unresolved"], json!({}));
            assert_eq!(e["reverified"].as_object().unwrap().len(), 1);
            assert!(!e.to_string().contains("headless-shell"));
        }
    }

    #[tokio::test]
    async fn independent_probe_rechecks_legacy_failure_after_resume() {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let (o, _) = verify(
            d,
            &["goal", "verify", "--max-stagnation", "2"],
            vec![
                plan(),
                complete(vec![call("bad", DYNAMIC)]),
                report("done", &[]),
                complete(vec![call(
                    "other",
                    "node -e 'console.log(require(\"browser-core/package.json\").version)'",
                )]),
                report("done", &[]),
            ],
        )
        .await;
        assert!(!o.status.success());
        let s = status(d);
        assert_eq!(s["status"], "blocked");
        let old = &s["history"][1]["evidence"]["unresolved"];
        assert!(old.to_string().contains("bash node: failed exit 1"));
        assert_eq!(&s["history"][2]["evidence"]["unresolved"], old);
        let (o, _) = verify(
            d,
            &["goal", "resume", s["id"].as_str().unwrap()],
            vec![
                complete(vec![call("alternative", PUBLIC_API)]),
                report("done", &[]),
                inventory(),
                report("approved", &[]),
            ],
        )
        .await;
        let resumed = status(d);
        assert!(o.status.success(), "{}", resumed["history"][3]);
        assert_eq!(&resumed["history"][1]["evidence"]["unresolved"], old);
        assert_eq!(resumed["history"][3]["evidence"]["unresolved"], json!({}));
        assert_eq!(resumed["stagnant"], 0);
    }

    #[tokio::test]
    async fn missing_original_session_cannot_justify_a_replacement() {
        let dir = tempdir().unwrap();
        let d = dir.path();
        let (out, _) = verify(
            d,
            &["goal", "verify", "--max-stagnation", "1"],
            vec![
                plan(),
                complete(vec![call("bad", BAD)]),
                report("done", &[]),
            ],
        )
        .await;
        assert!(!out.status.success());
        let s = status(d);
        let session = s["history"][1]["session"].as_str().unwrap();
        fs::rename(d.join(".novi/sessions").join(session), d.join("offline")).unwrap();
        let (out, _) = verify(
            d,
            &["goal", "resume", s["id"].as_str().unwrap()],
            vec![
                complete(vec![call("alternative", ALTERNATIVE)]),
                report("done", &[]),
            ],
        )
        .await;
        assert!(!out.status.success());
        assert_eq!(
            status(d)["history"][2]["evidence"]["unresolved"],
            s["history"][1]["evidence"]["unresolved"]
        );
    }

    #[tokio::test]
    async fn recheck_does_not_override_later_failures_changes_or_controller_check() {
        for (last, check) in [
            (BAD, false),
            ("false", false),
            ("touch changed", false),
            ("pwd", true),
        ] {
            let dir = tempdir().unwrap();
            let mut args = vec!["goal", "verify", "--max-stagnation", "1"];
            if check {
                args.extend(["--check", "false"]);
            }
            let (out, _) = verify(
                dir.path(),
                &args,
                vec![
                    plan(),
                    complete(vec![
                        call("bad", BAD),
                        call("corrected", FIXED),
                        call("last", last),
                    ]),
                    report("done", &[]),
                ],
            )
            .await;
            assert!(!out.status.success());
            let s = status(dir.path());
            assert_eq!(s["status"], "blocked");
            let worker = &s["history"][1];
            if check {
                assert_eq!(worker["check_passed"], false);
            } else if last == "false" {
                assert!(
                    worker["evidence"]["unresolved"]
                        .to_string()
                        .contains("bash false")
                );
                assert_eq!(
                    worker["evidence"]["reverified"].as_object().unwrap().len(),
                    1
                );
            } else {
                assert!(
                    worker["evidence"]["unresolved"]
                        .to_string()
                        .contains("bash node")
                );
            }
        }
    }

    #[tokio::test]
    async fn unrelated_success_or_real_failure_still_blocks() {
        for (first, second) in [
            (FIXED, BAD),
            (BAD, "node -e 'console.log(123)'"),
            (BAD, "echo headless-shell"),
            (
                DYNAMIC,
                "node -e 'console.log(require(\"./node_modules/browser-core/browsers.json\"))'",
            ),
            (BAD, "node -e 'console.log(\"headless-shell\")'"),
            ("node -e 'assert.fail(\"headless-shell\")'", FIXED),
            ("false", ALTERNATIVE),
        ] {
            let dir = tempdir().unwrap();
            let d = dir.path();
            let (o, _) = verify(
                d,
                &["goal", "verify", "--max-stagnation", "1"],
                vec![
                    plan(),
                    complete(vec![call("one", first), call("two", second)]),
                    report("done", &[]),
                ],
            )
            .await;
            assert!(!o.status.success());
            let s = status(d);
            assert_eq!(s["status"], "blocked", "{first} {second}");
            assert_eq!(
                s["history"][1]["evidence"]["unresolved"]
                    .as_object()
                    .unwrap()
                    .len(),
                1
            );
        }
    }
}

#[tokio::test]
async fn verification_needs_authorized_command_evidence() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join("project")).unwrap();
    fs::write(d.join("project/result"), "old").unwrap();
    fs::write(
        d.join("policy.json"),
        r#"{"tools":{"read":"allow","bash":"allow"},"bash_commands":["pwd"]}"#,
    )
    .unwrap();
    let plan =
        r#"{"outcome":"plan","summary":"inspect","tasks":[{"title":"inventory","kind":"verify"}]}"#;
    let (o, r) = run(
        d,
        &["goal", "inventory", "--policy", "../policy.json"],
        vec![
            complete(vec![text(plan)]),
            read(),
            report("done", &[]),
            complete(vec![call("bad", "touch forbidden")]),
        ],
    )
    .await;
    assert!(!o.status.success());
    assert!(first_task(&r[3]).contains("successful authorized Bash"));
    assert!(!d.join("project/forbidden").exists());
    assert_eq!(status(d)["done"], json!([]));
}

fn inventory() -> Value {
    complete(vec![
        json!({"type":"function_call","name":"glob","call_id":"g","arguments":"{\"pattern\":\"*\"}"}),
    ])
}

#[tokio::test]
async fn invalid_report_at_step_limit_does_not_buy_an_extra_call() {
    let dir = tempdir().unwrap();
    let (o, _) = run(
        dir.path(),
        &["goal", "plan", "--max-turns", "2", "--max-stagnation", "1"],
        vec![inventory(), complete(vec![text("Partial inventory")])],
    )
    .await;
    assert!(!o.status.success());
    assert_eq!(
        status(dir.path())["history"][0]["summary"],
        "Partial inventory"
    );
}

#[tokio::test]
async fn blocked_analysis_requires_explicit_authorization_to_run_commands() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let plan =
        r#"{"outcome":"plan","summary":"plan","tasks":[{"title":"inventory","kind":"analysis"}]}"#;
    let (o, r) = run(
        d,
        &["goal", "inventory"],
        vec![
            complete(vec![text(plan)]),
            read(),
            report("blocked", &[]),
            report("blocked", &[]),
        ],
    )
    .await;
    assert!(!o.status.success());
    assert!(
        !r[1]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "bash")
    );
    let s = status(d);
    let id = s["id"].as_str().unwrap();
    assert_eq!(s["history"][1]["outcome"], "blocked");
    assert_eq!(s["history"][1]["evidence"]["failed"], 1);
    fs::write(d.join("policy.json"), r#"{"tools":{"read":"allow"}}"#).unwrap();
    let (o, _) = run(
        d,
        &[
            "goal",
            "resume",
            id,
            "--policy",
            "../policy.json",
            "--verify-analysis",
        ],
        vec![],
    )
    .await;
    assert!(!o.status.success());
    assert_eq!(status(d)["milestones"][0]["kind"], "analysis");
    let (o, r) = run(
        d,
        &[
            "goal",
            "resume",
            id,
            "--verify-analysis",
            "--max-iterations",
            "5",
        ],
        vec![
            complete(vec![call("inventory", "pwd")]),
            report("done", &[]),
            inventory(),
            report("approved", &[]),
        ],
    )
    .await;
    assert!(o.status.success(), "{o:?}");
    let tools = r[0]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "bash"));
    assert!(!tools.iter().any(|t| t["name"] == "write"));
    assert!(first_task(&r[0]).contains("blocked evidence"));
    let s = status(d);
    assert_eq!(s["milestones"][0]["kind"], "verify");
    assert_eq!(s["history"][1]["evidence"]["failed"], 1);
    assert_eq!(s["history"][3]["evidence"]["unresolved"], json!({}));
}

#[tokio::test]
async fn successful_plan_and_early_decisions_survive_context_rotation() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let mut responses = vec![
        complete(vec![text("bad format")]),
        report("plan", &["a", "b", "c", "d", "e", "f"]),
    ];
    for i in 0..6 {
        responses.push(complete(vec![call(
            "change",
            &format!("echo {i} >> result"),
        )]));
        responses.push(complete(vec![text(&format!(
            r#"{{"outcome":"done","summary":"decision {i}: preserve legacy call"}}"#
        ))]));
    }
    responses.extend([read(), report("approved", &[])]);
    let (o, r) = run(d, &["goal", "go"], responses).await;
    assert!(o.status.success(), "{o:?}");
    let review = first_task(&r[14]);
    assert!(
        review.contains("plan evidence") && review.contains("decision 0: preserve legacy call")
    );
    assert!(review.contains("\"changed\":[\"result\"]"));
}
#[cfg(unix)]
#[tokio::test]
async fn worker_can_use_configured_mcp_broker() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    fs::create_dir(d.join("project")).unwrap();
    fs::create_dir(d.join(".novi")).unwrap();
    let script = r#"read init
    echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'
    read ready; read request
    test "$VALUE" = expected || exit 1
    echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}'"#;
    fs::write(d.join(".novi/config.json"),json!({"mcp_servers":{"demo":{"command":"/bin/sh","args":["-c",script],"env":{"VALUE":"${env:TEST_VALUE}"}}}}).to_string()).unwrap();
    let (o, _) = run_with(
        d,
        &["goal", "use demo", "--max-iterations", "2"],
        vec![
            report("plan", &["save tools"]),
            complete(vec![call(
                "m",
                r#"test -z "$TEST_VALUE" && "$NOVI_BIN" mcp tools demo > result"#,
            )]),
            report("done", &[]),
        ],
        |cmd| {
            cmd.current_dir(d.join("project"))
                .env("TEST_VALUE", "expected");
        },
    )
    .await;
    assert!(!o.status.success());
    assert!(
        fs::read_to_string(d.join("project/result"))
            .unwrap()
            .contains("tools")
    );
}
#[tokio::test]
async fn planner_cannot_write_and_resume_requires_ack() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let (o, _) = run(
        d,
        &["goal", "go"],
        vec![complete(vec![call("a", "touch forbidden")])],
    )
    .await;
    assert!(!o.status.success() && !d.join("project/forbidden").exists());
    let s = status(d);
    assert_eq!(s["status"], "interrupted");
    let (o, _) = run(d, &["goal", "resume", s["id"].as_str().unwrap()], vec![]).await;
    assert!(String::from_utf8_lossy(&o.stderr).contains("--ack-interrupted"));
}
