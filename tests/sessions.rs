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
    assert_eq!(common::first_task(&req[0]), "second");
}

#[tokio::test]
async fn interactive_continue_prefers_this_tab_and_skips_busy_sessions() {
    async fn tab(dir: &Path, name: &str, args: &[&str], input: &str) -> Output {
        let pty = nix::pty::openpty(None, None).unwrap();
        let mut master = fs::File::from(pty.master);
        writeln!(master, "{input}\n/exit").unwrap();
        run_with(dir, args, vec![], |cmd| {
            cmd.env("TERM_SESSION_ID", name)
                .stdin(pty.slave.try_clone().unwrap())
                .stderr(pty.slave);
        })
        .await
        .0
    }

    let home = tempdir().unwrap();
    let dir = home.path();
    ok(tab(dir, "one", &[], "/rename A").await);
    ok(tab(dir, "two", &[], "/rename B").await);
    let rows = list(dir);
    assert_eq!(rows[0]["title"], "B");
    ok(tab(dir, "one", &["-c"], "/rename A1").await);
    assert_eq!(list(dir)[1]["title"], "A1");

    let lock = |row: &Value| {
        let id = row["id"].as_str().unwrap();
        let file = fs::File::open(dir.join(".novi/sessions").join(id)).unwrap();
        file.try_lock().unwrap();
        file
    };
    let _busy = lock(&rows[0]);
    ok(tab(dir, "new", &["--continue"], "/rename A2").await);
    assert_eq!(list(dir)[1]["title"], "A2");
    let fork = tab(dir, "two", &["-c", "--fork"], "").await;
    assert!(!fork.status.success());
    fails(local(dir, &["-p", "-c", "task"]), "session in use");

    let _other = lock(&rows[1]);
    ok(tab(dir, "two", &["-c"], "/rename C").await);
    assert_eq!(list(dir).len(), 3);
    assert_eq!(list(dir)[0]["title"], "C");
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
    let conflict = local(dir, &["--resume", "locked"]);
    assert!(conflict.stdout.is_empty());
    fails(conflict, "/exit");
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
async fn recovery_only_appends_missing_journal_records() {
    for (written, legacy) in (0..=3).flat_map(|n| [(n, false), (n, true)]) {
        let home = tempdir().unwrap();
        let dir = home.path();
        ok(run(dir, &["first"], vec![complete(vec![text("saved")])])
            .await
            .0);
        let path = transcript_path(dir);
        let items = [
            text("batch note"),
            call("save-1", "touch marker"),
            json!({"type":"function_call_output","call_id":"save-1","output":"fixture-output"}),
        ];
        let mut journal = fs::OpenOptions::new()
            .append(true)
            .open(path.with_file_name("history.jsonl"))
            .unwrap();
        let mut pending = json!({"items":items,"running":null});
        if !legacy {
            pending["journal_start"] = journal.metadata().unwrap().len().into();
        }
        fs::write(path.with_file_name("pending.json"), pending.to_string()).unwrap();
        for mut item in items.into_iter().take(written) {
            item["recorded_at"] = json!("2026-12-24T00:00:00Z");
            writeln!(journal, "{item}").unwrap();
        }
        drop(journal);
        let (out, req) = run(
            dir,
            &["-p", "-c", "--yes", "next"],
            vec![complete(vec![text("ok")])],
        )
        .await;
        ok(out);
        assert!(!dir.join("marker").exists());
        assert!(!path.with_file_name("pending.json").exists());
        let id = path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        let export = ok(local(dir, &["sessions", "export", id]));
        let history = fs::read_to_string(path.with_file_name("history.jsonl")).unwrap();
        for content in [req[0]["input"].to_string(), history, export] {
            for part in ["saved", "batch note", "touch marker", "fixture-output"] {
                assert_eq!(content.matches(part).count(), 1, "{written}: {content}");
            }
        }
    }
}

#[tokio::test]
async fn recovery_after_last_good_write_does_not_duplicate_tools_on_rollback() {
    let home = tempdir().unwrap();
    let dir = home.path();
    ok(run(dir, &["first"], vec![complete(vec![text("saved")])])
        .await
        .0);
    let path = transcript_path(dir);
    let items = [
        call("once", "touch marker"),
        json!({"type":"function_call_output","call_id":"once","output":"known"}),
    ];
    let journal = path.with_file_name("history.jsonl");
    let pending =
        json!({"items":items,"running":null,"journal_start":journal.metadata().unwrap().len()});
    fs::write(path.with_file_name("pending.json"), pending.to_string()).unwrap();
    let mut file = fs::OpenOptions::new().append(true).open(journal).unwrap();
    for item in &items {
        writeln!(file, "{item}").unwrap();
    }
    // The process stopped between replacing last_good.json and transcript.json.
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let history = saved["items"].as_array_mut().unwrap();
    history.extend(items.clone());
    history.push(json!({"role":"developer","content":"turn status"}));
    fs::write(path.with_file_name("last_good.json"), saved.to_string()).unwrap();
    let (out, requests) = run(
        dir,
        &["-p", "-c", "--yes", "next"],
        vec![
            json!({"error":{"message":"rejected"}}),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    ok(out);
    assert!(!dir.join("marker").exists());
    let disk: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    for input in [&requests[0]["input"], &requests[1]["input"], &disk["items"]] {
        for item in &items {
            assert_eq!(
                input
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|v| *v == item)
                    .count(),
                1
            );
        }
    }
}

#[tokio::test]
async fn recovery_preserves_a_conflicting_journal_and_checkpoint() {
    let home = tempdir().unwrap();
    let dir = home.path();
    ok(run(dir, &["first"], vec![complete(vec![text("saved")])])
        .await
        .0);
    let path = transcript_path(dir);
    let journal = path.with_file_name("history.jsonl");
    let pending = path.with_file_name("pending.json");
    let history = fs::read(&journal).unwrap();
    let checkpoint = json!({
        "items":[call("pending", "touch marker")], "running":"pending",
        "journal_start":history.len()
    })
    .to_string();
    fs::write(&pending, &checkpoint).unwrap();
    for changed in [
        Vec::new(),
        [history.as_slice(), b"{\"note\":\"other\"}\n"].concat(),
    ] {
        fs::write(&journal, &changed).unwrap();
        let (out, _) = run(dir, &["-c", "next"], vec![]).await;
        fails(out, "during tool batch");
        assert_eq!(fs::read(&journal).unwrap(), changed);
        assert_eq!(fs::read_to_string(&pending).unwrap(), checkpoint);
        assert!(!dir.join("marker").exists());
    }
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
    master.write_all(b"first\n/rename Original\n/context\n/sessions\n/new\nsecond\n/resume\n1\nthird\n/fork\n/clear\n/exit\n").unwrap();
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
    let scoped = dir
        .join(".novi")
        .join(format!("models-{}.json", "a".repeat(64)));
    let other = dir.join(".novi/models-custom.json");
    fs::write(&scoped, "{}").unwrap();
    fs::write(&other, "keep").unwrap();
    let preview = ok(local(dir, &["gc", "--days", "0"]));
    assert!(scoped.exists() && preview.contains("models-aaa"));
    assert!(
        preview.contains("trash/old")
            && preview.contains("output-demo.txt")
            && !preview.contains("output-link")
    );
    assert!(trash.exists() && live.join("output-demo.txt").exists());
    ok(local(dir, &["gc", "--days", "0", "--apply"]));
    assert!(!trash.exists() && !live.join("output-demo.txt").exists());
    assert!(!scoped.exists() && other.exists());
    assert!(retained.exists() && live.join("transcript.json").exists());
    fails(
        local(dir, &["update", "--rev", &"1".repeat(40)]),
        "interactive confirmation",
    );
}

#[tokio::test]
async fn resume_uses_saved_model_and_effort_unless_explicitly_overridden() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    fs::create_dir(home.join(".novi")).unwrap();
    let cfg = home.join(".novi/config.json");
    fs::write(&cfg, r#"{"model":"one","reasoning_effort":"low"}"#).unwrap();
    for (args, expected) in [
        (vec!["hello"], "one"),
        (vec!["-c", "again"], "one"),
        (vec!["--model", "three", "-c", "override"], "three"),
    ] {
        let (out, req) = run_with(home, &args, vec![complete(vec![text("ok")])], |c| {
            c.env_remove("NOVI_MODEL");
        })
        .await;
        assert_eq!(ok(out), "ok\n");
        assert_eq!(req[0]["model"], expected);
        if expected == "one" {
            assert_eq!(req[0]["reasoning"]["effort"], "low");
        }
        fs::write(&cfg, r#"{"model":"two","reasoning_effort":"high"}"#).unwrap();
    }
    assert!(!list(home)[0].to_string().contains("unit-secret"));
}

#[tokio::test]
async fn html_renders_safe_markdown_and_collapsible_tools() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    ok(run(home, &["--yes","<script>"],vec![complete(vec![call("one", "echo 'tool <tag>'")]),complete(vec![text("**bold** <script>evil</script> [bad](javascript:evil) ![img](https://example.org/pixel)\n\n```rs\nx < y\n```")])]).await.0);
    let html = ok(local(
        home,
        &[
            "sessions",
            "export",
            list(home)[0]["id"].as_str().unwrap(),
            "--html",
        ],
    ));
    assert!(
        html.contains("<strong>bold</strong>")
            && html.contains("<details")
            && html.contains("tool &lt;tag&gt;")
    );
    assert!(
        !html.contains("<script>")
            && !html.contains("href=\"javascript:")
            && !html.contains("src=\"https:")
    );
}

#[tokio::test]
async fn binding_rejects_another_gateway_before_copying_or_sending_history() {
    let home = tempdir().unwrap();
    let dir = home.path();
    ok(
        run(dir, &["private"], vec![complete(vec![text("original")])])
            .await
            .0,
    );
    let path = transcript_path(dir);
    let before = fs::read(&path).unwrap();
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let addr = other.local_addr().unwrap();
    let (output, _) = run_with(dir, &["-p", "-c", "--fork", "continue"], vec![], |cmd| {
        cmd.env("OPENAI_BASE_URL", format!("http://{addr}/v1"))
            .env("NOVI_MODEL", "override");
    })
    .await;
    assert_eq!(
        other.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(output.stdout.is_empty());
    fails(output, "session connection changed");
    assert_eq!(list(dir).len(), 1);
    assert_eq!(fs::read(path).unwrap(), before);
}

#[tokio::test]
async fn binding_model_override_keeps_session_effort() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let cfg = dir.join(".novi/config.json");
    fs::write(&cfg, r#"{"reasoning_effort":"low"}"#).unwrap();
    ok(run(dir, &["first"], vec![complete(vec![text("ok")])])
        .await
        .0);
    fs::write(&cfg, r#"{"reasoning_effort":"high"}"#).unwrap();
    let (out, req) = run_with(
        dir,
        &["-c", "--fork", "second"],
        vec![complete(vec![text("done")])],
        |cmd| {
            cmd.env("NOVI_MODEL", "next");
        },
    )
    .await;
    ok(out);
    assert_eq!(req[0]["model"], "next");
    assert_eq!(req[0]["reasoning"]["effort"], "low");
    let rows = list(dir);
    assert_eq!(rows[0]["interactive"], false);
    assert_eq!(
        rows[0]["selection"]["binding"],
        rows[1]["selection"]["binding"]
    );
    assert_eq!(rows[1]["selection"]["model"], "test-model");
    assert!(!rows[0].to_string().contains("unit-secret"));
}

#[tokio::test]
async fn binding_continue_without_history_starts_clean_but_fork_needs_source() {
    let home = tempdir().unwrap();
    let dir = home.path();
    assert!(!local(dir, &["-c", "--fork", "task"]).status.success());
    let (out, req) = run(dir, &["-c", "first"], vec![complete(vec![text("ok")])]).await;
    assert!(String::from_utf8_lossy(&out.stderr).contains("No earlier session"));
    assert_eq!(ok(out), "ok\n");
    assert_eq!(req[0]["input"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn same_endpoint_accepts_secret_rotation_but_not_another_credential_source() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    for (source, secret, allowed) in [
        ("TEST_GATEWAY_KEY", "first-key", true),
        ("TEST_GATEWAY_KEY", "next-key", true),
        ("OTHER_GATEWAY_KEY", "next-key", false),
    ] {
        let args: &[&str] = if secret == "first-key" {
            &["start"]
        } else {
            &["--yes", "-c", "again"]
        };
        let responses = if allowed {
            vec![complete(vec![text("ok")])]
        } else {
            vec![]
        };
        let (out, _) = run_with(dir, args, responses, |cmd| {
            let base = cmd
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == "OPENAI_BASE_URL")
                .unwrap()
                .1
                .unwrap()
                .to_str()
                .unwrap();
            let config = json!({"gateway":{"api_base":base,"api_key_env":source}});
            fs::write(dir.join(".novi/config.json"), config.to_string()).unwrap();
            cmd.env_remove("OPENAI_BASE_URL").env(source, secret);
        })
        .await;
        if allowed {
            assert_eq!(ok(out), "ok\n");
        } else {
            fails(out, "session connection changed");
        }
        let meta = list(dir)[0].to_string();
        assert!(!meta.contains(secret) && !meta.contains("127.0.0.1"));
    }
    assert_eq!(list(dir)[0]["turns"], 2);
}

#[tokio::test]
async fn unverified_connection_from_older_metadata_is_not_implicitly_replayed() {
    let home = tempdir().unwrap();
    let dir = home.path();
    ok(
        run(dir, &["private"], vec![complete(vec![text("response")])])
            .await
            .0,
    );
    let path = transcript_path(dir).with_file_name("session.json");
    let mut meta: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    meta["selection"].as_object_mut().unwrap().remove("binding");
    meta.as_object_mut().unwrap().remove("interactive");
    fs::write(&path, meta.to_string()).unwrap();
    let (out, _) = run(dir, &["-p", "-c", "next"], vec![]).await;
    fails(out, "session connection not recorded");
    assert_eq!(fs::read_to_string(path).unwrap(), meta.to_string());
}

#[tokio::test]
async fn effort_rejection_keeps_edited_context_and_does_not_resend_previous_history() {
    let home = tempdir().unwrap();
    let dir = home.path();
    ok(
        run(dir, &["first"], vec![complete(vec![text("old answer")])])
            .await
            .0,
    );
    let path = transcript_path(dir);
    fs::write(
        &path,
        r#"{"items":[{"role":"user","content":"my revision"}]}"#,
    )
    .unwrap();
    let (out, req) = run(
        dir,
        &["-c", "next"],
        vec![json!({"error":{"message":"Unsupported reasoning_effort for this model"}})],
    )
    .await;
    fails(out, "reasoning_effort");
    assert_eq!(req.len(), 1);
    let saved = fs::read_to_string(path).unwrap();
    assert!(
        saved.contains("my revision") && saved.contains("next") && !saved.contains("old answer")
    );
}

#[tokio::test]
async fn html_reads_safe_command_archive_and_falls_back_to_journal() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::write(
        dir.join("data"),
        format!(
            "{}<only-in-archive>{}",
            "a".repeat(23000),
            "b".repeat(23000)
        ),
    )
    .unwrap();
    let (out, req) = run(
        dir,
        &["--yes", "test"],
        vec![
            complete(vec![call("tool", "cat data")]),
            complete(vec![text("done")]),
        ],
    )
    .await;
    ok(out);
    assert!(!req[1].to_string().contains("only-in-archive"));
    let meta = list(dir);
    let id = meta[0]["id"].as_str().unwrap();
    let export = || ok(local(dir, &["sessions", "export", id, "--html"]));
    let html = export();
    assert!(html.contains("&lt;only-in-archive&gt;") && !html.contains("<only-in-archive>"));
    let folder = dir.join(".novi/sessions").join(id);
    let capture = fs::read_dir(folder)
        .unwrap()
        .flatten()
        .find(|f| f.file_name().to_string_lossy().starts_with("output-"))
        .unwrap()
        .path();
    let lines = (0..405)
        .map(|i| format!("item-{i:03}\n"))
        .collect::<String>();
    fs::write(&capture, lines).unwrap();
    let html = export();
    assert!(
        html.contains("item-199")
            && !html.contains("item-202")
            && html.contains("item-205")
            && html.contains("5 lines")
    );
    fs::remove_file(&capture).unwrap();
    assert!(export().contains("chars truncated"));
    symlink(dir.join("data"), capture).unwrap();
    assert!(!export().contains("only-in-archive"));
}

#[tokio::test]
async fn retry_does_not_inflate_html_model_call_count() {
    let home = tempdir().unwrap();
    let (out, _) = run(
        home.path(),
        &["-p", "--json", "test"],
        vec![
            json!({"mock_http":429,"error":{"code":"rate_limit_error","message":"busy"}}),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    let result: Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).lines().last().unwrap()).unwrap();
    assert_eq!(result["run_usage"]["model_calls"], 1);
    let row = &list(home.path())[0];
    assert_eq!(row["turns"], 2);
    let html = ok(local(
        home.path(),
        &["sessions", "export", row["id"].as_str().unwrap(), "--html"],
    ));
    assert!(html.contains("· 1 model calls ·"));
}

#[tokio::test]
async fn trace_verify_and_export_never_clobber() {
    let home = tempdir().unwrap();
    let d = home.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(d.join(".novi/config.json"), r#"{"trace_requests":true}"#).unwrap();
    let (out, _) = run(d, &["-p", "hello"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success());
    assert!(ok(local(d, &["trace", "--verify"])).contains("1 of 1"));
    let args = ["trace", "--request", "1", "-o", "probe.json"];
    ok(local(d, &args));
    let req = fs::read_to_string(d.join("probe.json")).unwrap();
    assert!(!req.contains("unit-secret") && req.contains("hello"));
    assert!(!local(d, &args).status.success());
    let path = d.join(format!(
        ".novi/trace-{}.jsonl",
        list(d)[0]["id"].as_str().unwrap()
    ));
    let raw = fs::read_to_string(&path).unwrap();
    fs::write(&path, raw.replace("hello", "tampered")).unwrap();
    assert!(!local(d, &["trace", "--verify"]).status.success());
    fs::write(path, "{\"request\":{}}\n").unwrap();
    assert!(!local(d, &["trace", "--verify"]).status.success());
}
#[tokio::test]
async fn stats_per_call_split_models_and_exclude_forked_history() {
    let home = tempdir().unwrap();
    let d = home.path();
    for (args, model) in [
        (vec!["-p", "a"], "first"),
        (vec!["-p", "-c", "b"], "second"),
    ] {
        let (out, _) = run_with(d, &args, vec![complete(vec![text("ok")])], |c| {
            c.env("NOVI_MODEL", model);
        })
        .await;
        assert!(out.status.success(), "{out:?}");
    }
    let id = list(d)[0]["id"].as_str().unwrap().to_owned();
    ok(local(d, &["sessions", "fork", &id]));
    let report = ok(local(d, &["stats", "--days", "7", "--by-model"]));
    for model in ["first", "second"] {
        assert!(
            report
                .lines()
                .any(|l| l.contains(model) && l.contains("30 input")),
            "{report}"
        );
    }
    assert!(report.contains("60 input"));
    let ledger = d.join(".novi/sessions").join(id).join("usage.jsonl");
    let data = fs::read_to_string(&ledger).unwrap();
    let mut rows: Vec<Value> = data
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    rows[0]["at"] = json!("2001-01-01T00:00:00Z");
    fs::write(ledger, format!("{}\n{}\n", rows[0], rows[1])).unwrap();
    let recent = ok(local(d, &["stats", "--days", "0.5", "--by-model"]));
    assert!(!recent.contains("first") && recent.contains("second") && !recent.contains("60 input"));
    assert!(!local(d, &["stats", "--days", "NaN"]).status.success());
}
#[tokio::test]
async fn tool_stats_count_started_calls_and_bash_commands_without_copying_arguments() {
    let home = tempdir().unwrap();
    let d = home.path();
    let read = json!({"type":"function_call","name":"read","call_id":"read1",
        "arguments":json!({"files":["one","two"]}).to_string()});
    let mut invalid = call("bad", "touch never");
    invalid["arguments"] = json!("{}");
    let (out, _) = run(
        d,
        &["--yes", "-p", "test"],
        vec![
            complete(vec![
                read,
                invalid,
                call("a", "printf 'private-value' | /bin/cat; cat /dev/null"),
            ]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert_eq!(ok(out), "ok\n");
    let ledger = transcript_path(d).with_file_name("usage.jsonl");
    let data = fs::read_to_string(&ledger).unwrap();
    assert!(
        !data.contains("private-value") && !data.contains("/dev/null") && !data.contains("one")
    );
    let (out, _) = run_with(
        d,
        &["--yes", "-p", "-c", "again"],
        vec![
            complete(vec![call("b", "false")]),
            complete(vec![text("done")]),
        ],
        |c| {
            c.env("NOVI_MODEL", "other");
        },
    )
    .await;
    ok(out);
    ok(local(
        d,
        &["sessions", "fork", list(d)[0]["id"].as_str().unwrap()],
    ));
    let report = ok(local(d, &["stats", "--tools"]));
    for expected in [
        "120 input",
        "Tool calls (3)",
        "2  bash",
        "1  read",
        "0  edit",
        "Bash commands (4)",
        "2  cat",
        "1  printf",
        "1  false",
    ] {
        assert!(report.contains(expected), "{report}");
    }
    assert!(!ok(local(d, &["stats"])).contains("Tool calls"));
    let report = ok(local(d, &["stats", "--all", "--tools", "--by-model"]));
    let (other, rest) = report.split_once("test-model ·").unwrap();
    assert!(
        other.contains("1  false") && !other.contains("cat"),
        "{report}"
    );
    assert!(rest.contains("Tool calls (2)"), "{report}");
    let data = fs::read_to_string(&ledger).unwrap();
    let mut rows: Vec<Value> = data
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for row in &mut rows {
        if row["model"] == "other" {
            row["at"] = json!("2001-01-01T00:00:00Z");
        }
    }
    fs::write(
        ledger,
        rows.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let recent = ok(local(d, &["stats", "--tools", "--days", "1"]));
    assert!(
        recent.contains("Tool calls (2)") && !recent.contains("false"),
        "{recent}"
    );
}

#[tokio::test]
async fn export_home_stats_and_no_overwrite() {
    let home = tempdir().unwrap();
    let d = home.path();
    let (out, _) = run(
        d,
        &["--yes", "-p", "test"],
        vec![
            complete(vec![call("a", "echo test")]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert!(out.status.success());
    let id = list(d)[0]["id"].as_str().unwrap().to_owned();
    let args = ["sessions", "export", &id, "-o", "~/report.html"];
    ok(local(d, &args));
    let report = fs::read_to_string(d.join("report.html")).unwrap();
    for expected in [
        "Tool calls",
        "Cached",
        "$0.0200",
        "Context edits",
        "test-model",
    ] {
        assert!(report.contains(expected), "{expected}");
    }
    assert!(!local(d, &args).status.success());
}

#[tokio::test]
async fn stats_preserve_old_model_and_timestamp_when_resuming_legacy_totals() {
    let home = tempdir().unwrap();
    let d = home.path();
    let (out, _) = run(d, &["-p", "old"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success());
    let path = transcript_path(d).with_file_name("session.json");
    let mut info: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    info["updated_at"] = json!("2001-01-01T00:00:00Z");
    fs::write(&path, info.to_string()).unwrap();
    fs::remove_file(path.with_file_name("usage.jsonl")).unwrap();
    let (out, _) = run(
        d,
        &["-p", "-c", "--model", "different", "new"],
        vec![complete(vec![text("ok")])],
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let report = ok(local(d, &["stats", "--by-model"]));
    assert!(
        report.contains("test-model · 30 input") && report.contains("different · 30 input"),
        "{report}"
    );
    let recent = ok(local(d, &["stats", "--days", "7"]));
    assert!(recent.contains("30 input"), "{recent}");
}
