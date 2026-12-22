//! Run every operation in a disposable HOME with real CLI processes.
mod common;
use common::{call, complete, run, run_with, text, transcript_path};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Output, Stdio},
};
use tempfile::tempdir;

fn local(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", home)
        .current_dir(home)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}
fn ok(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
fn fails(out: Output, what: &str) {
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(what), "{err}");
}
fn list(dir: &Path) -> Vec<Value> {
    serde_json::from_str(&ok(local(dir, &["sessions", "--json"]))).unwrap()
}
fn legacy(dir: &Path, id: &str, data: Value) {
    let path = dir.join(".novi/sessions").join(id);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("transcript.json"), data.to_string()).unwrap();
}

#[tokio::test]
async fn resume_retains_history_totals_and_call_ids_between_processes() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let first = complete(vec![call("once", "echo executed >> marker")]);
    ok(run(
        dir,
        &["--yes", "第一个问题\nextra"],
        vec![first.clone(), complete(vec![text("one")])],
    )
    .await
    .0);
    let meta = list(dir).remove(0);
    let prefix = &meta["id"].as_str().unwrap()[..5];
    assert_eq!(meta["title"], "第一个问题");
    let (out, req) = run(
        dir,
        &["--resume", prefix, "next"],
        vec![complete(vec![text("two")])],
    )
    .await;
    assert_eq!(ok(out), "two\n");
    assert!(req[0]["input"].as_array().unwrap().contains(&text("one")));
    assert_eq!(list(dir).len(), 1);
    let updated = list(dir).remove(0);
    assert_eq!(updated["turns"], 3);
    assert_eq!(updated["input_tokens"], 90);
    assert_eq!(updated["output_tokens"], 15);
    assert_eq!(updated["created_at"], meta["created_at"]);
    let (out, _) = run(dir, &["-c", "--yes", "repeat"], vec![first]).await;
    fails(out, "duplicate call_id");
    assert_eq!(
        fs::read_to_string(dir.join("marker")).unwrap(),
        "executed\n"
    );
}

#[tokio::test]
async fn same_home_separates_project_directories_and_continue_uses_latest() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let other = dir.join("other");
    fs::create_dir(&other).unwrap();
    ok(run(dir, &["first"], vec![complete(vec![text("ok")])])
        .await
        .0);
    ok(run(dir, &["second"], vec![complete(vec![text("ok")])])
        .await
        .0);
    ok(run_with(
        dir,
        &["different project"],
        vec![complete(vec![text("ok")])],
        |c| {
            c.current_dir(&other);
        },
    )
    .await
    .0);
    assert_eq!(list(dir).len(), 2);
    let all: Vec<Value> =
        serde_json::from_str(&ok(local(dir, &["sessions", "list", "--all", "--json"]))).unwrap();
    assert_eq!(all.len(), 3);
    fails(
        local(dir, &["--resume", all[0]["id"].as_str().unwrap(), "task"]),
        "resume this session from",
    );
    let (out, req) = run(
        dir,
        &["--continue", "follow-up"],
        vec![complete(vec![text("ok")])],
    )
    .await;
    ok(out);
    assert_eq!(req[0]["input"][0]["content"][0]["text"], "second");
}

#[tokio::test]
async fn fork_rename_export_trash_and_restore_preserve_source() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let edit = r#"echo '{"items":[]}' > "$NOVI_SESSION/transcript.json"; echo tool-output"#;
    ok(run(
        dir,
        &["--yes", "original task"],
        vec![
            complete(vec![call("edit", edit)]),
            complete(vec![text("original answer")]),
        ],
    )
    .await
    .0);
    let path = transcript_path(dir);
    let original = fs::read(&path).unwrap();
    let rows = list(dir);
    let source = rows[0]["id"].as_str().unwrap();
    let (out, req) = run(
        dir,
        &["--resume", source, "--fork", "change"],
        vec![complete(vec![text("branch answer")])],
    )
    .await;
    ok(out);
    assert!(
        req[0]["input"]
            .as_array()
            .unwrap()
            .contains(&text("original answer"))
    );
    assert!(!req[0]["instructions"].as_str().unwrap().contains(source));
    let rows = list(dir);
    let branch = rows[0]["id"].as_str().unwrap();
    assert_ne!(branch, source);
    assert_eq!(rows[0]["parent"], source);
    ok(local(dir, &["sessions", "rename", branch, "分支"]));
    let report = ok(local(dir, &["sessions", "export", branch]));
    for part in [
        "# 分支",
        "original task",
        "tool-output",
        "original answer",
        "branch answer",
    ] {
        assert!(report.contains(part), "{report}");
    }
    ok(local(
        dir,
        &["sessions", "export", branch, "-o", "report.md"],
    ));
    fails(
        local(dir, &["sessions", "export", source, "-o", "report.md"]),
        "cannot create",
    );
    assert_eq!(fs::read_to_string(dir.join("report.md")).unwrap(), report);
    fails(
        local(dir, &["sessions", "rm", branch]),
        "requires a terminal",
    );
    ok(local(dir, &["sessions", "rm", branch, "-y"]));
    assert_eq!(list(dir).len(), 1);
    assert!(ok(local(dir, &["sessions", "--trash"])).contains(branch));
    ok(local(dir, &["sessions", "restore", branch]));
    assert_eq!(ok(local(dir, &["sessions", "export", branch])), report);
    assert_eq!(fs::read(path).unwrap(), original);
}

#[tokio::test]
async fn legacy_requires_explicit_selection_and_invalid_neighbors_are_isolated() {
    let home = tempdir().unwrap();
    let dir = home.path();
    legacy(dir, "session-abc", json!([{"role":"user","content":"old"}]));
    legacy(dir, "session-abd", json!({"items":[text("other")]}));
    legacy(dir, "broken", json!({"items":false}));
    assert!(list(dir).is_empty());
    let all = ok(local(dir, &["sessions", "--all"]));
    assert!(all.contains("old") && all.contains("session-abd"));
    fails(local(dir, &["sessions", "show", "session-ab"]), "ambiguous");
    fails(
        local(dir, &["sessions", "show", "broken"]),
        "invalid transcript",
    );
    let (out, req) = run(
        dir,
        &["--resume", "session-abc", "next"],
        vec![complete(vec![text("ok")])],
    )
    .await;
    ok(out);
    assert_eq!(req[0]["input"][0]["content"], "old");
    assert_eq!(list(dir)[0]["id"], "session-abc");
}

#[test]
fn rejects_lock_conflicts_symlinks_and_path_traversal() {
    let home = tempdir().unwrap();
    let dir = home.path();
    legacy(dir, "locked", json!({"items":[text("hello")]}));
    let sessions = dir.join(".novi/sessions");
    let handle = fs::File::open(sessions.join("locked")).unwrap();
    handle.try_lock().unwrap();
    fails(
        local(dir, &["sessions", "rm", "locked", "-y"]),
        "session in use",
    );
    fails(
        local(dir, &["sessions", "rename", "locked", "new"]),
        "session in use",
    );
    fails(
        local(dir, &["sessions", "rm", "../locked", "-y"]),
        "invalid session ID",
    );
    symlink(sessions.join("locked"), sessions.join("link")).unwrap();
    fails(local(dir, &["sessions", "show", "link"]), "not found");
    fs::create_dir(sessions.join("fake")).unwrap();
    symlink(
        sessions.join("locked/transcript.json"),
        sessions.join("fake/transcript.json"),
    )
    .unwrap();
    fails(local(dir, &["sessions", "export", "fake"]), "regular file");
}

#[tokio::test]
async fn interrupted_batch_preserves_completed_calls_and_never_runs_missing_ones() {
    let home = tempdir().unwrap();
    let dir = home.path();
    ok(run(dir, &["task"], vec![complete(vec![text("one")])])
        .await
        .0);
    let path = transcript_path(dir).with_file_name("pending.json");
    fs::write(
        &path,
        json!([call("one","touch marker"),call("two","touch marker"),
      {"type":"function_call_output","call_id":"one","output":"known"}])
        .to_string(),
    )
    .unwrap();
    let (out, req) = run(
        dir,
        &["-c", "--yes", "next"],
        vec![complete(vec![text("ok")])],
    )
    .await;
    ok(out);
    let input = req[0]["input"].as_array().unwrap();
    let outputs: Vec<_> = input
        .iter()
        .filter(|i| i["type"] == "function_call_output")
        .collect();
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0]["output"], "known");
    assert_eq!(outputs[1]["call_id"], "two");
    assert!(outputs[1]["output"].as_str().unwrap().contains("unknown"));
    assert!(!path.exists() && !dir.join("marker").exists());
}

#[tokio::test]
async fn offline_edit_rejection_restores_history_and_keeps_follow_up() {
    let home = tempdir().unwrap();
    let dir = home.path();
    ok(run(dir, &["first"], vec![complete(vec![text("saved")])])
        .await
        .0);
    fs::write(transcript_path(dir), r#"{"items":[{"invalid":true}]}"#).unwrap();
    let (out, req) = run(
        dir,
        &["-c", "next"],
        vec![
            json!({"error":{"message":"rejected"}}),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    ok(out);
    assert_eq!(req[0]["input"][0]["invalid"], true);
    assert!(req[1]["input"].as_array().unwrap().contains(&text("saved")));
    assert!(req[1]["input"].to_string().contains("next"));
}

#[tokio::test]
async fn terminal_commands_switch_context_without_extra_model_calls() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut master = fs::File::from(pty.master);
    master.write_all(b"first\n/rename Original\n/context\n/sessions\n/new\nsecond\n/resume\n2\nthird\n/fork\n/clear\n/exit\n").unwrap();
    let drain = std::thread::spawn(move || {
        let mut log = Vec::new();
        // A closed PTY reports EOF on macOS, EIO on Linux.
        let _ = std::io::Read::read_to_end(&mut master, &mut log);
        String::from_utf8_lossy(&log).into_owned()
    });
    let (out, req) = run_with(
        dir,
        &[],
        vec![
            complete(vec![text("one")]),
            complete(vec![text("two")]),
            complete(vec![text("three")]),
        ],
        |c| {
            c.stdin(pty.slave.try_clone().unwrap()).stderr(pty.slave);
        },
    )
    .await;
    let log = drain.join().unwrap();
    assert!(
        log.contains("Session number or ID") && log.contains("input (0 cached)"),
        "{log}"
    );
    assert_eq!(ok(out), "one\ntwo\nthree\n");
    assert_eq!(req[1]["input"].as_array().unwrap().len(), 1);
    assert_eq!(req[0]["instructions"], req[2]["instructions"]);
    assert!(req[2]["input"].as_array().unwrap().contains(&text("one")));
    let rows = list(dir);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["title"], "Original (branch)");
}

#[tokio::test]
async fn edited_out_call_cannot_be_replayed_after_restarting() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let call_once = complete(vec![call("once", "echo run >> log")]);
    let edit = call(
        "shrink",
        r#"echo '{"items":[]}' > "$NOVI_SESSION/transcript.json""#,
    );
    ok(run(
        dir,
        &["--yes", "run"],
        vec![
            call_once.clone(),
            complete(vec![edit]),
            complete(vec![text("ok")]),
        ],
    )
    .await
    .0);
    let (out, _) = run(dir, &["--yes", "-c", "next"], vec![call_once]).await;
    fails(out, "duplicate call_id");
    assert_eq!(fs::read_to_string(dir.join("log")).unwrap(), "run\n");
}

#[tokio::test]
async fn stale_model_reasoning_is_not_sent_after_switching_models() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let reasoning = json!({"type":"reasoning","encrypted_content":"old-model-only","summary":[]});
    ok(run(
        dir,
        &["one"],
        vec![complete(vec![reasoning, text("answer")])],
    )
    .await
    .0);
    let (out, requests) = run_with(
        dir,
        &["-c", "two"],
        vec![complete(vec![text("ok")])],
        |cmd| {
            cmd.env("NOVI_MODEL", "new-model");
        },
    )
    .await;
    ok(out);
    assert!(!requests[0]["input"].to_string().contains("old-model-only"));
    assert!(
        requests[0]["input"]
            .as_array()
            .unwrap()
            .contains(&text("answer"))
    );
    assert_eq!(list(dir)[0]["model"], "new-model");
}

#[test]
fn gc_requires_apply_and_never_follows_links_or_removes_active_history() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    legacy(dir, "current", json!({"items":[]}));
    legacy(dir, "old", json!({"items":[]}));
    let live = dir.join(".novi/sessions/current");
    let retained = dir.join("keep.txt");
    fs::write(&retained, "keep").unwrap();
    symlink(&retained, live.join("output-link.txt")).unwrap();
    fs::write(live.join("output-demo.txt"), "demo").unwrap();
    ok(local(dir, &["sessions", "rm", "old", "-y"]));
    let trash = dir.join(".novi/trash/old");
    assert!(trash.is_dir());
    let preview = ok(local(dir, &["gc", "--days", "0"]));
    assert!(
        preview.contains("trash/old")
            && preview.contains("output-demo.txt")
            && !preview.contains("output-link")
    );
    assert!(trash.exists() && live.join("output-demo.txt").exists());
    ok(local(dir, &["gc", "--days", "0", "--apply"]));
    assert!(!trash.exists() && !live.join("output-demo.txt").exists());
    assert!(retained.exists() && live.join("transcript.json").exists());
    fails(
        local(dir, &["update", "--rev", &"1".repeat(40)]),
        "interactive confirmation",
    );
}
