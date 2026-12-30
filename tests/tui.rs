//! The binary and editor run on a real PTY. Synchronize on visible output,
//! not elapsed time, and keep stdout separate to verify script compatibility.
mod common;
use common::{call, complete, run_with, text, transcript_path};
use nix::{
    pty::{Winsize, openpty},
    sys::termios::tcgetattr,
};
use std::{
    fs,
    io::{Read, Write},
    process::{Command, Stdio},
    time::Duration,
};
use tempfile::tempdir;

fn pty() -> nix::pty::OpenptyResult {
    pty_rows(24)
}

fn pty_rows(ws_row: u16) -> nix::pty::OpenptyResult {
    pty_size(ws_row, 80)
}

fn pty_size(ws_row: u16, ws_col: u16) -> nix::pty::OpenptyResult {
    openpty(
        Some(&Winsize {
            ws_row,
            ws_col,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }),
        None,
    )
    .unwrap()
}

// Screen::draw replaces rows or header suffixes and clears their tails with EL.
fn last_screen(log: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let screen = log
        .rsplit_once("\x1b[?1049l")
        .map_or(log, |(screen, _)| screen);
    let mut rows = std::collections::BTreeMap::<usize, String>::new();
    for update in screen.split_inclusive("\x1b[K") {
        let Some(row) = update.strip_suffix("\x1b[K") else {
            continue;
        };
        let (y, x, text) = row
            .rmatch_indices("\x1b[")
            .find_map(|(i, _)| {
                let (pos, text) = row[i + 2..].split_once('H')?;
                let (y, x) = pos.split_once(';')?;
                Some((y.parse().ok()?, x.parse::<usize>().ok()?, text))
            })
            .unwrap();
        let line = rows.entry(y).or_default();
        let mut remaining = x - 1;
        let prefix = line
            .graphemes(true)
            .take_while(|g| {
                if g.width() > remaining {
                    return false;
                }
                remaining -= g.width();
                true
            })
            .map(str::len)
            .sum();
        line.truncate(prefix);
        assert_eq!(remaining, 0);
        let mut parts = text.split("\x1b[");
        line.push_str(parts.next().unwrap());
        for sgr in parts {
            line.push_str(sgr.split_once('m').unwrap().1);
        }
    }
    rows.into_values().collect::<Vec<_>>().join("\n")
}

fn interact(
    master: std::os::fd::OwnedFd,
    script: &[(&str, &str)],
) -> std::thread::JoinHandle<String> {
    interact_on(master, script, |_| {})
}

fn interact_on(
    master: std::os::fd::OwnedFd,
    script: &[(&str, &str)],
    on_marker: impl Fn(&str) + Send + 'static,
) -> std::thread::JoinHandle<String> {
    let script: Vec<_> = script
        .iter()
        .map(|(marker, keys)| (marker.to_string(), keys.to_string()))
        .collect();
    std::thread::spawn(move || {
        let mut master = fs::File::from(master);
        let mut bytes = Vec::new();
        let mut start = 0;
        let mut buf = [0; 2048];
        for (marker, keys) in script {
            loop {
                if let Some(at) = bytes[start..]
                    .windows(marker.len())
                    .position(|w| w == marker.as_bytes())
                {
                    start += at + marker.len();
                    on_marker(&marker);
                    master.write_all(keys.as_bytes()).unwrap();
                    break;
                }
                let n = master.read(&mut buf).unwrap_or(0);
                assert!(
                    n > 0,
                    "missing {marker}: {}",
                    String::from_utf8_lossy(&bytes)
                );
                bytes.extend_from_slice(&buf[..n]);
            }
        }
        // EOF on macOS, EIO on Linux.
        let _ = master.read_to_end(&mut bytes);
        String::from_utf8(bytes).unwrap()
    })
}

#[tokio::test]
async fn remote_completions_fill_subcommands_and_ssh_aliases_without_connecting() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".ssh")).unwrap();
    fs::write(dir.join(".ssh/config"), "Host mainServer mainStage *.invalid !excluded\n  HostName private.invalid\n  IdentityFile /private/key\n").unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/rem\t"),
            ("Return to local tools", "ss\t"),
            ("SSH config alias", "mainS\x1b[B\t"),
            ("/remote ssh mainStage", "-"),
            ("SSH jump host", "\x15/remote sta\t\r"),
            ("Local tools · /remote ssh", "\x04"),
        ],
    );
    let (out, _) = run_with(dir, &[], vec![], |cmd| {
        cmd.env("TERM", "xterm-256color")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{log}");
    assert!(
        log.contains("mainServer")
            && !log.contains("private.invalid")
            && !log.contains("/private/key")
            && !log.contains("*.invalid")
    );
}

#[tokio::test]
async fn editor_paste_history_completion_and_clean_piped_answers() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/he"),
            ("Tab fill", "\t\r"),
            ("Ctrl+U", ""),
            ("Ask novi anything", "\x1b[200~中文\nline 2\x1b[201~\r"),
            ("Done in", ""),
            ("Ask novi anything", "\x1b[A!\r"),
            ("Done in", ""),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, requests) = run_with(
        dir,
        &[],
        vec![
            complete(vec![text("**answer**")]),
            complete(vec![text("`ok`")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(out.stdout, b"**answer**\n`ok`\n");
    assert!(log.contains("novi  v") && log.contains("test-model") && log.contains("\x1b[?2004l"));
    assert!(!log.contains("[harness]"));
    assert_eq!(common::first_task(&requests[0]), "中文\nline 2");
    assert_eq!(
        requests[1]["input"].as_array().unwrap().last().unwrap()["content"][0]["text"],
        "中文\nline 2!"
    );
    let saved = fs::read_to_string(transcript_path(dir)).unwrap();
    assert!(saved.contains("[harness]") && !saved.contains("\\u001b"));
}

#[tokio::test]
async fn terminal_bash_runs_without_confirmation_by_default() {
    let home = tempdir().unwrap();
    let p = pty();
    // A regression should deny the command, not leave the test waiting at a prompt.
    let mut master = fs::File::from(p.master);
    master.write_all(b"n\n").unwrap();
    let reader = interact(master.into(), &[]);
    let (out, _) = run_with(
        home.path(),
        &["task"],
        vec![
            complete(vec![call("one", "touch marker")]),
            complete(vec![text("ok")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && !log.contains("[y/N]"), "{log}");
    assert_eq!(out.stdout, b"ok\n");
    assert!(home.path().join("marker").exists());
}

#[tokio::test]
async fn styled_confirmation_shows_the_entire_command_and_denial_runs_nothing() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(p.master, &[("[y/N]", "n\r")]);
    let command = format!("echo {} && touch forbidden", "abc".repeat(60));
    let (out, _) = run_with(
        home.path(),
        &["--ask", "task"],
        vec![complete(vec![call("one", &command)])],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(
        log.contains(&command) && log.contains("cwd:") && log.contains("Bash denied"),
        "{log}"
    );
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(!home.path().join("forbidden").exists());
}

#[tokio::test]
async fn native_write_confirmation_shows_the_target_and_body_before_denial() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(p.master, &[("[y/N]", "n\r")]);
    let write = serde_json::json!({"type":"function_call","name":"write","call_id":"write-1",
        "arguments":serde_json::json!({"path":"example.txt","content":"proposed-body"}).to_string()});
    let (out, _) = run_with(
        home.path(),
        &["--ask", "task"],
        vec![complete(vec![write])],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(
        log.contains("example.txt")
            && log.contains("proposed-body")
            && log.contains("write denied"),
        "{log}"
    );
    assert!(!out.status.success() && !home.path().join("example.txt").exists());
}

#[tokio::test]
async fn interrupt_restores_terminal_and_plain_mode_never_paints() {
    for plain in [true, false] {
        let dir = tempdir().unwrap();
        let p = pty();
        let attrs = tcgetattr(&p.slave).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_novi"));
        cmd.env_clear()
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("TERM", "xterm-256color")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave.try_clone().unwrap())
            .stdout(Stdio::piped());
        let reader = if plain {
            cmd.env("NO_COLOR", "1");
            interact(p.master, &[("novi> ", "/exit\r")])
        } else {
            interact(
                p.master,
                &[("Ask novi anything", "\x03"), ("again to quit", "\x03")],
            )
        };
        let out = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::from(cmd)
                .kill_on_drop(true)
                .spawn()
                .unwrap()
                .wait_with_output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(attrs, tcgetattr(&p.slave).unwrap());
        drop(p.slave);
        let log = reader.join().unwrap();
        assert!(out.stdout.is_empty());
        if plain {
            assert!(out.status.success() && !log.contains('\x1b'));
        } else {
            assert_eq!(out.status.code(), Some(130));
            assert!(log.contains("\x1b[?2004l"));
            assert!(!log.contains("novi: interrupted"));
        }
    }
}

#[tokio::test]
async fn print_terminal_formats_split_markdown_and_preserves_the_transcript() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(p.master, &[]);
    let chunks = [
        "## 状态\n> - [x] **完",
        "成** ~~旧版~~\n| 项目 | 数量 |\n| :- | -: |\n| 测试 | 1 |",
        "\n\n```rs\nfn main() {}\n```\n[说明](https://example.org)",
        "\n```mermaid\nflowchart TD\nA[开始] -->|是",
        "| B[结束]\n```",
    ];
    let answer = chunks.concat();
    let mut stream = String::new();
    for delta in chunks {
        let event = serde_json::json!({"type":"response.output_text.delta", "delta":delta});
        stream += &format!("data: {event}\n\n");
    }
    let done =
        serde_json::json!({"type":"response.completed", "response":complete(vec![text(&answer)])});
    stream += &format!("data: {done}\n\n");
    let (out, _) = run_with(home.path(), &["-p", "go"], vec![stream.into()], |cmd| {
        cmd.env("TERM", "xterm-256color")
            .stdin(p.slave.try_clone().unwrap())
            .stdout(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let display = reader.join().unwrap();
    assert!(out.status.success(), "{display:?}");
    for fragment in [
        "▌ ☑ ",
        "\x1b[1m完\x1b[0m",
        "\x1b[9m旧版",
        "┌",
        "┘",
        "\x1b[38;2;",
        "\x1b]8;;https://example.org",
        "▾",
        "结束",
    ] {
        assert!(
            display.contains(fragment),
            "missing {fragment:?} in {display:?}"
        );
    }
    assert_eq!(display.matches("状态").count(), 1);
    let transcript = fs::read_to_string(transcript_path(home.path())).unwrap();
    assert!(transcript.contains("**完成** ~~旧版~~") && !transcript.contains("\\u001b"));
    assert!(transcript.contains("A[开始] -->|是| B[结束]"));
}

#[tokio::test]
async fn piped_stream_and_json_keep_original_markdown_and_usage() {
    let home = tempdir().unwrap();
    let answer = "## Title\n**bold** `code`\n```mermaid\nflowchart TD\nA --> B\n```";
    let response = complete(vec![text(answer)]);
    let stream = format!(
        "data: {}\n\ndata: {}\n\n",
        serde_json::json!({"type":"response.output_text.delta","delta":answer}),
        serde_json::json!({"type":"response.completed","response":response})
    );
    for reply in [response, stream.into()] {
        let (out, _) = common::run(home.path(), &["task"], vec![reply]).await;
        assert!(out.status.success());
        assert_eq!(out.stdout, format!("{answer}\n").as_bytes());
        assert!(!out.stderr.contains(&27));
        assert!(String::from_utf8_lossy(&out.stderr).contains("[harness]"));
    }
}

#[tokio::test]
async fn session_start_hook_runs_before_input_and_only_once_per_session() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"hooks":{"on_session_start":"cat >> starts"}}"#,
    )
    .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/new\r"),
            ("Ask novi anything", "hello\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, _) = run_with(dir, &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    let starts: Vec<serde_json::Value> = fs::read_to_string(dir.join("starts"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0]["event"], "on_session_start");
    assert_ne!(starts[0]["session"], starts[1]["session"]);
    let sessions = dir.join(".novi/sessions");
    assert!(
        !sessions
            .join(starts[0]["session"].as_str().unwrap())
            .exists()
    );
    assert!(
        sessions
            .join(starts[1]["session"].as_str().unwrap())
            .is_dir()
    );
}

fn goal_signal(status: &str, summary: &str) -> serde_json::Value {
    complete(vec![
        serde_json::json!({"type":"function_call","call_id":"goal-call","name":"goal","arguments":serde_json::json!({"status":status,"summary":summary}).to_string()}),
    ])
}

#[tokio::test]
async fn goal_decline_then_confirm_and_return_to_original_chat() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    let p = pty_rows(38);
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "original task\r"),
            ("Done in", "/goal skip\r"),
            ("Run independent", "n\r"),
            ("cancelled", "/goal save result\r"),
            ("Run independent", "y\r"),
            ("result accepted", "continue original\r"),
            ("chat resumed", "\x04"),
        ],
    );
    let replies = vec![
        complete(vec![text("first answer")]),
        complete(vec![call("a", "echo ok > result")]),
        complete(vec![text("Saved result")]),
        goal_signal("completed", "result accepted"),
        complete(vec![text("chat resumed")]),
    ];
    let (o, r) = run_with(dir, &[], replies, |cmd| {
        cmd.current_dir(project)
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(o.status.success(), "{log}");
    let last = r.last().unwrap()["input"].to_string();
    assert!(last.contains("original task") && !last.contains("save result"));
    assert!(r[3]["input"].to_string().contains("Saved result"));
    assert!(r[3]["input"].to_string().contains("save result"));
    assert!(!log.contains("Local command running"));
    assert!(log.contains("result accepted"));
    assert!(
        !last_screen(&log)
            .lines()
            .rev()
            .take(3)
            .any(|s| s.contains("Goal"))
    );
}

#[tokio::test]
async fn goal_accepts_guidance_in_the_pinned_editor() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    let p = pty_rows(32);
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/goal update\r"),
            ("Run independent", "y\r"),
            ("waiting-for-steer", "query only\r"),
            ("result accepted", "\x04"),
        ],
    );
    let wait = r#"echo waiting-for-steer; until test -f "$HOME"/.novi/goals/*/commands.json; do sleep 0.05; done"#;
    let (out, requests) = run_with(
        dir,
        &[],
        vec![
            complete(vec![call("wait", wait), call("tail", "touch forbidden")]),
            goal_signal("completed", "result accepted"),
        ],
        |cmd| {
            cmd.current_dir(&project)
                .env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert!(!project.join("forbidden").exists());
    assert!(requests[1]["input"][0].to_string().contains("query only"));
}

#[tokio::test]
async fn goal_shows_multiline_summary() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    let p = pty_size(38, 60);
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/goal verify\r"),
            ("Run independent", "y\r"),
            ("最后一项", "\x04"),
        ],
    );
    let summary = "核验结果：已核对分支、提交、暂存和未暂存差异，并检查所有未跟踪文件。\n最后一项：未修改工作区。";
    let replies = vec![
        complete(vec![call("inspect", "pwd")]),
        goal_signal("completed", summary),
    ];
    let (out, _) = run_with(dir, &[], replies, |cmd| {
        cmd.current_dir(project)
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let frame = last_screen(&reader.join().unwrap());
    assert!(
        out.status.success() && frame.contains("核验结果") && frame.contains("最后一项"),
        "{frame}"
    );
}

#[tokio::test]
async fn goal_status_shows_failed_controller_check_and_returns_to_chat() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    let (out, _) = run_with(
        dir,
        &[
            "goal",
            "save",
            "--check",
            "echo check-failed; exit 1",
            "--max-turns",
            "2",
        ],
        vec![
            complete(vec![call("save", "echo ok > result")]),
            goal_signal("completed", "saved"),
        ],
        |cmd| {
            cmd.current_dir(&project);
        },
    )
    .await;
    assert!(!out.status.success());
    let id = fs::read_dir(dir.join(".novi/goals"))
        .unwrap()
        .flatten()
        .find(|e| e.path().join("state.json").exists())
        .unwrap()
        .file_name();
    let p = pty_rows(24);
    let reader = interact(
        p.master,
        &[
            (
                "Ask novi anything",
                &format!("/goal status {}\r", id.to_str().unwrap()),
            ),
            ("check-failed", "new question\r"),
            ("back in chat", "\x04"),
        ],
    );
    let (out, r) = run_with(
        dir,
        &[],
        vec![complete(vec![text("back in chat")])],
        |cmd| {
            cmd.current_dir(project)
                .env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(
        out.status.success() && log.contains("Controller check failed"),
        "{log}"
    );
    assert_eq!(common::first_task(&r[0]), "new question");
}

#[tokio::test]
async fn goal_budget_limit_restores_normal_chat() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join("project")).unwrap();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"max_cost_usd":0.01,"hooks":{"post_turn":["true"]}}"#,
    )
    .unwrap();
    let p = pty_size(38, 54);
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/goal test budget\r"),
            ("Run independent", "y\r"),
            ("max_cost_usd", "new question\r"),
            ("back in chat", "\x04"),
        ],
    );
    let (out, r) = run_with(
        dir,
        &[],
        vec![
            complete(vec![text("Partial plan")]),
            complete(vec![text("back in chat")]),
        ],
        |cmd| {
            cmd.current_dir(dir.join("project"))
                .env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    let frame = last_screen(&log);
    assert!(
        out.status.success() && frame.contains("cost_limit"),
        "{frame}"
    );
    let goal = frame.split_once("/goal test budget\n").unwrap().1;
    let goal = goal.split_once("max_cost_usd").unwrap().0;
    assert!(goal.starts_with(" ├─ Goal disables post_turn"), "{frame}");
    assert!(goal.contains(" │  "), "{frame}");
    assert!(goal.contains(" · Paused · "), "{frame}");
    assert!(goal.contains(" ╰─ novi: "), "{frame}");
    for line in goal.lines().filter(|line| !line.is_empty()) {
        assert!(
            line.starts_with(" │") || line.starts_with(" ├─ ") || line.starts_with(" ╰─ "),
            "{frame}"
        );
    }
    assert_eq!(common::first_task(&r[1]), "new question");
    assert!(
        !last_screen(&log)
            .lines()
            .rev()
            .take(3)
            .any(|s| s.contains("Goal"))
    );
}

#[tokio::test]
async fn goal_blocked_shows_one_actionable_notice_and_preserves_full_reason() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    let p = pty_rows(32);
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/goal migrate\r"),
            ("Run independent", "y\r"),
            ("/goal status ", "\x04"),
        ],
    );
    let reason = format!(
        "P0-02 当前仓库没有可直接开发的正式前端。\n请确认交付目录。{}\n② 请确认接口来源。",
        "原工程仅作只读参考。".repeat(36)
    );
    let replies = vec![goal_signal("blocked", &reason)];
    let (out, _) = run_with(dir, &[], replies, |cmd| {
        cmd.current_dir(project)
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    let frame = last_screen(&log);
    assert!(out.status.success() && out.stdout.is_empty(), "{frame}");
    assert!(!log.contains("novi: blocked:"), "{frame}");
    let body: String = frame
        .lines()
        .filter_map(|line| line.strip_prefix(" │  "))
        .skip_while(|line| !line.starts_with("P0-02"))
        .collect();
    assert_eq!(body, reason.replace('\n', ""), "{frame}");
    assert_eq!(frame.matches("Goal blocked").count(), 1, "{frame}");
    assert!(
        frame.contains("1/1000 requests") && !frame.contains("sessions ·"),
        "{frame}"
    );
    assert!(
        frame.contains("P0-02") && frame.contains("请确认交付目录"),
        "{frame}"
    );
    let state = fs::read_dir(dir.join(".novi/goals"))
        .unwrap()
        .flatten()
        .find_map(|e| fs::read(e.path().join("state.json")).ok())
        .unwrap();
    let s: serde_json::Value = serde_json::from_slice(&state).unwrap();
    let id = s["id"].as_str().unwrap();
    assert!(
        frame.contains(&format!("/goal status {id}"))
            && frame.contains(&format!("/goal resume {id}")),
        "{frame}"
    );
    assert_eq!(s["status"], "blocked");
    assert_eq!(s["requests"], 1);
    assert_eq!(s["summary"], reason);
}

#[tokio::test]
async fn goal_blocked_fits_a_small_terminal() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    let p = pty_size(15, 46);
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/goal plan\r"),
            ("Run independent", "y\r"),
            ("/goal resume ", "\x1b[5~"),
            ("End for latest", "\x1b[F"),
            ("/goal resume ", "\x04"),
        ],
    );
    let reason = format!(
        "请确认交付范围。\n{}\n② 请确认接口来源。",
        "原工程仅作只读参考。".repeat(20)
    );
    let replies = vec![goal_signal("blocked", &reason)];
    let (out, _) = run_with(dir, &[], replies, |cmd| {
        cmd.current_dir(project)
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    let frame = last_screen(&log);
    assert!(
        out.status.success() && log.contains("Goal blocked"),
        "{frame}"
    );
    assert!(
        log.contains("1/1000 requests") && !log.contains("0/0 done"),
        "{frame}"
    );
    assert!(log.contains("请确认交付范围。"), "{frame}");
    assert!(frame.contains("② 请确认接口来源。"), "{frame}");
    assert!(
        frame.contains("│  /goal status ") && frame.contains("╰─ /goal resume "),
        "{frame}"
    );
}

#[tokio::test]
async fn goal_escape_interrupts_execution_and_restores_input() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    let p = pty_rows(13);
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/goal long task\r"),
            ("Run independent", "y\r"),
            ("sleep 30", "\x1b[5~"),
            ("End for latest", "\x1b"),
            ("Interrupted", "new question\r"),
            ("back in chat", "\x04"),
        ],
    );
    let replies = vec![
        complete(vec![
            serde_json::json!({"type":"function_call","name":"write","call_id":"save","arguments":"{\"path\":\"result\",\"content\":\"ok\"}"}),
            call("wait", "sleep 30"),
        ]),
        complete(vec![text("back in chat")]),
    ];
    let (o, r) = run_with(dir, &[], replies, |cmd| {
        cmd.current_dir(project)
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(o.status.success(), "{log}");
    assert_eq!(common::first_task(&r[1]), "new question");
    let at = log.find("End for latest").unwrap();
    let viewed = last_screen(&log[..at + log[at..].find("\x1b[?2026l").unwrap()]);
    let bar = viewed
        .lines()
        .rev()
        .take(3)
        .find(|line| line.contains("Goal"))
        .unwrap_or_else(|| panic!("missing pinned goal status: {viewed}"));
    assert!(
        bar.contains("Running") && bar.contains("1/1000 requests") && bar.contains("$0.01"),
        "{viewed}"
    );
    assert!(!viewed.contains("enter queues") && !viewed.contains("Local command running"));
    assert!(
        viewed.contains("long task") && viewed.contains("Esc to interrupt"),
        "{viewed}"
    );
    assert_eq!(viewed.matches("$0.").count(), 1, "{viewed}");
    assert!(
        !last_screen(&log)
            .lines()
            .rev()
            .take(3)
            .any(|s| s.contains("Goal"))
    );
    let state = fs::read_dir(dir.join(".novi/goals"))
        .unwrap()
        .flatten()
        .find_map(|e| fs::read(e.path().join("state.json")).ok())
        .unwrap();
    let s = serde_json::from_slice::<serde_json::Value>(&state).unwrap();
    assert_eq!(s["status"], "paused");
    assert_eq!(s["needs_ack"], true);
    assert_eq!(
        fs::read_to_string(dir.join("project/result")).unwrap(),
        "ok"
    );
}

#[tokio::test]
async fn new_session_restores_welcome_and_separates_first_message() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/new\r"),
            ("Ask novi anything", "/new\r"),
            ("Ask novi anything", "hello\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, _) = run_with(
        home.path(),
        &["--ask"],
        vec![complete(vec![text("ok")])],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"ok\n");
    assert!(log.matches("novi  v").count() >= 3);
    let screen = last_screen(&log);
    let (welcome, _) = screen.split_once(" ╭─ Me ─").unwrap();
    assert!(screen.contains(" │ hello "));
    assert!(welcome.contains("⣾⣿⣷⡀  ⢠⣾⣿⣿") && welcome.contains("⣾⣿⡿⠃  ⠈⢿⣿⡿"));
    assert!(welcome.contains("Tools · ask before running") && welcome.contains("test-model"));
    assert_eq!(welcome.lines().last(), Some(""), "{welcome}");
}

#[tokio::test]
async fn picker_and_theme_save_only_selected_preference() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let config = dir.join(".novi/config.json");
    let settings = r#"{"theme":"dark","context_window":120}"#;
    fs::write(&config, settings).unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "first\r"),
            ("Done in", ""),
            ("25%", "/theme light\r"),
            ("Theme: light", ""),
            ("Ask novi anything", "/resume\r"),
            ("No matching sessions", "\x1b"),
            ("Ask novi anything", "/new\r"),
            ("novi  v", ""),
            ("Ask novi anything", "/resume\r"),
            ("Enter resume", "1\r"),
            ("one", ""),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, requests) = run_with(dir, &[], vec![complete(vec![text("one")])], |cmd| {
        cmd.env("TERM", "xterm-256color")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(requests.len(), 1);
    assert_eq!(out.stdout, b"one\n");
    assert!(log.contains("\x1b[1;38;5;141m") && log.contains("\x1b[1;38;5;62m"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(config).unwrap()).unwrap(),
        serde_json::json!({"theme":"light","context_window":120})
    );
}

#[tokio::test]
async fn gateway_failure_closes_the_turn_and_keeps_the_session_open() {
    let dir = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "hello\r"),
            ("502", ""),
            ("Ask novi anything", "next message\r"),
            ("Done in", ""),
            ("Ask novi anything", "\x04"),
        ],
    );
    let failure = "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"ChatGPT: EOF (502: you can retry your request)\"}}}\n\n";
    let (out, requests) = run_with(
        dir.path(),
        &[],
        vec![failure.into(), complete(vec![text("recovered")])],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(out.stdout, b"recovered\n");
    assert_eq!(requests[1]["input"].as_array().unwrap().len(), 2);
    assert_eq!(common::first_task(&requests[1]), "hello");
    assert_eq!(
        requests[1]["input"][1]["content"][0]["text"],
        "next message"
    );
}

#[tokio::test]
async fn prompt_stays_editable_during_stream_and_unsent_text_survives_a_failed_turn() {
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};
    let home = tempdir().unwrap();
    let p = pty();
    let srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("TERM", "xterm-256color")
        .env("HOME", home.path())
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", srv.local_addr().unwrap()),
        )
        .current_dir(home.path())
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let reader = std::thread::spawn(move || {
        let mut terminal = fs::File::from(p.master);
        let mut buf = [0; 4096];
        let mut log = Vec::new();
        let mut wait = |marker: &str, keys: &str| {
            while !log.windows(marker.len()).any(|s| s == marker.as_bytes()) {
                let n = terminal.read(&mut buf).unwrap();
                assert_ne!(n, 0, "missing {marker}");
                log.extend_from_slice(&buf[..n]);
            }
            let at = log
                .windows(marker.len())
                .position(|w| w == marker.as_bytes())
                .unwrap();
            log.drain(..at + marker.len());
            terminal.write_all(keys.as_bytes()).unwrap();
        };
        wait("Ask novi anything", "hello\r");
        wait("Write to the model", "follow-up\r");
        wait("↑ take back", "draft");
        wait("draft", "");
        tx.send(()).unwrap();
        wait("502", "");
        wait("back in the input", "\x15\x04");
        let _ = terminal.read_to_end(&mut log);
    });
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), srv.accept())
        .await
        .unwrap()
        .unwrap();
    common::read_request(&mut socket, None).await;
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n").await.unwrap();
    if tokio::time::timeout(Duration::from_secs(3), rx)
        .await
        .is_err()
    {
        child.kill().await.unwrap();
        let _ = reader.join();
        panic!("no editable prompt while streaming");
    }
    socket.write_all(b"data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"502\"}}}\n\n").await.unwrap();
    let out = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty());
    let saved = fs::read_to_string(transcript_path(home.path())).unwrap();
    assert!(saved.contains("hello") && !saved.contains("partial") && !saved.contains("follow-up"));
}

#[tokio::test]
async fn stopping_a_running_command_keeps_the_editor_and_does_not_replay_it() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "first\r"),
            ("Running 1 command", "\x1b"),
            ("Interrupted", ""),
            ("Ask novi anything", "continue\r"),
            ("Done in", ""),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, req) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![
                call("a", "echo once >> marker; sleep 60"),
                call("b", "touch forbidden"),
            ]),
            complete(vec![text("finished")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(out.stdout, b"finished\n");
    assert!(!home.path().join("forbidden").exists());
    // Cancellation may arrive before the shell writes the marker, never twice.
    if let Ok(log) = fs::read_to_string(home.path().join("marker")) {
        assert_eq!(log, "once\n");
    }
    let results = req[1]["input"].as_array().unwrap();
    for (id, status) in [("a", "result unknown"), ("b", "not run")] {
        assert!(results.iter().any(|item| item["call_id"] == id
            && item["output"].as_str().is_some_and(|s| s.contains(status))));
    }
    assert!(
        !transcript_path(home.path())
            .with_file_name("pending.json")
            .exists()
    );
}

#[tokio::test]
async fn failed_turn_cannot_turn_a_paste_into_approval() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "task\r"),
            ("[y/N]", "\x1b[200~yes\x1b[201~\r"),
            ("Bash denied", ""),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, _) = run_with(
        home.path(),
        &["--ask"],
        vec![complete(vec![call("a", "touch forbidden")])],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert!(out.stdout.is_empty());
    assert!(!home.path().join("forbidden").exists());
}

#[tokio::test]
async fn plain_chat_continues_after_failure_but_one_shot_still_fails() {
    let dir = tempdir().unwrap();
    let failure = serde_json::json!({"error":{"message":"gateway 502"}});
    let (out, _) = common::run(dir.path(), &["hello"], vec![failure.clone()]).await;
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("gateway 502"));
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("novi> ", "hello\r"),
            ("gateway 502", ""),
            ("novi> ", "continue\r"),
            ("novi> ", "/exit\r"),
        ],
    );
    let (out, req) = run_with(
        dir.path(),
        &[],
        vec![failure, complete(vec![text("ok")])],
        |cmd| {
            cmd.env("NO_COLOR", "1")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(!log.contains('\x1b') && out.status.success());
    assert_eq!(req[1]["input"].as_array().unwrap().len(), 2);
    assert_eq!(out.stdout, b"ok\n");
}

#[tokio::test]
async fn context_uses_visual_and_reloads_edits_without_a_model_call() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"context_window":922000}"#,
    )
    .unwrap();
    let editor = dir.join("test editor");
    fs::write(
        &editor,
        r#"#!/bin/sh
[ "$1" = --wait ] || exit 2
[ -t 0 ] && [ -t 1 ] || exit 3
[ "${2##*/}" = transcript.json ] || exit 4
if [ -f visited ]; then
  echo '{"items":[{"role":"user","content":"shortened"}]}' > "$2"
else
  touch visited
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&editor, fs::Permissions::from_mode(0o700)).unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "first\r"),
            ("Done in", ""),
            ("Ask novi anything", "/context\r"),
            ("The context is unchanged.", ""),
            ("Ask novi anything", "/context\r"),
            ("Your edits are sent", ""),
            ("Ask novi anything", "/status\r"),
            ("/ 922,000 tokens", "next\r"),
            ("Done in", ""),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, req) = run_with(
        dir,
        &[],
        vec![complete(vec![text("one")]), complete(vec![text("two")])],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .env("EDITOR", "false")
                .env("VISUAL", format!("'{}' --wait", editor.display()))
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(out.stdout, b"one\ntwo\n");
    assert_eq!(req[1]["input"][0]["content"], "shortened");
    assert!(
        req[1]["input"][1]
            .to_string()
            .contains("loaded your edited transcript.json")
    );
    assert_eq!(req[1]["input"][2]["content"][0]["text"], "next");
    assert!(!log.contains("\"input_text\""));
    let journal = fs::read_to_string(transcript_path(dir).with_file_name("history.jsonl")).unwrap();
    assert_eq!(journal.matches("You edited context").count(), 1);
    let estimate = journal
        .split_once("→ ≈")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    let shown = log
        .split_once("/ 922,000 tokens")
        .unwrap()
        .0
        .rsplit_once('≈')
        .unwrap()
        .1;
    assert_eq!(shown.trim().replace(',', ""), estimate);
    assert!(!req[1].to_string().contains("You edited context"));
    let p = pty();
    let reader = interact(p.master, &[("Ask novi anything", "\x04")]);
    let (out, _) = run_with(dir, &["-c"], vec![], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let replay = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty());
    assert!(replay.contains("You edited context"));
}

#[tokio::test]
async fn status_separates_request_cache_from_session_totals_and_keeps_rankings_in_usage() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"context_window":272000}"#,
    )
    .unwrap();
    let mut answer = complete(vec![text("done")]);
    answer["usage"]["input_tokens"] = serde_json::json!(107989);
    answer["usage"]["input_tokens_details"] = serde_json::json!({"cached_tokens":106487});
    let (out, _) = common::run(
        dir,
        &["go"],
        vec![complete(vec![call("one", "echo ok")]), answer],
    )
    .await;
    assert!(out.status.success());
    let p = pty_rows(42);
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/status\r"),
            ("Accounts", "/usage\r"),
            ("echo 1", "\x04"),
        ],
    );
    let path = transcript_path(dir);
    let id = path
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    let (out, _) = run_with(dir, &["--resume", id], vec![], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty());
    let status = log.split_once("Accounts").unwrap().0;
    assert!(!status.contains("Bash cmds") && !status.contains("echo 1"));
    assert!(status.contains("107,989 / 272,000 tokens · 39.7%"));
    assert!(status.contains("config.json · context_window"));
    assert!(status.contains("98.61% hit · 106,487 cached · 1,502 new"));
    assert!(status.contains("98.58% hit · 106,487 cached"));
    assert!(log.contains("Bash cmds") && log.contains("echo 1"));
}

#[tokio::test]
async fn meter_shows_zero_tracks_last_input_and_survives_resume() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"context_window":922000,"context_bar":"wide"}"#,
    )
    .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("0 tokens · 0%", "hi\r"),
            ("389 tokens · 0%", "second\r"),
            ("506 tokens · 0%", "no usage\r"),
            ("Done in", ""),
            ("0 tokens · 0%", "/status\r"),
            ("0 / 922,000 tokens · 0.0%", "fourth\r"),
            ("131.3k tokens · 14%", "\x04"),
        ],
    );
    let mut responses = Vec::new();
    for n in [Some(389), Some(506), None, Some(131300)] {
        let mut response = complete(vec![text("answer")]);
        response["usage"]["input_tokens"] = serde_json::json!(n);
        if n == Some(131300) {
            response["usage"]["input_tokens_details"] = serde_json::json!({"cached_tokens":100000});
            response["usage"]["output_tokens"] = serde_json::json!(30000);
        }
        responses.push(serde_json::Value::String(format!(
            "data: {}\n\n",
            serde_json::json!({"type":"response.completed","response":response})
        )));
    }
    let (out, req) = run_with(dir, &[], responses, |cmd| {
        cmd.env("TERM", "xterm-256color")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(req.len(), 4);
    assert!(!log.contains("≈"));
    assert!(log.contains("\x1b[38;2;") && log.contains("━\x1b[0m\x1b[38;5;240m━"));
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("131.3k tokens · 14%", "/status\r"),
            ("131,300 / 922,000 tokens", "/context show\r"),
            ("Session total", "\x04"),
        ],
    );
    let (out, _) = run_with(dir, &["-c"], vec![], |cmd| {
        cmd.env("TERM", "xterm-256color")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{log}");
    assert!(log.contains("items · 131,300 / 922,000 tokens · 14.2%"));
    assert!(log.contains("Session total · 132195 input"));
}

#[tokio::test]
async fn invalid_edit_and_editor_start_failure_return_to_input_without_losing_context() {
    for (editor, notice) in [
        (
            "/bin/sh -c 'echo malformed > \"$1\"' editor",
            "Invalid context ignored",
        ),
        ("/no/such/editor", "could not open"),
    ] {
        let home = tempdir().unwrap();
        let p = pty();
        let reader = interact(
            p.master,
            &[
                ("Ask novi anything", "hi\r"),
                ("Done in", ""),
                ("Ask novi anything", "/context\r"),
                (notice, ""),
                ("Ask novi anything", "again\r"),
                ("Done in", ""),
                ("Ask novi anything", "\x04"),
            ],
        );
        let (out, req) = run_with(
            home.path(),
            &[],
            vec![complete(vec![text("kept")]), complete(vec![text("ok")])],
            |cmd| {
                cmd.env("TERM", "xterm-256color")
                    .env("EDITOR", editor)
                    .stdin(p.slave.try_clone().unwrap())
                    .stderr(p.slave);
            },
        )
        .await;
        let log = reader.join().unwrap();
        assert!(out.status.success(), "{log}");
        assert_eq!(out.stdout, b"kept\nok\n");
        assert_eq!(req[1]["input"][1], text("kept"));
        assert!(!req[1]["input"].to_string().contains("malformed"));
    }
}

#[tokio::test]
async fn paste_undo_file_completion_and_image_survive_a_fork() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/demo.rs"), "not automatically uploaded").unwrap();
    image::RgbImage::new(2, 2)
        .save(dir.join("test image.png"))
        .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            (
                "Ask novi anything",
                "\x1b[200~1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n16\n17\n18\n19\n20\n21\x1b[201~",
            ),
            ("[Pasted text #1 +21 lines]", "\x7f\x1f see @src/"),
            ("src/demo.rs", "\t\x1b[200~'test image.png'\x1b[201~"),
            ("[Image #1]", "\r"),
            ("Done in", "/fork\r"),
            ("Forked into session", "next\r"),
            ("second-reply", ""),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(
        dir,
        &[],
        vec![
            complete(vec![text("ok")]),
            complete(vec![text("second-reply")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    let parts = &req[0]["input"][0]["content"];
    assert!(
        parts[0]["text"]
            .as_str()
            .unwrap()
            .ends_with("20\n21 see @src/demo.rs [Image #1]"),
        "{parts}"
    );
    assert!(
        parts[1]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    assert_eq!(req[1]["input"][0]["content"], *parts);
}

#[tokio::test]
async fn private_shell_never_reaches_session_or_model_and_shared_waits() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "!!echo private-only\r"),
            ("Ask novi anything", "!echo shared-value\r"),
            ("with your next message", "what happened?\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(home.path(), &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(out.stdout, b"ok\n");
    let input = req[0]["input"].to_string();
    assert!(input.contains("shared-value") && !input.contains("private-only"));
    assert!(input.contains("[exit 0,") && !log.contains("[exit "));
    let root = transcript_path(home.path());
    for file in fs::read_dir(root.parent().unwrap()).unwrap().flatten() {
        assert!(
            !fs::read_to_string(file.path())
                .unwrap()
                .contains("private-only")
        );
    }
}

#[tokio::test]
async fn history_and_thinking_are_local_across_processes() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let (out, _) = common::run(dir, &["previous prompt"], vec![complete(vec![text("one")])]).await;
    assert!(out.status.success());
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/thinking full\r"),
            ("Thinking · full", "\x12prev"),
            ("previous prompt", "\r!\r"),
            ("Done in", "\x04"),
        ],
    );
    let summary = serde_json::json!({"type":"reasoning","summary":[{"type":"summary_text","text":"**Inspecting**\npublic summary"}],"encrypted_content":"opaque-secret"});
    let (out, req) = run_with(
        dir,
        &[],
        vec![complete(vec![
            summary,
            text("| A | B |\n| --- | --- |\n| 一 | 二 |"),
        ])],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert!(
        log.contains("public summary") && !log.contains("opaque-secret") && log.contains('┌'),
        "{log}"
    );
    assert_eq!(common::first_task(&req[0]), "previous prompt!");
    assert_eq!(req[0]["reasoning"]["summary"], "auto");
    let journals = fs::read_dir(dir.join(".novi/sessions"))
        .unwrap()
        .map(|e| fs::read_to_string(e.unwrap().path().join("history.jsonl")).unwrap())
        .collect::<String>();
    assert!(journals.contains("public summary") && !journals.contains("opaque-secret"));
}

#[tokio::test]
async fn expand_sits_on_the_summary_without_entering_history() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("Done in", "\x0f"),
            ("▸ Expand", "\x04"),
        ],
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![call("a", "true")]),
            complete(vec![text("done")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success());
    let (screen, history) = log.rsplit_once("\x1b[?1049l").unwrap();
    let row = screen
        .split("\x1b[K")
        .find(|row| row.contains("Ran ") && row.contains("Expand"))
        .unwrap();
    assert!(
        row.contains(" ├─ ")
            && row.contains("Ran ")
            && row.contains(" command")
            && row.contains("  \x1b[38;5;247m▸ Expand\x1b[0m"),
        "{row:?}"
    );
    assert!(!history.contains("Expand"));
}

#[tokio::test]
async fn click_command_tail_toggles_only_that_group_without_rerunning_it() {
    let home = tempdir().unwrap();
    fs::write(
        home.path().join("job"),
        "echo once >> runs\necho recent-error\necho last-error\necho hidden-detail\nexit 2",
    )
    .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("Done in", "\x0f"),
            // Expand follows the error preview. Collapse stays above the details.
            ("▸ Expand", "\x1b[<0;25;15M\x1b[<0;25;15m"),
            ("▾ Collapse", "\x1b[<0;21;11M\x1b[<0;21;11m"),
            ("▸ Expand", "\x04"),
        ],
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![call("a", "echo other-command")]),
            complete(vec![text("next"), call("b", "bash job")]),
            complete(vec![text("done")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    let (_, clicks) = log.split_once("Done in").unwrap();
    assert!(
        clicks.contains("  \x1b[38;5;247m▾ Collapse\x1b[0m"),
        "{clicks}"
    );
    assert_eq!(clicks.matches("hidden-detail").count(), 1, "{clicks}");
    assert!(
        !clicks.contains("echo other-command") && !clicks.contains("Copied"),
        "{clicks}"
    );
    assert!(
        out.status.success() && out.stdout.ends_with(b"done\n"),
        "{log}"
    );
    assert_eq!(
        fs::read_to_string(home.path().join("runs")).unwrap(),
        "once\n"
    );
}

#[tokio::test]
async fn live_tool_window_pauses_on_scroll_and_follows_again_at_the_bottom() {
    let home = tempdir().unwrap();
    let dir = home.path().to_owned();
    fs::write(
        dir.join("job"),
        r#"
wait_for() { until test -f "$1"; do sleep 0.01; done; }
echo waiting
wait_for opened
printf 'part-%02d\n' {1..11}
wait_for pinned
printf 'later-%02d\n' {1..3}
wait_for resumed
echo live-end
wait_for finish
"#,
    )
    .unwrap();
    let p = pty();
    let reader = interact_on(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("▾ Collapse", ""),
            ("waiting", ""),
            ("6–13/13", "\x1b[<64;10;12M"),
            ("3–10/13", ""),
            ("3–10/16", "\x1b[<65;10;12M\x1b[<65;10;12M"),
            ("9–16/16", ""),
            ("10–17/17", ""),
            ("Done in", "\x04"),
        ],
        move |marker| {
            let file = match marker {
                "waiting" => "opened",
                "3–10/13" => "pinned",
                "9–16/16" => "resumed",
                "10–17/17" => "finish",
                _ => return,
            };
            fs::write(dir.join(file), "").unwrap();
        },
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![call("a", "bash job")]),
            complete(vec![text("done")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout == b"done\n", "{log}");
    let pinned = log
        .split_once("3–10/13")
        .unwrap()
        .1
        .split_once("3–10/16")
        .unwrap()
        .0;
    assert!(!pinned.contains("later-"), "{pinned}");
    assert!(!pinned.contains("Running 1 command"), "{pinned}");
    assert!(log.contains("live-end"));
}

#[tokio::test]
async fn consecutive_calls_switch_the_open_preview_before_output_or_reply() {
    let home = tempdir().unwrap();
    let dir = home.path().to_owned();
    for name in ["first", "second"] {
        fs::write(
            dir.join(name),
            format!("until test -f {name}.go; do sleep 0.01; done\necho {name}-result"),
        )
        .unwrap();
    }
    let p = pty();
    let reader = interact_on(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("bash first", ""),
            ("bash second", ""),
            ("Done in", "\x04"),
        ],
        move |marker| {
            if let Some(name) = marker.strip_prefix("bash ") {
                fs::write(dir.join(format!("{name}.go")), "").unwrap();
            }
        },
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![call("one", "bash first"), call("two", "bash second")]),
            complete(vec![text("done")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    for command in ["bash first", "bash second"] {
        let end = log.find(command).unwrap();
        let frame = &log[..end + log[end..].find("\x1b[?2026l").unwrap()];
        let screen = last_screen(frame);
        assert!(
            screen.contains("▾ Collapse") && screen.matches("$ bash").count() == 1,
            "{screen}"
        );
        assert!(
            screen.contains(command) && !screen.contains("-result"),
            "{screen}"
        );
    }
    let screen = last_screen(&log);
    assert!(
        screen.contains("Ran 2 commands")
            && screen.contains("second-result")
            && !screen.contains("first-result"),
        "{screen}"
    );
}

#[tokio::test]
async fn streaming_previews_only_the_latest_tool_until_the_next_command() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let p = pty_rows(44);
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "one\r"),
            ("Done in", "two\r"),
            ("second reply", ""),
            ("Ask novi anything", "\x04"),
        ],
    );
    let stream = |reply: &str| {
        let delta = json!({"type":"response.output_text.delta", "delta":reply});
        let done = json!({"type":"response.completed", "response":complete(vec![text(reply)])});
        format!("data: {delta}\n\ndata: {done}\n\n").into()
    };
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![call("one", "printf 'first-%02d\\n' {1..20}")]),
            stream("first reply"),
            complete(vec![call("two", "printf 'second-%02d\\n' {1..20}")]),
            stream("second reply"),
        ],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    let first = log.split_once("Done in").unwrap().0;
    assert!(
        first.contains("14–21/21") && first.contains("first-20"),
        "{first}"
    );
    let screen = last_screen(&log);
    assert!(
        out.status.success() && screen.contains("first reply") && screen.contains("second reply"),
        "{screen}"
    );
    assert!(
        screen.contains("▸ Expand") && !screen.contains("first-20"),
        "{screen}"
    );
    assert!(
        screen.contains("▾ Collapse")
            && screen.contains("second-20")
            && !screen.contains("second-12"),
        "{screen}"
    );
}

#[tokio::test]
async fn streamed_reply_leaves_open_tool_rows_and_reading_position_intact() {
    use serde_json::json;
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};
    let home = tempdir().unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    // Leave room for the framed prompt, open tool and ten reply rows before scrolling.
    let p = pty_rows(40);
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("TERM", "xterm-256color")
        .env("PATH", "/bin:/usr/bin")
        .env("HOME", home.path())
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .current_dir(home.path())
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let reader = interact_on(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("Ran ", "\x0f"),
            ("▸ Expand", "\x1b[<0;21;12M\x1b[<0;21;12m"),
            ("1–8/13", ""),
            ("answer-09", "\x1b[<65;10;14M"),
            ("4–11/13", ""),
            ("newer lines", ""),
            ("Ask novi anything", "\x1b[F"),
            ("answer-39", "\x04"),
        ],
        move |marker| {
            if matches!(marker, "1–8/13" | "4–11/13" | "newer lines") {
                tx.send(()).unwrap();
            }
        },
    );
    let stream = async {
        let mut socket = server.accept().await.unwrap().0;
        common::read_request(&mut socket, None).await;
        let first = complete(vec![call("a", "printf 'tool-%02d\\n' {1..12}")]);
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{first}").as_bytes()).await.unwrap();
        drop(socket);
        let mut socket = server.accept().await.unwrap().0;
        common::read_request(&mut socket, None).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut full = String::new();
        for range in [0..10, 10..40] {
            rx.recv().await.unwrap();
            let chunk = range
                .map(|n| format!("answer-{n:02}\n"))
                .collect::<String>();
            full.push_str(&chunk);
            let event = json!({"type":"response.output_text.delta", "delta":chunk});
            socket
                .write_all(format!("data: {event}\n\n").as_bytes())
                .await
                .unwrap();
        }
        rx.recv().await.unwrap();
        let done = json!({"type":"response.completed", "response":complete(vec![text(&full)])});
        socket
            .write_all(format!("data: {done}\n\n").as_bytes())
            .await
            .unwrap();
    };
    let (out, _) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(child.wait_with_output(), stream)
    })
    .await
    .unwrap();
    let out = out.unwrap();
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(
        String::from_utf8(out.stdout)
            .unwrap()
            .matches("answer-39")
            .count(),
        1
    );
    let reveal = log
        .split_once("1–8/13")
        .unwrap()
        .1
        .split_once("answer-09")
        .unwrap()
        .0;
    assert!(!reveal.contains("/23"), "reply changed the tool row count");
    assert!(!reveal.contains("tool-08"), "reply scrolled the tool pane");
    assert_eq!(reveal.matches("answer-00").count(), 1);
    assert!(
        reveal
            .split("\x1b[?2026l")
            .filter(|frame| frame.contains("answer-"))
            .count()
            > 1,
        "reply displayed the entire delta at once"
    );
    let streaming = log
        .split_once("Write to the model")
        .unwrap()
        .1
        .split_once("newer lines")
        .unwrap()
        .0;
    assert!(!streaming.contains("\x1b[2J"), "reflow cleared the screen");
    assert!(
        !streaming.contains("Write to the model"),
        "repainted the prompt"
    );
    let pinned = log
        .split_once("4–11/13")
        .unwrap()
        .1
        .split_once("Ask novi anything")
        .unwrap()
        .0;
    assert!(
        !pinned.contains("answer-39") && pinned.contains("tool-03"),
        "{pinned}"
    );
}

#[tokio::test]
async fn drag_at_tool_window_edge_scrolls_and_copies_only_source_text() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let home = tempdir().unwrap();
    let body = (1..=16)
        .map(|n| format!("row-{n:02}\n"))
        .collect::<String>();
    fs::write(home.path().join("example.txt"), &body).unwrap();
    let read = serde_json::json!({"type":"function_call","name":"read","call_id":"read",
        "arguments":r#"{"path":"example.txt"}"#});
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("Done in", "\x0f"),
            ("▸ Expand", "\x1b[<0;19;12M\x1b[<0;19;12m"),
            ("row-06", "\x1b[<0;1;10M\x1b[<32;60;15M"),
            ("row-16", "\x1b[<0;60;15m"),
            ("\x1b]52;c;", "\x04"),
        ],
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![complete(vec![read]), complete(vec![text("done")])],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .env("SSH_CONNECTION", "fake")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success());
    let copy = log
        .split_once("\x1b]52;c;")
        .unwrap()
        .1
        .split_once('\x07')
        .unwrap()
        .0;
    assert_eq!(STANDARD.decode(copy).unwrap(), body.trim_end().as_bytes());
    assert!(!log.contains("newer lines"));
}

#[tokio::test]
async fn ctrl_o_toggles_only_the_latest_bounded_preview() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "one\r"),
            ("Done in", "two\r"),
            // Scrolling the first receipt back into view can repeat "Done in".
            ("second reply", ""),
            ("Ask novi anything", "\x0f\x0f\x04"),
        ],
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![call("one", "echo earlier-output")]),
            complete(vec![text("first reply")]),
            complete(vec![call("two", "printf 'detail-%02d\\n' {1..30}")]),
            complete(vec![text("second reply")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    let (screen, history) = log.rsplit_once("\x1b[?1049l").unwrap();
    let toggles = screen.split_once("second reply").unwrap().1;
    assert!(out.status.success());
    assert!(toggles.contains("1–8/31") && toggles.contains('┃'));
    assert!(toggles.contains("detail-07") && !toggles.contains("detail-08"));
    assert!(!toggles.contains("earlier-output"));
    assert!(!history.contains("detail-07"));
}

#[tokio::test]
async fn click_opens_a_bounded_tool_window_and_wheel_scrolls_only_its_contents() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("Done in", "\x0f"),
            ("▸ Expand", "\x1b[<0;21;12M\x1b[<0;21;12m"),
            ("detail-07", "\x1b[<65;10;10M"),
            ("detail-10", "\x1b[<64;10;10M"),
            ("detail-01", "\x1b[<64;10;2M"),
            ("newer lines", "\x04"),
        ],
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![call("a", "printf 'detail-%02d\\n' {1..30}")]),
            complete(vec![text("done")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    let (screen, history) = log.rsplit_once("\x1b[?1049l").unwrap();
    let (_, clicks) = screen.split_once("Done in").unwrap();
    assert!(out.status.success() && out.stdout == b"done\n", "{log}");
    assert!(
        clicks.contains("1–8/31") && clicks.contains("4–11/31"),
        "{clicks}"
    );
    let (_, down) = clicks.split_once("4–11/31").unwrap();
    let (_, up) = down.split_once("1–8/31").unwrap();
    assert!(
        up.contains("newer lines") && !clicks.contains("detail-11"),
        "{clicks}"
    );
    assert!(!history.contains("detail-30") && !history.contains("1–8/31"));
}

#[tokio::test]
async fn native_tools_show_targets_without_shell_prompts_and_replay_the_same() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::write(dir.join("one.txt"), "first-body").unwrap();
    fs::write(dir.join("two.txt"), "second-body").unwrap();
    let read = serde_json::json!({"type":"function_call","name":"read","call_id":"native-1",
        "arguments":serde_json::json!({"files":["one.txt","two.txt"]}).to_string()});
    let write = serde_json::json!({"type":"function_call","name":"write","call_id":"native-2",
        "arguments":serde_json::json!({"path":"saved.txt","content":"private-new-body"}).to_string()});
    for resume in [false, true] {
        let p = pty();
        let (args, responses, trigger) = if resume {
            (vec!["-c"], vec![], "Ask novi anything")
        } else {
            (
                vec![],
                vec![
                    complete(vec![read.clone(), write.clone()]),
                    complete(vec![text("done")]),
                ],
                "Done in",
            )
        };
        let toggle = if resume { "\x0f" } else { "\x0f\x0f" };
        let mut script = vec![(trigger, toggle), ("second-body", "\x04")];
        if !resume {
            script.insert(0, ("Ask novi anything", "go\r"));
        }
        let reader = interact(p.master, &script);
        let (out, _) = run_with(dir, &args, responses, |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        let screen = last_screen(&log);
        assert!(
            out.status.success() && screen.contains("Read 2 files, wrote 1 file"),
            "{log}"
        );
        assert!(
            log.contains("one.txt")
                && log.contains("saved.txt")
                && !log.contains("private-new-body")
        );
        assert!(
            screen.contains("› read ") && screen.contains("› write ") && !log.contains("[exit 0,"),
            "{log}"
        );
    }
}

#[tokio::test]
async fn nested_arrow_functions_do_not_block_tool_preview_or_reply() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let last = format!("x{}", ")".repeat(20));
    let source = "(x) => f(\n".repeat(20) + &last;
    fs::write(home.path().join("nested.ts"), &source).unwrap();
    let read = json!({"type":"function_call","name":"read","call_id":"r",
        "arguments":json!({"path":"nested.ts"}).to_string()});
    let reply = format!("```js\n{}\n```\nfinished", source.replace('\n', ""));
    let p = pty();
    let reader = interact(
        p.master,
        &[("Ask novi anything", "go\r"), ("Done in", "\x04")],
    );
    let responses = vec![complete(vec![read]), complete(vec![text(&reply)])];
    let (out, requests) = run_with(home.path(), &[], responses, |cmd| {
        cmd.env("TERM", "xterm-256color")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && log.contains("finished"), "{log}");
    let items = requests[1]["input"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|i| i["output"].as_str().is_some_and(|s| s.contains(&last)))
    );
}

#[tokio::test]
async fn expanded_code_and_edits_keep_their_colors_on_replay() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::write(dir.join("main.rs"), "fn before() {}\n").unwrap();
    let read = json!({"type":"function_call","name":"read","call_id":"r",
        "arguments":json!({"path":"main.rs"}).to_string()});
    let edit = json!({"type":"function_call","name":"edit","call_id":"e",
        "arguments":json!({"path":"main.rs","old":"before","new":"after"}).to_string()});
    let mut responses = vec![complete(vec![read, edit]), complete(vec![text("done")])];
    for resume in [false, true] {
        let p = pty();
        let script = if resume {
            [
                ("Ask novi anything", "\x1bo"),
                ("+fn after() {}", "/theme light\r"),
                ("Theme: light", "\x04"),
            ]
        } else {
            [
                ("Ask novi anything", "go\r"),
                ("Done in", "\x1bo"),
                ("+fn after() {}", "\x04"),
            ]
        };
        let reader = interact(p.master, &script);
        let args: &[&str] = if resume { &["-c"] } else { &[] };
        let (out, _) = run_with(dir, args, std::mem::take(&mut responses), |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        assert!(out.status.success() && !out.stdout.contains(&0x1b), "{log}");
        let mut colors = log
            .split("1 | \x1b[0m\x1b[38;2;")
            .skip(1)
            .filter_map(|s| s.split_once('m').map(|(color, _)| color));
        let dark = colors.next().expect("numbered source with syntax colors");
        assert!(
            log.contains("\x1b[38;5;240m ╰─ \x1b[0m\x1b[38;5;78m✓\x1b[0m \x1b[38;5;247mDone in "),
            "missing dark receipt, resume={resume}"
        );
        if resume {
            assert!(
                log.contains(
                    "\x1b[38;5;250m ╰─ \x1b[0m\x1b[38;5;28m✓\x1b[0m \x1b[38;5;241mDone in "
                ),
                "missing light receipt after theme switch"
            );
            assert!(colors.any(|color| color != dark), "{log}");
        }
        assert!(
            log.contains("\x1b[38;5;203m-fn before() {}\x1b[0m"),
            "{log}"
        );
        assert!(log.contains("\x1b[38;5;78m+fn after() {}\x1b[0m"), "{log}");
        assert!(
            !fs::read_to_string(transcript_path(dir))
                .unwrap()
                .contains("\\u001b")
        );
    }
}

#[tokio::test]
async fn tool_batches_expand_and_collapse_together() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/mouse off\r"),
            ("Mouse off", "go\r"),
            ("Done in", "\x1bo"),
            ("second-body", "\x1bo\x04"),
        ],
    );
    let mut failed = call("c", "");
    failed["arguments"] = serde_json::json!({
        "command": "set -eu\necho broken\nprintf '%073d续行内容\\n' 0\nexit 3",
        "description": "检查隔离环境",
    })
    .to_string()
    .into();
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![
                call("a", "echo first-body"),
                call("b", "echo second-body"),
                failed,
            ]),
            complete(vec![text("done")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .env("COLORTERM", "truecolor")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(
        out.status.success()
            && !log.contains("▸ Expand")
            && !log.contains("▾ Collapse")
            && log.contains(concat!(
                "\x1b[38;2;85;85;92m ├─ \x1b[0m",
                "\x1b[38;2;156;156;161mRan 3 commands\x1b[0m",
            ))
            && log.contains("first-body")
            && log.contains("\x1b[38;2;156;156;161m检查隔离环境\x1b[0m")
            && log.contains("\x1b[38;2;255;77;141m$ \x1b[0m\x1b[38;2;156;156;161mset -eu")
            && log.contains("\x1b[38;2;85;85;92m │    \x1b[0m\x1b[38;2;156;156;161mecho broken")
            && log.contains("\x1b[38;2;156;156;161mbroken\x1b[0m")
            && log
                .contains("\x1b[38;2;85;85;92m │    \x1b[0m\x1b[38;2;156;156;161m续行内容\x1b[0m")
            && !log.contains("[exit ")
            && !log.contains("1 failed"),
        "{log}"
    );
}

#[tokio::test]
async fn esc_keeps_visible_text_but_never_executes_incomplete_call() {
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};
    let home = tempdir().unwrap();
    let p = pty();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "hello\r"),
            ("visible-fragment", "\x1b"),
            ("Interrupted", "\x04"),
        ],
    );
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("TERM", "xterm-256color")
        .env("HOME", home.path())
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .current_dir(home.path())
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), server.accept())
        .await
        .unwrap()
        .unwrap();
    common::read_request(&mut socket, None).await;
    let tool = serde_json::json!({"type":"response.output_item.done","item":call("bad","touch forbidden")});
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {tool}\n\ndata: {{\"type\":\"response.output_text.delta\",\"delta\":\"visible-fragment\"}}\n\n").as_bytes()).await.unwrap();
    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    reader.join().unwrap();
    assert!(output.status.success() && output.stdout.is_empty());
    let saved = fs::read_to_string(transcript_path(home.path())).unwrap();
    assert!(
        saved.contains("visible-fragment")
            && saved.contains("[interrupted]")
            && !saved.contains("forbidden")
    );
    assert!(!home.path().join("forbidden").exists());
}

#[tokio::test]
async fn word_delete_redo_external_editor_and_model_switch() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/model other\r"),
            ("Model: other", "/effort low\r"),
            ("Effort: low", "keep delete\x17\x1f\x19\x07"),
            ("keep edited", "\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(home.path(), &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .env("VISUAL", "/bin/sh -c 'printf edited >> \"$1\"' editor")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(req[0]["model"], "other");
    assert_eq!(req[0]["reasoning"]["effort"], "low");
    assert_eq!(common::first_task(&req[0]), "keep edited");
}

#[tokio::test]
async fn websocket_steer_waits_for_continuation_and_records_once() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio::{net::TcpListener, process::Command};
    use tokio_tungstenite::{accept_async, tungstenite::Message};
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"mid_turn_steering":true}"#,
    )
    .unwrap();
    fs::create_dir(dir.join(".novi/commands")).unwrap();
    fs::write(dir.join(".novi/commands/detail.md"), "more $ARGUMENTS").unwrap();
    let p = pty();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("Write to the model", "follow me\r/detail detail\r"),
            ("Done in", "\x04"),
        ],
    );
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("TERM", "xterm")
        .env("HOME", dir)
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .current_dir(dir)
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
        .wait_with_output();
    let respond = async {
        let (s, _) = server.accept().await.unwrap();
        let mut socket = accept_async(s).await.unwrap();
        let create: Value =
            serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(create["type"], "response.create");
        socket
            .send(Message::text(
                json!({"type":"response.created","response":{"id":"r1"}}).to_string(),
            ))
            .await
            .unwrap();
        let msg: Value =
            serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(
            msg,
            json!({"type":"response.steer","previous_response_id":"r1","input":"follow me"})
        );
        let second: Value =
            serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(second["input"], "more detail");
        for event in [
            json!({"type":"response.steer.accepted"}),
            json!({"type":"response.steer.accepted"}),
            json!({"type":"response.completed","response":complete(vec![text("first")])}),
            json!({"type":"response.created","response":{"id":"r2"}}),
            json!({"type":"response.completed","response":complete(vec![text("second")])}),
        ] {
            socket.send(Message::text(event.to_string())).await.unwrap();
        }
    };
    let (out, _) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(child, respond)
    })
    .await
    .unwrap();
    let out = out.unwrap();
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(out.stdout, b"firstsecond\n");
    let screen = last_screen(&log);
    assert!(screen.contains(" │ more detail"), "{screen}");
    let saved: Value = serde_json::from_slice(&fs::read(transcript_path(dir)).unwrap()).unwrap();
    assert_eq!(saved["items"][2]["role"], "user");
    assert_eq!(saved["items"][2]["content"][0]["text"], "follow me");
    assert_eq!(saved.to_string().matches("follow me").count(), 1);
    assert_eq!(saved["items"][3]["content"][0]["text"], "more detail");
    assert_eq!(saved.to_string().matches("more detail").count(), 1);
}

#[tokio::test]
async fn status_line_unknown_command_and_picker_management_are_local() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let (out, _) = common::run(home, &["first"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success());
    fs::write(
        home.join(".novi/config.json"),
        r#"{"status_line":"echo local-footer"}"#,
    )
    .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("local-footer", "/quti\r"),
            ("Did you mean /quit?", "\x15/resume\r"),
            ("No matching sessions", "\x01"),
            ("Enter resume", "\x12"),
            ("New session title", "\x15new-title\r"),
            ("new-title", "\x1b"),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, _) = run_with(home, &[], vec![], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{log}");
    let info = fs::read_to_string(transcript_path(home).with_file_name("session.json")).unwrap();
    assert!(info.contains("new-title") && !info.contains("firstnew-title"));
}

#[tokio::test]
async fn finished_shell_output_stays_bounded_including_wrapped_lines_and_replay() {
    let home = tempdir().unwrap();
    fs::write(home.path().join("job"), "printf 'result-%02d\\n' {1..18}").unwrap();
    fs::write(
        home.path().join("wide"),
        "printf 'start-wide%0900dend-wide\\n' 0",
    )
    .unwrap();
    for (args, keys) in [
        (
            vec![],
            vec![
                ("Ask novi anything", "!!bash wide\r"),
                ("Ask novi anything", "!bash job\r"),
                ("with your next message", "\x1b[<64;10;16M"),
                ("8–15/18", "\x1b[<65;10;16M"),
                ("11–18/18", "\x04"),
            ],
        ),
        (vec!["-c"], vec![("Ask novi anything", "\x04")]),
    ] {
        let p = pty();
        let reader = interact(p.master, &keys);
        let (out, _) = run_with(home.path(), &args, vec![], |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        let (screen, history) = log.rsplit_once("\x1b[?1049l").unwrap();
        assert!(out.status.success() && out.stdout.is_empty());
        assert!(screen.contains("11–18/18"), "missing bounded result");
        let rows = last_screen(&log);
        assert!(
            rows.contains("result-18") && !rows.contains("result-10"),
            "{rows}"
        );
        assert_eq!(screen.contains("end-wide"), args.is_empty());
        assert!(!rows.contains("start-wide"));
        assert!(!history.contains("result-") && !history.contains("end-wide"));
    }
}

#[tokio::test]
async fn bottom_command_output_scrolls_independently_and_resumes_following() {
    for local in [false, true] {
        let home = tempdir().unwrap();
        let dir = home.path().to_owned();
        fs::write(
            dir.join("job"),
            r#"
printf 'build-%02d\n' {1..12}
until test -f pinned; do sleep 0.01; done
printf 'build-%02d\n' {13..15}
until test -f resumed; do sleep 0.01; done
echo build-final
sleep 60
"#,
        )
        .unwrap();
        let p = pty();
        let reader = interact_on(
            p.master,
            &[
                (
                    "Ask novi anything",
                    if local { "!!bash job\r" } else { "go\r" },
                ),
                (
                    if local {
                        "Running Bash"
                    } else {
                        "▾ Collapse"
                    },
                    if local { "" } else { "\x0f" },
                ),
                ("9–12/12", "\x1b[<64;10;17M"),
                ("6–9/12", ""),
                ("6–9/15", "\x1b[<65;10;17M\x1b[<65;10;17M"),
                ("12–15/15", ""),
                ("build-final", "\x1b"),
                ("Interrupted", "\x04"),
            ],
            move |marker| {
                if marker == "6–9/12" {
                    fs::write(dir.join("pinned"), "").unwrap();
                } else if marker == "12–15/15" {
                    fs::write(dir.join("resumed"), "").unwrap();
                }
            },
        );
        let responses = if local {
            vec![]
        } else {
            vec![complete(vec![call("a", "bash job")])]
        };
        let (out, _) = run_with(home.path(), &[], responses, |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        let before = log.split_once("6–9/12").unwrap().0;
        assert!(
            before.contains("bash job") && before.contains("9–12/12"),
            "{log}"
        );
        let pinned = log
            .split_once("6–9/12")
            .unwrap()
            .1
            .split_once("6–9/15")
            .unwrap()
            .0;
        assert!(
            pinned.contains("build-06")
                && !pinned.contains("build-15")
                && !pinned.contains("bash job"),
            "{pinned}"
        );
        assert!(
            !log.contains("newer lines") && out.status.success() && out.stdout.is_empty(),
            "{log}"
        );
    }
}

#[tokio::test]
async fn folded_command_appears_once_and_keeps_the_newest_output() {
    let home = tempdir().unwrap();
    fs::write(
        home.path().join("preview-job"),
        "until test -f folded; do sleep 0.01; done\nprintf 'oldest-line\\nsecond-line\\nthird-line\\nfourth-line\\ntail-ready\\n'; sleep 60",
    )
    .unwrap();
    for height in [28, 10] {
        let p = pty();
        rustix::termios::tcsetwinsize(
            &p.slave,
            rustix::termios::Winsize {
                ws_col: 100,
                ws_row: height,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .unwrap();
        let folded = home.path().join("folded");
        let _ = fs::remove_file(&folded);
        let reader = interact_on(
            p.master,
            &[
                ("Ask novi anything", "go\r"),
                ("▾ Collapse", "\x0f"),
                ("▸ Expand", ""),
                ("tail-ready", "\x1b"),
                ("Interrupted", "\x04"),
            ],
            move |marker| {
                if marker == "▸ Expand" {
                    fs::write(&folded, "").unwrap();
                }
            },
        );
        let (out, _) = run_with(
            home.path(),
            &[],
            vec![complete(vec![call("preview", "bash preview-job")])],
            |cmd| {
                cmd.env("TERM", "xterm-256color")
                    .env("COLORTERM", "truecolor")
                    .stdin(p.slave.try_clone().unwrap())
                    .stderr(p.slave);
            },
        )
        .await;
        let log = reader.join().unwrap();
        assert!(out.status.success() && out.stdout.is_empty(), "{log}");
        let updates = log.split_once("tail-ready").unwrap().0;
        let before_command = updates.split_once("bash preview-job").unwrap().0;
        let dim = "\x1b[38;2;156;156;161m";
        assert!(updates.contains(&format!("{dim}bash preview-job\x1b[0m")));
        assert!(before_command.contains(&format!("{dim}Running 1 command")));
        assert!(updates.contains(&format!("{dim}Running Bash…\x1b[0m")));
        // Growing the output tail moves the command to another row. Count it
        // once per paint, not across successive screen updates.
        for frame in updates.split("\x1b[?25l") {
            assert!(frame.matches("bash preview-job").count() <= 1, "{frame}");
        }
        assert!(
            updates.contains("fourth-line")
                && updates.contains("third-line") == (height == 28)
                && !updates.contains("oldest-line"),
            "{updates}"
        );
        assert!(updates.contains("\x1b[1;38;2;164;139;255m"));
    }
}

#[tokio::test]
async fn live_tail_after_capture_limit_can_be_cancelled_before_exit() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("live-tail-ready", "\x1b"),
            ("Interrupted", "\x04"),
        ],
    );
    fs::write(home.join("job"),"printf '%050000d\\n' 0; echo API_KEY=hide-this-value; echo live-tail-ready; sleep 60; touch forbidden").unwrap();
    let command = "bash job";
    let (out,_)=run_with(home,&[],vec![complete(vec![serde_json::json!({"type":"function_call","name":"bash","arguments":serde_json::json!({"command":command,"timeout_s":5}).to_string(),"call_id":"a"})])],|cmd|{cmd.env("TERM","xterm").stdin(p.slave.try_clone().unwrap()).stderr(p.slave);}).await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert!(!home.join("forbidden").exists());
    assert!(!log.contains("hide-this-value"));
}

#[tokio::test]
async fn local_image_snapshot_is_confirmed_once_and_survives_source_removal() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let old = dir.join(".novi/sessions/old");
    fs::create_dir_all(&old).unwrap();
    image::RgbImage::new(1, 2)
        .save(dir.join("shot.png"))
        .unwrap();
    fs::write(old.join("transcript.json"),serde_json::json!({"items":[{"type":"message","role":"user","content":[{"type":"input_image","path":"shot.png"}]}]}).to_string()).unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "inspect\r"),
            // The absolute temp path changes where the question wraps on Linux.
            ("[y/N]", "y\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(
        dir,
        &["--resume", "old"],
        vec![complete(vec![text("ok")])],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    let before_answer = log.split_once("[y/N]").unwrap().0;
    let prompt = last_screen(&format!("{before_answer}\x1b[K")).replace('\n', "");
    assert!(
        prompt.contains("shot.png") && prompt.contains("send it to the model?"),
        "{prompt}"
    );
    let image = &req[0]["input"][0]["content"][0];
    assert!(
        image["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    assert!(image.get("path").is_none());
    let journal = fs::read_to_string(old.join("history.jsonl")).unwrap();
    assert_eq!(journal.matches("Viewed 1 image · 1×2").count(), 1);
    assert!(!req[0]["input"].to_string().contains("view_image"));
    let p = pty();
    let reader = interact(p.master, &[("Viewed 1 image", "\x04")]);
    let (out, _) = run_with(dir, &["--resume", "old"], vec![], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let replay = reader.join().unwrap();
    assert!(out.status.success() && !replay.contains("[y/N]"));
    fs::remove_file(dir.join("shot.png")).unwrap();
    let (out, resumed) = common::run(dir, &["-c", "again"], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success());
    assert_eq!(resumed[0]["input"][0]["content"][0], *image);
}

#[tokio::test]
async fn multiline_vertical_edit_preserves_draft_and_columns() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            (
                "Ask novi anything",
                "\x1b[200~one\n中a\nend\x1b[201~\x1b[AX\r",
            ),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(home.path(), &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(common::first_task(&req[0]), "one\n中aX\nend");
}

#[tokio::test]
async fn inline_images_and_multiple_drops_reach_the_same_request() {
    let home = tempdir().unwrap();
    let dir = home.path();
    for name in ["a.png", "b b.png", "c.png"] {
        image::RgbImage::new(2, 1).save(dir.join(name)).unwrap();
    }
    let p = pty();
    let reader = interact(
        p.master,
        &[
            (
                "Ask novi anything",
                "compare a.png with \x1b[200~'b b.png' c.png\x1b[201~\r",
            ),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(dir, &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(req[0]["input"][0]["content"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn edited_image_survives_rejection_and_html_uses_snapshot() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let source = dir.join("photo.png");
    image::RgbImage::new(6, 3).save(&source).unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "see \x1b[200~photo.png\x1b[201~"),
            ("[Image #1]", "\x18\x05"),
            ("more text", "\r"),
            ("Done in", "/export view.html\r"),
            ("exported view.html", "\x04"),
        ],
    );
    let (out, requests) = run_with(
        dir,
        &[],
        vec![
            serde_json::json!({"error":{"code":"invalid_image","message":"invalid image format"}}),
            complete(vec![text("<script>alert(1)</script>")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm")
                .env(
                    "VISUAL",
                    "/bin/sh -c 'printf \" more text\" >> \"$1\"; rm photo.png' editor",
                )
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && !source.exists(), "{log}");
    assert!(log.contains("6×3") && log.contains("omitted images"));
    assert!(requests[0]["input"].to_string().contains("data:image/png"));
    assert!(!requests[1]["input"].to_string().contains("data:image"));
    let html = fs::read_to_string(dir.join("view.html")).unwrap();
    assert!(
        html.contains("<img")
            && html.contains("data:image/png;base64,")
            && !html.contains("<script>")
    );
    let journal = fs::read_to_string(transcript_path(dir).with_file_name("history.jsonl")).unwrap();
    assert!(journal.contains("snapshot") && !journal.contains("base64"));
}

#[tokio::test]
async fn osc_theme_help_and_saved_editor_preferences() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let p = pty();
    // Force the compact shortcut sheet to paginate even with no active turn.
    rustix::termios::tcsetwinsize(
        &p.slave,
        rustix::termios::Winsize {
            ws_col: 80,
            ws_row: 12,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "\x1b]11;rgb:ffff/ffff/ffff\x07?"),
            ("Shortcuts  1/", "\x1b[B"),
            ("Shortcuts  2/", "?"),
            ("Ask novi anything", "/theme\r"),
            ("follow terminal background", "\x0e\r"),
            ("Theme: dark", "/mouse off\r"),
            ("Mouse off", "/vim on\r"),
            ("Vim on", "hello\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, requests) = run_with(dir, &[], vec![complete(vec![text("hello!")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert!(log.contains("\x1b[1;38;5;62m"));
    assert_eq!(common::first_task(&requests[0]), "hello");
    let cfg: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join(".novi/config.json")).unwrap()).unwrap();
    assert_eq!(
        cfg,
        serde_json::json!({"mouse":false,"theme":"dark","editor_mode":"vim"})
    );
}

#[tokio::test]
async fn vim_visual_and_double_escape_handle_multiline_drafts() {
    let tmp = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "discard\x1b"),
            ("Esc again", "\x1b"),
            ("Ask novi anything", "/vim on\r"),
            ("Vim on", "\x1b[200~one two\nthree\x1b[201~\x1b"),
            ("NORMAL", "0ciw四\x1b"),
            ("NORMAL", "k0v"),
            ("VISUAL", "lldA!\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, requests) = run_with(tmp.path(), &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(common::first_task(&requests[0]), "two!\n四");
}

#[tokio::test]
async fn streamed_rows_stay_pinned_until_end_scroll_or_click_on_newer_lines() {
    use serde_json::json;
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};
    let home = tempdir().unwrap();
    let p = pty();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("TERM", "xterm")
        .env("HOME", home.path())
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .current_dir(home.path())
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let reader = std::thread::spawn(move || {
        let mut terminal = fs::File::from(p.master);
        let mut buf = [0; 4096];
        let mut log = Vec::new();
        for (marker, keys) in [
            ("Ask novi anything", "go\r"),
            ("line-39", "\x1b[<64;8;6M"),
            ("3 newer lines", ""),
            ("~120 tokens", "\x1b[F"),
            ("line-59", "\x1b[<64;8;6M"),
            ("3 newer lines", "\x1b[<65;8;6M"),
            ("line-59", "\x1b[<64;8;6M"),
            ("3 newer lines", "click-latest"),
            ("line-59", ""),
            ("line-64", "\x1b[5~"),
            ("16 newer lines", ""),
            ("Ask novi anything", "\x1b[F"),
            ("line-69", "\x04"),
        ] {
            let start = log.len();
            while !log[start..]
                .windows(marker.len())
                .any(|s| s == marker.as_bytes())
            {
                let n = terminal.read(&mut buf).unwrap_or(0);
                assert_ne!(n, 0, "missing {marker}");
                log.extend_from_slice(&buf[..n]);
            }
            if keys.is_empty() {
                tx.send(()).unwrap();
            }
            if keys == "click-latest" {
                let frame = String::from_utf8_lossy(&log);
                let before = frame.rsplit_once("3 newer lines").unwrap().0;
                let row = before
                    .rsplit_once(";1H")
                    .unwrap()
                    .0
                    .rsplit_once("\x1b[")
                    .unwrap()
                    .1;
                write!(terminal, "\x1b[<0;9;{row}M\x1b[<0;9;{row}m").unwrap();
            } else {
                terminal.write_all(keys.as_bytes()).unwrap();
            }
        }
        let _ = terminal.read_to_end(&mut log);
        String::from_utf8(log).unwrap()
    });
    let stream = async {
        let mut socket = server.accept().await.unwrap().0;
        common::read_request(&mut socket, None).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut full = String::new();
        for range in [0..40, 40..60, 60..65, 65..70] {
            if !full.is_empty() {
                rx.recv().await.unwrap();
            }
            let chunk = range.map(|n| format!("line-{n:02}\n")).collect::<String>();
            full.push_str(&chunk);
            let delta = json!({"type":"response.output_text.delta", "delta":chunk});
            socket
                .write_all(format!("data: {delta}\n\n").as_bytes())
                .await
                .unwrap();
        }
        let done = json!({"type":"response.completed", "response":complete(vec![text(&full)])});
        socket
            .write_all(format!("data: {done}\n\n").as_bytes())
            .await
            .unwrap();
    };
    let (out, _) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(child.wait_with_output(), stream)
    })
    .await
    .unwrap();
    assert!(out.unwrap().status.success());
    let log = reader.join().unwrap();
    let streaming = log
        .split_once("line-39")
        .unwrap()
        .1
        .split_once("~120 tokens")
        .unwrap()
        .0;
    assert!(
        streaming.contains("Writing…"),
        "animated the streaming label"
    );
    assert!(
        streaming.contains("\x1b[?2026l\x1b[?2026h"),
        "missing frame sync"
    );
    assert!(
        !streaming.contains("\x1b[2K"),
        "erased a row before writing it"
    );
    // The renderer only writes changed rows. No repaint of row 1 while reading.
    let pinned = log
        .split_once("3 newer lines")
        .unwrap()
        .1
        .split_once("~120 tokens")
        .unwrap()
        .0;
    assert!(
        pinned.contains("23 newer lines") && !pinned.contains("\x1b[1;1H"),
        "{pinned:?}"
    );
    let committed = log
        .split_once("16 newer lines")
        .unwrap()
        .1
        .split_once("Ask novi anything")
        .unwrap()
        .0;
    assert!(!committed.contains("\x1b[1;1H"), "{committed:?}");
}

#[tokio::test]
async fn streaming_table_and_syntax_stay_visible_while_ctrl_c_clears_the_draft() {
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};
    let tmp = tempdir().unwrap();
    let p = pty();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("┌", ""),
            ("\x1b[38;2;", ""),
            ("▌ ☑ ", ""),
            ("\x1b[1m正在输出\x1b[0m", "未发送的草稿"),
            ("未发送的草稿", "\x03"),
            ("Write to the model", "\x03"),
            ("Interrupted", "\x04"),
        ],
    );
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("TERM", "xterm")
        .env("HOME", tmp.path())
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .current_dir(tmp.path())
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), server.accept())
        .await
        .unwrap()
        .unwrap();
    common::read_request(&mut socket, None).await;
    let body = format!(
        "{}预览续行。\n| A | B |\n| :- | -: |\n| 一 | 二 |\n\n```rust\nfn f() {{\n    /* test\n       comment */\n}}\n```\n> - [x] **正在输出",
        "文".repeat(37)
    );
    let delta = serde_json::json!({"type":"response.output_text.delta","delta":body});
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {delta}\n\n").as_bytes()).await.unwrap();
    let out = tokio::time::timeout(Duration::from_secs(6), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{log}");
    let reveal = log
        .split_once("文文")
        .unwrap()
        .1
        .split_once("正在输出")
        .unwrap()
        .0;
    assert!(
        reveal.contains("\x1b[?2026l"),
        "displayed the entire delta at once"
    );
    let row = log
        .split("\x1b[K")
        .find(|row| row.contains("预览续行。"))
        .unwrap();
    assert!(row.contains(" │  "), "{row:?}");
}

#[tokio::test]
async fn model_picker_keeps_terminal_reports_out_of_names_and_context_numbers_out_of_rows() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let p = pty();
    let mut models: Vec<_> = (0..12)
        .map(|n| json!({"id": format!("other-{n:02}"), "context_window":512000}))
        .collect();
    models.push(json!({"id":"test-model", "context_window":512000}));
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/model\r"),
            ("other-11", "other-0\x1b[>0;276;0c\x1b[I\x1b[<35;39;21M3\r"),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, _) = run_with(home.path(), &[], vec![json!({"data":models})], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success());
    assert!(!log.contains("0;276;0c") && log.contains("Model: other-03"));
    assert!(!log.contains("512000 ctx") && log.contains("13 of 13"));
    assert!(log.contains("filter: other-03") && log.contains("esc cancel"));
}

#[tokio::test]
async fn model_picker_reopens_on_the_custom_name_and_cancel_keeps_it() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let p = pty();
    rustix::termios::tcsetwinsize(
        &p.slave,
        rustix::termios::Winsize {
            ws_col: 40,
            ws_row: 8,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/model\r"),
            ("esc cancel", "自定义/模型\r"),
            ("Model: 自定义/模型", "\x1bp"),
            ("esc cancel", "\x1b[A\x1b"),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![json!({"data":[{"id":"model-a"},{"id":"model-b"}]})],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && log.contains("Use “自定义/模型”"));
    assert!(log.contains("❯ 自定义/模型  current"));
    let saved = fs::read(home.path().join(".novi/config.json")).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&saved).unwrap()["model"],
        "自定义/模型"
    );
}

#[tokio::test]
async fn model_picker_preserves_a_partially_edited_draft() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        process::Command,
    };
    let home = tempdir().unwrap();
    let p = pty();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "keep!\x1b[D\x1bp"),
            ("next-model", "\r"),
            ("Model: next-model", " this\r"),
            ("Done in", "\x04"),
        ],
    );
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", home.path())
        .env("TERM", "xterm")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .current_dir(home.path())
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let serve = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut head).await.unwrap() > 0);
        }
        assert!(head.starts_with("GET /v1/models"));
        let data = r#"{"data":[{"id":"next-model"}]}"#;
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()).as_bytes()).await.unwrap();
        let (mut socket, _) = listener.accept().await.unwrap();
        let req = common::read_request(&mut socket, None).await;
        let data = complete(vec![text("sent")]).to_string();
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()).as_bytes()).await.unwrap();
        req
    };
    let (out, req) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(child.wait_with_output(), serve)
    })
    .await
    .unwrap();
    let log = reader.join().unwrap();
    assert!(out.unwrap().status.success(), "{log}");
    assert_eq!(common::first_task(&req), "keep this!");
    assert_eq!(req["model"], "next-model");
}

#[tokio::test]
async fn per_model_image_limit_history_recall_and_fork_export() {
    use base64::prelude::*;
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"image_max_bytes":4000000,"model_image_max_bytes":{"test-model":1600}}"#,
    )
    .unwrap();
    let path = dir.join("color.png");
    image::RgbImage::from_fn(256, 256, |x, y| {
        image::Rgb([x as u8, y as u8, (x * y) as u8])
    })
    .save(&path)
    .unwrap();
    assert!(path.metadata().unwrap().len() > 1600);
    for (i, keys) in ["photo color.png\r", "\x1b[A\r"].into_iter().enumerate() {
        let p = pty();
        let reader = interact(
            p.master,
            &[("Ask novi anything", keys), ("Done in", "\x04")],
        );
        let (out, req) = run_with(dir, &[], vec![complete(vec![text("ok")])], |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        assert!(out.status.success(), "{log}");
        let url = req[0]["input"][0]["content"][1]["image_url"]
            .as_str()
            .unwrap();
        let data = BASE64_STANDARD
            .decode(url.split_once(',').unwrap().1)
            .unwrap();
        assert!(data.len() <= 1600, "{i}");
        assert!(image::load_from_memory(&data).unwrap().width() < 256);
    }
    fs::remove_file(path).unwrap();
    let source = transcript_path(dir)
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let local = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_novi"))
            .env_clear()
            .env("HOME", dir)
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let branch = local(&["sessions", "fork", &source]);
    let html = local(&["sessions", "export", branch.trim(), "--html"]);
    assert!(html.starts_with("<!doctype html>") && html.contains("data:image/png;base64,"));
}

#[tokio::test]
async fn references_in_code_and_literal_shell_input_do_not_run_or_attach() {
    let home = tempdir().unwrap();
    let dir = home.path();
    image::RgbImage::new(1, 1)
        .save(dir.join("example.png"))
        .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", " !touch forbidden # `example.png`\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(dir, &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert!(!dir.join("forbidden").exists());
    assert_eq!(req[0]["input"][0]["content"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn long_user_input_keeps_the_guide_while_editing_after_submit_and_on_resume() {
    let home = tempdir().unwrap();
    // Both the draft and the committed message must wrap before the wide glyph.
    let input = format!("{}中文尾部\n{}👩‍💻tail", "a".repeat(75), "文".repeat(38));
    let paste = format!("\x1b[200~{input}\x1b[201~");
    for resume in [false, true] {
        let p = pty();
        let reader = if resume {
            interact(p.master, &[("Ask novi anything", "\x04")])
        } else {
            interact(
                p.master,
                &[
                    ("Ask novi anything", &paste),
                    ("👩‍💻tail", "\r"),
                    ("Done in", ""),
                    ("Ask novi anything", "\x03"),
                    ("again to quit", "\x03"),
                ],
            )
        };
        let (args, responses) = if resume {
            (vec!["-c"], vec![])
        } else {
            (vec![], vec![complete(vec![text("ok")])])
        };
        let (out, requests) = run_with(home.path(), &args, responses, |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        if resume {
            assert!(out.status.success() && out.stdout.is_empty(), "{log}");
        } else {
            assert_eq!(out.status.code(), Some(130), "{log}");
            assert_eq!(out.stdout, b"ok\n");
            assert_eq!(common::first_task(&requests[0]), input);
        }
        let (screen, history) = log.rsplit_once("\x1b[?1049l").unwrap();
        for tail in ["中文尾部", "👩‍💻tail"] {
            let rows: Vec<_> = screen
                .split("\x1b[K")
                .filter(|row| row.contains(tail))
                .collect();
            assert!(
                !rows.is_empty() && rows.iter().all(|row| row.contains(" │ ")),
                "{rows:?}"
            );
            assert!(!history.contains(tail), "{history:?}");
        }
    }
}

#[tokio::test]
async fn long_reply_keeps_the_guide_on_screen_without_writing_to_shell_history() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[("Ask novi anything", "go\r"), ("Done in", "\x04")],
    );
    // 80 columns, minus the terminal's last column and the four-cell guide.
    let answer = format!(
        "{}写入提交正文。\n```\n{}code-tail\n```",
        "文".repeat(37),
        "x".repeat(75)
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![complete(vec![text(&answer)])],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, format!("{answer}\n").as_bytes());
    let (screen, history) = log.rsplit_once("\x1b[?1049l").unwrap();
    for tail in ["写入提交正文。", "code-tail"] {
        let row = screen
            .split("\x1b[K")
            .find(|row| row.contains(tail))
            .unwrap();
        assert!(row.contains(" │  "), "{row:?}");
        assert!(!history.contains(tail), "{history:?}");
    }
}

#[tokio::test]
async fn resizing_reflows_completed_table_without_another_request() {
    let tmp = tempdir().unwrap();
    let p = pty();
    let reader = std::thread::spawn(move || {
        let mut file = fs::File::from(p.master);
        let mut log = vec![];
        let mut buf = [0; 4096];
        let mut read_to = |file: &mut fs::File, mark: &str| {
            let mut result = vec![];
            while !result.windows(mark.len()).any(|s| s == mark.as_bytes()) {
                let n = file.read(&mut buf).unwrap_or_default();
                assert!(n > 0, "missing {mark}");
                result.extend_from_slice(&buf[..n]);
            }
            log.extend_from_slice(&result);
            String::from_utf8_lossy(&result).into_owned()
        };
        read_to(&mut file, "Ask novi anything");
        file.write_all(b"table\r").unwrap();
        let wide = read_to(&mut file, "Done in");
        let dimensions = rustix::termios::Winsize {
            ws_row: 24,
            ws_col: 36,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        rustix::termios::tcsetwinsize(&file, dimensions).unwrap();
        file.write_all(b"\x0c").unwrap();
        let narrow = read_to(&mut file, "┘");
        file.write_all(b"\x04").unwrap();
        let _ = file.read_to_end(&mut log);
        let columns = |s: &str| {
            s.split_once('┌')
                .unwrap()
                .1
                .split_once('┐')
                .unwrap()
                .0
                .chars()
                .count()
        };
        assert!(columns(&wide) > columns(&narrow), "{wide:?} {narrow:?}");
        assert!(columns(&narrow) <= 30);
    });
    let response = complete(vec![text(
        "| Name | Description |\n| --- | --- |\n| test | a long description that wraps across several cells |",
    )]);
    let (out, _) = run_with(tmp.path(), &[], vec![response], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    reader.join().unwrap();
    assert!(out.status.success());
}

#[tokio::test]
async fn busy_editor_keeps_draft_then_double_ctrl_d_stops_process_group() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("Running 1 command", "draft\x07"),
            ("draft-edited", "\x15\x04"),
            ("again stops the turn", "\x04"),
        ],
    );
    let (out, _) = run_with(
        dir,
        &[],
        vec![complete(vec![call("slow", "sleep 6; touch forbidden")])],
        |cmd| {
            cmd.env("TERM", "xterm")
                .env("EDITOR", "/bin/sh -c 'printf -- -edited >> \"$1\"' editor")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert_eq!(out.status.code(), Some(130), "{log}");
    assert!(out.stdout.is_empty());
    assert!(!dir.join("forbidden").exists());
    let s = fs::read_to_string(transcript_path(dir)).unwrap();
    assert!(!s.contains("draft-edited") && s.contains("result unknown"));
}
#[tokio::test]
async fn opt_in_other_folder_history_restores_replaced_draft() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let other = dir.join("other");
    fs::create_dir(&other).unwrap();
    let (out, _) = run_with(
        dir,
        &["from-other-project"],
        vec![complete(vec![text("answer")])],
        |cmd| {
            cmd.current_dir(&other);
        },
    )
    .await;
    assert!(out.status.success());
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"cross_project_history":true}"#,
    )
    .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "my draft\x12from-other"),
            ("from-other-project", "\r\x1b[A!\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(dir, &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(common::first_task(&req[0]), "my draft!");
}

#[tokio::test]
async fn escaped_project_image_is_rejected_without_an_upload() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let root = dir.join("project");
    fs::create_dir(&root).unwrap();
    let outside = dir.join("outside.png");
    image::RgbImage::new(2, 1).save(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("link.png")).unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "check link.png\r"),
            ("project file", "\x15only text\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(dir, &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.current_dir(&root)
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(common::first_task(&req[0]), "only text");
    assert!(!req[0].to_string().contains("data:image"));
    assert!(!transcript_path(dir).with_file_name("images").exists());
}

#[tokio::test]
async fn cleared_draft_returns_before_history() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "保留草稿\x03\x1b[A again\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(home.path(), &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(common::first_task(&req[0]), "保留草稿 again");
}

#[tokio::test]
async fn persist_interactive_preferences_and_show_exit_totals() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/thinking full\r"),
            ("Thinking · full", "/effort low\r"),
            ("Effort: low", "message\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, _) = run_with(home.path(), &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    let shell = log.rsplit_once("\x1b[?1049l").unwrap().1;
    assert!(
        out.status.success() && shell.contains("Session saved · 30 in · 5 out"),
        "{shell}"
    );
    assert_eq!(shell.lines().count(), 1, "{shell:?}");
    let cfg: serde_json::Value =
        serde_json::from_slice(&fs::read(home.path().join(".novi/config.json")).unwrap()).unwrap();
    assert_eq!(cfg["show_thinking"], "full");
    assert_eq!(cfg["reasoning_effort"], "low");
}

#[tokio::test]
async fn busy_shell_has_independent_approval_and_private_output() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("side"),
        "printf 'included-value-%02d\\n' {1..20}",
    )
    .unwrap();
    let p = pty_rows(28);
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "task\r"),
            ("[y/N]", "y\r"),
            ("Running 1 command", "!touch denied\r"),
            ("[y/N]", "n\r"),
            ("Bash denied", "!!echo hidden-value\r"),
            ("[y/N]", "y\r"),
            ("hidden-value", "!bash side\r"),
            ("[y/N]", "y\r"),
            ("Shared at the next step", "!!touch proceed\r"),
            ("[y/N]", "y\r"),
            ("Done in", "\x04"),
        ],
    );
    let responses = vec![
        complete(vec![call(
            "wait",
            "while [ ! -f proceed ]; do sleep 0.02; done",
        )]),
        complete(vec![text("ok")]),
    ];
    let (out, req) = run_with(dir.path(), &["--ask"], responses, |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(out.stdout, b"ok\n");
    assert!(!dir.path().join("denied").exists());
    let input = req[1]["input"].to_string();
    assert!(!input.contains("hidden-value") && !input.contains("denied"));
    assert_eq!(input.matches("I ran this command myself").count(), 1);
    assert!(input.contains("included-value-01") && input.contains("included-value-20"));
    let (screen, history) = log.rsplit_once("\x1b[?1049l").unwrap();
    assert!(screen.contains("13–20/20"));
    let rows = last_screen(&log);
    assert!(
        rows.contains("Ran 1 command") && !rows.contains("Running 1 command"),
        "{rows}"
    );
    assert_eq!(rows.matches("included-value-20").count(), 1);
    assert!(!rows.contains("included-value-01"));
    assert!(!history.contains("included-value") && !history.contains("hidden-value"));
    assert!(!log.contains("[exit "));
}

#[tokio::test]
async fn pickers_search_copy_and_default_html_are_local() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/effort\r"),
            ("Reasoning effort", "\x10\x10\r"),
            ("Effort: low", "/thinking\r"),
            ("Reasoning summaries", "\x0e\r"),
            ("Thinking · full", "one\r"),
            ("Done in", "two\r"),
            ("Done in", "\x06needle"),
            ("2 of 2 matches", "\r"),
            ("1 of 2 matches", "\x1b"),
            ("Ask novi anything", "/copy code 2\r"),
            ("Copy which code block?", "\x1b[B\r"),
            ("Copied · 3 characters", "/export\r"),
            ("exported novi-", "\x04"),
        ],
    );
    let (out, req) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![text("needle\n```\nfirst\n```\n```\nxyz\n```")]),
            complete(vec![text("needle")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm")
                .env("SSH_CONNECTION", "fake")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(req[0]["reasoning"]["effort"], "low");
    assert!(log.contains("\x1b]52;c;eHl6\x07"));
    assert!(
        fs::read_dir(home.path())
            .unwrap()
            .flatten()
            .any(|f| f.file_name().to_string_lossy().ends_with(".html"))
    );
}

#[tokio::test]
async fn missing_key_keeps_the_unsent_message_out_of_the_journal() {
    let dir = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "unsent draft\r"),
            ("Sign in", "\x1b"),
            ("Message not sent", ""),
            ("unsent draft", "\x15\x04"),
        ],
    );
    let (out, _) = run_with(dir.path(), &[], vec![], |cmd| {
        cmd.env_remove("OPENAI_BASE_URL")
            .env_remove("OPENAI_API_KEY")
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{log}");
    assert_eq!(
        fs::read_dir(dir.path().join(".novi/sessions"))
            .unwrap()
            .count(),
        0
    );
    assert!(!dir.path().join(".novi/config.json").exists());
}

#[tokio::test]
async fn cancelling_an_inflight_title_leaves_cost_unknown_on_exit() {
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"session_titles":"auto","max_cost_usd":1,"catalog_prefetch":false}"#,
    )
    .unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p = pty();
    let mut keys = fs::File::from(p.master.try_clone().unwrap());
    let reader = interact(p.master, &[("Ask novi anything", "first\r")]);
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", dir)
        .env("TERM", "xterm")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .current_dir(dir)
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let out = tokio::time::timeout(Duration::from_secs(8), async {
        let mut socket = server.accept().await.unwrap().0;
        common::read_request(&mut socket, None).await;
        let reply=complete(vec![text("answer")]);
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{reply}").as_bytes()).await.unwrap();
        drop(socket);
        let mut title = server.accept().await.unwrap().0;
        let request=common::read_request(&mut title, None).await;
        assert_eq!(request["tools"],serde_json::json!([]));
        keys.write_all(b"\x04").unwrap();
        child.wait_with_output().await.unwrap()
    }).await.unwrap();
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    let meta: serde_json::Value = serde_json::from_slice(
        &fs::read(transcript_path(dir).with_file_name("session.json")).unwrap(),
    )
    .unwrap();
    assert!(meta["cost_usd"].is_null(), "{meta}");
    assert_eq!(meta["title"], "first");
}

#[tokio::test]
async fn empty_title_still_counts_toward_budget() {
    let dir = tempdir().unwrap();
    let p = pty();
    fs::create_dir(dir.path().join(".novi")).unwrap();
    fs::write(
        dir.path().join(".novi/config.json"),
        r#"{"session_titles":"auto","max_cost_usd":0.02}"#,
    )
    .unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "first prompt\r"),
            ("$0.020", "next prompt\r"),
            ("max_cost_usd", "\x04"),
        ],
    );
    let (out, req) = run_with(
        dir.path(),
        &[],
        vec![
            complete(vec![text("first answer")]),
            complete(vec![text("")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(req[1]["tools"], serde_json::json!([]));
    let meta: serde_json::Value = serde_json::from_slice(
        &fs::read(transcript_path(dir.path()).with_file_name("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(meta["cost_usd"], 0.02);
    assert_eq!(meta["model_calls"], 2);
    assert_eq!(meta["title"], "first prompt");
}

#[tokio::test]
async fn automatic_title_uses_no_tools_and_is_not_a_conversation_turn() {
    let dir = tempdir().unwrap();
    let p = pty();
    fs::create_dir(dir.path().join(".novi")).unwrap();
    fs::write(
        dir.path().join(".novi/config.json"),
        r#"{"session_titles":"auto"}"#,
    )
    .unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "first prompt\r"),
            ("Session title: Local topic", "/status\r"),
            ("60 in · 10 out", ""),
            ("25.00% hit · 15 cached", "\x04"),
        ],
    );
    let mut first = complete(vec![text("first reply")]);
    first["usage"]["input_tokens_details"] = serde_json::json!({"cached_tokens":15});
    let (out, requests) = run_with(
        dir.path(),
        &[],
        vec![first, complete(vec![text("Local topic")])],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(out.stdout, b"first reply\n");
    assert!(log.contains("50.00% hit · 15 cached · 15 new"));
    assert_eq!(requests[1]["tools"], serde_json::json!([]));
    assert!(!requests[1].to_string().contains("transcript.json"));
    let path = transcript_path(dir.path());
    assert!(!fs::read_to_string(&path).unwrap().contains("Local topic"));
    assert!(
        fs::read_to_string(path.with_file_name("session.json"))
            .unwrap()
            .contains("Local topic")
    );
}

#[tokio::test]
async fn continue_shows_long_turns_with_grouped_tools_without_expanding() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let p = pty();
    let reader = interact(
        p.master,
        &[("Ask novi anything", "seed\r"), ("Done in", "\x04")],
    );
    let (out, _) = run_with(dir, &[], vec![complete(vec![text("first-reply")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let shown = reader.join().unwrap();
    assert!(out.status.success(), "{shown}");
    let path = transcript_path(dir).with_file_name("history.jsonl");
    let mut log = fs::OpenOptions::new().append(true).open(&path).unwrap();
    let prompt = serde_json::json!({"role":"user","content":"long task"});
    writeln!(log, "{prompt}").unwrap();
    for i in 1..=60 {
        let id = format!("call-{i}");
        writeln!(log, "{}", call(&id, "echo tool-detail")).unwrap();
        let result = serde_json::json!({
            "type":"function_call_output", "call_id":id, "output":"tool-detail\n[exit 0, 0.1s]"
        });
        writeln!(log, "{result}").unwrap();
    }
    writeln!(log, "{}", text("last-reply")).unwrap();
    drop(log);
    let before = fs::read(&path).unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "\x06\t"),
            ("2 of 2 messages", "\x1b[A"),
            ("1 of 2 messages", "first-reply"),
            ("0 of 0 matches", "\t"),
            ("1 of 1 matches", "\x1b"),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, _) = run_with(dir, &["-c"], vec![], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let shown = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{shown}");
    let screen = last_screen(&shown);
    assert!(
        screen.contains("first-reply") && screen.contains("long task"),
        "{screen}"
    );
    assert!(
        screen.contains("Ran 60 commands") && screen.contains("▸ Expand"),
        "{screen}"
    );
    assert!(
        screen.contains("last-reply") && !shown.contains("tool-detail"),
        "{screen}"
    );
    assert_eq!(before, fs::read(&path).unwrap());
}

#[tokio::test]
async fn switching_gateway_protocol_preserves_history_and_auth_scope() {
    for split in [false, true] {
        gateway_switch(split).await;
    }
}

async fn gateway_switch(split: bool) {
    use serde_json::json;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        process::Command,
    };
    let dir = tempdir().unwrap();
    let p = pty();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    fs::create_dir(dir.path().join(".novi")).unwrap();
    let file = dir.path().join(".novi/config.json");
    let mut cfg = json!({"model":"plain","gateway":{"api_base":format!("http://{}/v1",listener.local_addr().unwrap()),"api_key_env":"LOCAL_KEY","auto_route":true}});
    if split {
        cfg["gateway"]["anthropic_api_base"] =
            json!(format!("http://{}/claude", listener.local_addr().unwrap()));
        cfg["gateway"]["accounts"] = json!({"claude-":"team"});
        cfg["parallel_tool_calls"] = json!(false);
    }
    fs::write(&file, cfg.to_string()).unwrap();
    let mut steps = vec![
        ("Ask novi anything", "initial\r"),
        ("Done in", "/model claude-local\r"),
    ];
    if split {
        steps.push(("Model: claude-local", "second\r"));
    } else {
        steps.extend([
            ("Model: claude-local", "/effort high\r"),
            ("Effort: high", "second\r"),
        ]);
    }
    // Scrolling the transcript repaints the previous receipt before the second reply.
    steps.push(("done", ""));
    steps.push(("Done in", "\x04"));
    let reader = interact(p.master, &steps);
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", dir.path())
        .env("TERM", "xterm")
        .env("LOCAL_KEY", "mock-only")
        .current_dir(dir.path())
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let serve = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        common::read_request(&mut socket, Some("Bearer mock-only")).await;
        let data = complete(vec![
            json!({"type":"reasoning","encrypted_content":"old-reasoning"}),
            text("first reply"),
        ])
        .to_string();
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()).as_bytes()).await.unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(socket.read_line(&mut head).await.unwrap() > 0);
        }
        assert!(
            head.starts_with(if split {
                "POST /claude/v1/messages "
            } else {
                "POST /v1/messages "
            }) && head.contains("x-api-key: mock-only")
                && !head.contains("authorization:")
        );
        let n = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut buf = vec![0; n];
        socket.read_exact(&mut buf).await.unwrap();
        let body = String::from_utf8(buf).unwrap();
        let params: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            params["model"],
            if split {
                "claude/local@team"
            } else {
                "claude-local"
            }
        );
        assert_eq!(params["max_tokens"], 128000);
        assert_eq!(params["thinking"]["display"], "summarized");
        assert_eq!(
            params["tool_choice"]["disable_parallel_tool_use"] == true,
            split
        );
        assert_eq!(params["thinking"]["type"], "adaptive");
        assert_eq!(params["output_config"]["effort"], "high");
        assert!(
            body.contains("first reply")
                && body.contains("second")
                && !body.contains("old-reasoning")
        );
        let data =
            json!({"stop_reason":"end_turn","content":[{"type":"text","text":"done"}]}).to_string();
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()).as_bytes()).await.unwrap();
    };
    let (out, _) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(child.wait_with_output(), serve)
    })
    .await
    .unwrap();
    let log = reader.join().unwrap();
    let out = out.unwrap();
    assert!(out.status.success() && !log.contains("mock-only"), "{log}");
    assert_eq!(out.stdout, b"first reply\ndone\n");
    let saved = fs::read_to_string(file).unwrap();
    assert!(saved.contains("claude-local") && !saved.contains("mock-only"));
}

#[tokio::test]
async fn terminal_task_continues_and_print_is_one_shot() {
    for print in [false, true] {
        let home = tempdir().unwrap();
        let p = pty();
        let reader = if print {
            interact(p.master, &[])
        } else {
            interact(
                p.master,
                &[
                    ("Done in", "follow up\r"),
                    ("second reply", ""),
                    ("Done in", "/exit\r"),
                ],
            )
        };
        let args: &[&str] = if print { &["-p", "task"] } else { &["task"] };
        let mut responses = vec![complete(vec![text("first reply")])];
        if !print {
            responses.push(complete(vec![text("second reply")]));
        }
        let (out, requests) = run_with(home.path(), args, responses, |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stdout(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        assert!(out.status.success(), "{log}");
        assert_eq!(log.contains("\x1b[?1049h"), !print);
        assert_eq!(common::first_task(&requests[0]), "task");
        if !print {
            assert!(requests[1]["input"].to_string().contains("follow up"));
            let (screen, shell) = log.rsplit_once("\x1b[?1049l").unwrap();
            assert!(screen.contains("second reply"));
            for message in ["first reply", "follow up", "second reply"] {
                assert!(!shell.contains(message), "{shell:?}");
            }
        }
    }
}

#[tokio::test]
async fn catalog_guards_model_typos_and_preserves_other_settings() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let p = pty();
    fs::create_dir(dir.join(".novi")).unwrap();
    let cfg = dir.join(".novi/config.json");
    fs::write(
        &cfg,
        r#"{"model":"old","context_window":40000,"theme":"light","reasoning_effort":"medium"}"#,
    )
    .unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/model nww\r"),
            ("Model not listed", "\x1b"),
            ("Ask novi anything", "/model new\r"),
            ("Model: new", "/effort medium\r"),
            ("takes /effort default or: low, high", "prompt\r"),
            ("Done in", "\x04"),
        ],
    );
    let (seed,_)=common::run(dir,&["models"],vec![serde_json::json!({"data":[{"id":"new","context_window":50000,"efforts":["low","high"]}]})]).await;
    assert!(seed.status.success(), "{seed:?}");
    let (out, req) = run_with(dir, &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env_remove("NOVI_MODEL")
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(req[0]["model"], "new");
    assert_eq!(req[0]["reasoning"]["effort"], "high");
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(cfg).unwrap()).unwrap();
    assert_eq!(saved["theme"], "light");
    assert_eq!(saved["model_windows"]["old"], 40000);
    assert_eq!(saved["model"], "new");
}

#[tokio::test]
async fn copilot_login_needs_explicit_consent_and_hides_code_from_scrollback() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempdir().unwrap();
    let dir = home.path();
    let p = pty();
    let sdk = dir.join("sdk");
    fs::write(&sdk,r##"#!/bin/sh
[ -z "$OPENAI_API_KEY" ] && [ -z "$COPILOT_GITHUB_TOKEN" ] || exit 1
read request
printf '%s\n' "$request" >> "$HOME/requests"
case "$request" in
  *login*) echo '{"login":{"code":"ABCD-EFGH"}}'; while [ ! -f "$HOME/ready" ]; do sleep 0.02; done; echo '{"result":{"authenticated":true}}';;
  *logout*) echo '{"result":{"authenticated":false}}';;
  *) exit 1;;
esac
"##).unwrap();
    fs::set_permissions(&sdk, fs::Permissions::from_mode(0o700)).unwrap();
    let reader = std::thread::spawn({
        let ready = dir.join("ready");
        move || {
            let mut tty = fs::File::from(p.master);
            let mut log = Vec::new();
            let mut buf = [0; 4096];
            for (marker, keys) in [
                ("Ask novi anything", "/login copilot\r"),
                ("[y/N]", "n\r"),
                ("cancelled", "/login copilot\r"),
                ("[y/N]", "y\r"),
                ("ABCD-EFGH", ""),
                ("Copilot account updated", "/logout copilot\r"),
                ("[y/N]", "y\r"),
                ("Copilot account updated", "\x04"),
            ] {
                while !log.windows(marker.len()).any(|w| w == marker.as_bytes()) {
                    let n = tty.read(&mut buf).unwrap();
                    assert!(n > 0, "missing {marker}");
                    log.extend_from_slice(&buf[..n]);
                }
                let at = log
                    .windows(marker.len())
                    .position(|w| w == marker.as_bytes())
                    .unwrap();
                log.drain(..at + marker.len());
                if keys.is_empty() {
                    fs::write(&ready, "ok").unwrap();
                } else {
                    tty.write_all(keys.as_bytes()).unwrap();
                }
            }
            let _ = tty.read_to_end(&mut log);
            String::from_utf8_lossy(&log).into_owned()
        }
    });
    let (out, _) = run_with(dir, &[], vec![], |cmd| {
        cmd.env("TERM", "xterm")
            .env("NOVI_COPILOT_PYTHON", sdk)
            .env("COPILOT_GITHUB_TOKEN", "bad")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(
        out.status.success() && out.stdout.is_empty() && !log.contains("ABCD-EFGH"),
        "{log}"
    );
    let requests = fs::read_to_string(dir.join("requests")).unwrap();
    assert_eq!(requests.lines().count(), 2);
    assert!(requests.contains("\"allow_plaintext\":true"));
    let saved = fs::read_to_string(dir.join(".novi/config.json")).unwrap();
    assert!(!saved.contains("ABCD-EFGH") && saved.contains("false"));
}

#[tokio::test]
async fn absolute_path_rename_and_empty_usage_are_local_when_expected() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "hello\r"),
            ("Done in", "/rename\rNew title\r/tmp/example.rs\r"),
            ("two", "/new\r"),
            ("novi  v", "/usage\r"),
            ("0 model calls", "\x04"),
        ],
    );
    let (out, req) = run_with(
        home.path(),
        &[],
        vec![complete(vec![text("one")]), complete(vec![text("two")])],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success());
    assert!(!log.contains("empty session title"));
    assert!(
        fs::read_to_string(transcript_path(home.path()).with_file_name("session.json"))
            .unwrap()
            .contains("New title")
    );
    assert!(log.contains("0 model calls") && !log.contains("no session;"));
    assert_eq!(
        req[1]["input"].as_array().unwrap().last().unwrap()["content"][0]["text"],
        "/tmp/example.rs"
    );
}

#[tokio::test]
async fn first_message_uses_interactive_dispatch() {
    for first in ["/help", "!!printf already-local", "initial.png"] {
        let home = tempdir().unwrap();
        let p = pty();
        image::RgbImage::new(2, 2)
            .save(home.path().join("initial.png"))
            .unwrap();
        let image = first.ends_with(".png");
        let reader = interact(p.master, &[("Ask novi anything", "\x04")]);
        let replies = if image {
            vec![complete(vec![text("ok")])]
        } else {
            vec![]
        };
        let (out, requests) = run_with(home.path(), &[first], replies, |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stdout(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        assert!(out.status.success());
        if image {
            assert_eq!(requests[0]["input"][0]["content"][1]["type"], "input_image");
        } else if first == "/help" {
            assert!(log.contains("Ctrl+U"));
        } else {
            assert!(log.contains("already-local") && !log.contains("[exit "));
        }
    }
}

#[tokio::test]
async fn custom_command_echoes_the_composed_message_and_recalls_the_original() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir_all(dir.join(".novi/commands")).unwrap();
    fs::write(
        dir.join(".novi/commands/sync.md"),
        "---\ndescription: 同步\n---\n同步分支\n默认使用 main",
    )
    .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/sync feature\r"),
            ("Done in", "\x1b[A"),
            ("/sync feature", "\x15\x04"),
        ],
    );
    let (out, requests) = run_with(dir, &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    let history = last_screen(&log);
    assert!(
        history.contains(" │ 同步分支")
            && history.contains(" │ 默认使用 main")
            && history.contains(" │ feature"),
        "{history}"
    );
    assert!(!history.contains("/sync feature"));
    assert_eq!(
        common::first_task(&requests[0]),
        "同步分支\n默认使用 main\n\nfeature"
    );
}

#[tokio::test]
async fn queued_templates_and_skills_are_expanded_once() {
    let home = tempdir().unwrap();
    let p = pty_rows(48);
    let dir = home.path();
    fs::create_dir_all(dir.join(".novi/skills/fixture")).unwrap();
    fs::write(
        dir.join(".novi/skills/fixture/SKILL.md"),
        "unique-skill-body",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".novi/commands")).unwrap();
    fs::write(dir.join(".novi/commands/custom.md"), "template=$ARGUMENTS").unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "start\r"),
            (
                "Running 1 command",
                "/init\r\x15/review\r\x15/custom hello\r",
            ),
            ("↳ template=hello", "\x1b[A"),
            (
                "/custom hello",
                "\r\x15/fixture arg\r\x15use /fixture now\r\x15!!touch release\r",
            ),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(
        dir,
        &[],
        vec![
            complete(vec![call(
                "a",
                "while [ ! -e release ]; do sleep 0.02; done",
            )]),
            complete(vec![text("done")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    let input = req[1]["input"].to_string();
    for needle in [
        "Inspect this repository",
        "Review unstaged",
        "template=hello",
    ] {
        assert_eq!(input.matches(needle).count(), 1, "{needle}");
    }
    assert_eq!(input.matches("unique-skill-body").count(), 2);
    let history = last_screen(&log);
    assert!(history.contains(" │ /init               │\n ╰─────────────────────╯\n │\n ╭─ Me ────────────────╮\n │ /review"), "{history}");
    assert!(history.contains(" │ template=hello"), "{history}");
    assert!(!history.contains("/custom hello") && !history.contains("unique-skill-body"));

    // Replay excludes the private local shell, leaving the tool and queued input adjacent.
    let p = pty_rows(48);
    let reader = interact(p.master, &[("Ask novi anything", "\x04")]);
    let (out, _) = run_with(dir, &["-c"], vec![], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success());
    let history = last_screen(&log);
    assert!(
        history.contains(" ├─ Ran 1 command  ▸ Expand\n │\n ╭─ Me ")
            && history.contains(" │ Queued · "),
        "{history}"
    );
}

#[tokio::test]
async fn resumed_tools_expand_full_redacted_capture_only() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::write(
        dir.join("job"),
        "printf '%022500d\\n' 0; echo middle-archived; printf '%022500d\\n' 0; echo tail-after-limit; echo API_KEY=do-not-copy",
    )
    .unwrap();
    let (out, req) = common::run(
        dir,
        &["run"],
        vec![
            complete(vec![call("read", "bash job")]),
            complete(vec![text("ok")]),
        ],
    )
    .await;
    assert!(out.status.success());
    assert!(req[1].to_string().contains("tail-after-limit"));
    assert!(!req[1].to_string().contains("middle-archived"));
    assert!(!req[1].to_string().contains("output_file"));
    let path = transcript_path(dir);
    assert!(!fs::read_to_string(&path).unwrap().contains("output_file"));
    let log_path = path.with_file_name("history.jsonl");
    let saved = fs::read_to_string(&log_path).unwrap();
    assert!(saved.contains("output_file"));
    let show = || async {
        // Include the middle of the 45,000-character capture in the viewport.
        let p = pty_rows(750);
        let reader = interact(
            p.master,
            &[
                ("Ask novi anything", "\x1bo"),
                ("All tool output expanded", "\x04"),
            ],
        );
        let (out, _) = run_with(
            dir,
            &[
                "--resume",
                path.parent()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap(),
            ],
            vec![],
            |cmd| {
                cmd.env("TERM", "xterm")
                    .stdin(p.slave.try_clone().unwrap())
                    .stderr(p.slave);
            },
        )
        .await;
        let log = reader.join().unwrap();
        assert!(out.status.success() && out.stdout.is_empty());
        log
    };
    let log = show().await;
    assert!(
        log.contains("middle-archived")
            && log.contains("tail-after-limit")
            && !log.contains("do-not-copy")
    );
    let mut entries: Vec<serde_json::Value> = saved
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let result = entries
        .iter_mut()
        .find(|v| v["type"] == "function_call_output")
        .unwrap();
    let output = path.with_file_name(result["output_file"].as_str().unwrap());
    fs::remove_file(&output).unwrap();
    let outside = dir.join("output-secret.txt");
    fs::write(&outside, "never-display-this").unwrap();
    std::os::unix::fs::symlink(&outside, &output).unwrap();
    let log = show().await;
    assert!(!log.contains("never-display-this") && log.contains("chars truncated"));
    result["output_file"] = outside.to_string_lossy().as_ref().into();
    fs::write(
        log_path,
        entries.iter().map(|s| format!("{s}\n")).collect::<String>(),
    )
    .unwrap();
    assert!(!show().await.contains("never-display-this"));
}

#[tokio::test]
async fn carriage_return_refreshes_before_newline_and_can_be_stopped() {
    let dir = tempdir().unwrap();
    let p = pty();
    fs::write(
        dir.path().join("progress"),
        "printf 'API_KEY=hide-me\\rprogress-ready\\r'; sleep 2; touch late",
    )
    .unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "!!bash progress\r"),
            ("progress-ready", "\x1b"),
            ("Interrupted", "\x04"),
        ],
    );
    let (out, _) = run_with(dir.path(), &[], vec![], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && !log.contains("hide-me") && !dir.path().join("late").exists());
}

#[tokio::test]
async fn login_preset_keeps_gateway_and_secret_out_of_new_settings() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let p = pty();
    fs::create_dir(dir.join(".novi")).unwrap();
    let cfg = dir.join(".novi/config.json");
    fs::write(&cfg,r#"{"catalog_prefetch":false,"theme":"light","model":"local","gateway":{"api_base":"http://127.0.0.1:1/v1","api_key_env":"LOCAL_KEY"}}"#).unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/login deepseek\r"),
            ("[y/N]", "y\r"),
            ("DeepSeek connected", "/status\r"),
            ("api.deepseek.com", "/logout deepseek\r"),
            ("[y/N]", "y\r"),
            ("DeepSeek disconnected", "\x04"),
        ],
    );
    let (out, _) = run_with(dir, &[], vec![], |cmd| {
        cmd.env_remove("OPENAI_BASE_URL")
            .env_remove("NOVI_MODEL")
            .env("DEEPSEEK_API_KEY", "test-preset-secret")
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty());
    assert!(!log.contains("test-preset-secret"));
    let saved = fs::read_to_string(cfg).unwrap();
    assert!(
        saved.contains("LOCAL_KEY")
            && saved.contains("light")
            && !saved.contains("test-preset-secret")
            && !saved.contains("deepseek")
    );
}

#[tokio::test]
async fn commands_and_skills_refresh_without_restarting_or_granting_project_trust() {
    let home = tempdir().unwrap();
    let root = home.path().join("work");
    fs::create_dir_all(root.join(".novi/commands")).unwrap();
    fs::write(root.join(".novi/commands/newcmd.md"), "untrusted-template").unwrap();
    fs::create_dir(home.path().join(".novi")).unwrap();
    fs::write(
        home.path().join(".novi/config.json"),
        r#"{"project_skills":false}"#,
    )
    .unwrap();
    fs::create_dir_all(root.join(".claude/skills/newskill")).unwrap();
    fs::write(
        root.join(".claude/skills/newskill/SKILL.md"),
        "---\ndescription: hidden-project-skill\n---\nuntrusted-body",
    )
    .unwrap();
    fs::write(
        root.join("add"),
        r#"mkdir -p "$HOME/.novi/commands" "$HOME/.novi/skills/newskill"
echo 'fresh-template $ARGUMENTS' > "$HOME/.novi/commands/newcmd.md"
echo 'fresh-skill' > "$HOME/.novi/skills/newskill/SKILL.md"
"#,
    )
    .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "!!bash add\r"),
            ("Ask novi anything", "/newcmd task\r"),
            ("first result", "/NewSKILL task\r"),
            ("second result", "\x04"),
        ],
    );
    let (out, req) = run_with(
        home.path(),
        &[],
        vec![
            complete(vec![text("first result")]),
            complete(vec![text("second result")]),
        ],
        |cmd| {
            cmd.current_dir(&root)
                .env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    let history = last_screen(&log);
    assert!(history.contains(" │ fresh-template task"), "{history}");
    assert!(!history.contains("/newcmd task") && !history.contains("fresh-skill"));
    assert_eq!(common::first_task(&req[0]), "fresh-template task");
    assert!(req[1]["input"].to_string().contains("fresh-skill"));
    assert!(
        req[1]["input"][0].to_string().contains("<skills>")
            && req[1]["input"][0].to_string().contains("/newskill:")
    );
    assert!(!req[1].to_string().contains("untrusted-template"));
    assert!(!log.contains("--trust-project"), "{log}");
    assert!(!log.contains("hidden-project-skill"));
    assert!(!req[1].to_string().contains("hidden-project-skill"));
    assert!(!req[1].to_string().contains("untrusted-body"));
}

#[tokio::test]
async fn compaction_notices_replay_without_requesting_another_summary() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let session = dir.join(".novi/sessions/test");
    fs::create_dir_all(&session).unwrap();
    let old = serde_json::json!({"type":"message","role":"user","content":[{"type":"input_text","text":"x".repeat(9000)}]});
    fs::write(
        session.join("transcript.json"),
        serde_json::json!({"items":[old,text("earlier answer")]}).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"context_window":40000,"compaction":{"enabled":true,"threshold_tokens":1000,"keep_recent_tokens":0}}"#,
    )
    .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[("Ask novi anything", "continue\r"), ("Done in", "\x04")],
    );
    let (out, _) = run_with(
        dir,
        &["--resume", "test"],
        vec![
            complete(vec![text("private summary")]),
            complete(vec![text("ok")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let live = reader.join().unwrap();
    assert!(out.status.success() && out.stdout == b"ok\n");
    assert!(!live.contains("type to skip animation") && !live.contains('❮'));
    assert!(live.contains("Context compacted") && !live.contains("private summary"));
    let p = pty();
    let reader = interact(p.master, &[("Ask novi anything", "\x04")]);
    let (out, _) = run_with(dir, &["-c"], vec![], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let replay = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty());
    assert!(replay.contains("Context compacted") && !replay.contains("private summary"));
}

#[tokio::test]
async fn noninteractive_shell_prefix_remains_model_input() {
    let home = tempdir().unwrap();
    let task = "!!touch should-not-run";
    let (out, req) =
        common::run(home.path(), &["-p", task], vec![complete(vec![text("ok")])]).await;
    assert!(out.status.success() && !home.path().join("should-not-run").exists());
    assert_eq!(common::first_task(&req[0]), task);
}

#[tokio::test]
async fn terminal_reports_are_not_drafts_and_owned_subscription_is_released() {
    let tmp = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("\x1b[?2031$p", "\x1b[?2031;2$y"),
            ("\x1b[?996n", "before\x1b[?997;2nafter\r"),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(tmp.path(), &[], vec![complete(vec![text("ok")])], |c| {
        c.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(
        out.status.success()
            && log.contains("\x1b[?2031h")
            && log.contains("\x1b[?2031l")
            && log.contains("\x1b[1;38;5;62m")
    );
    assert_eq!(common::first_task(&req[0]), "beforeafter");
}

#[tokio::test]
async fn expanding_a_silent_process_recovers_output_before_the_tail() {
    let tmp = tempdir().unwrap();
    let p = pty();
    fs::write(tmp.path().join("job"),"echo first-hidden; printf '%050000d\\n' 0; echo API_KEY=private; echo a; echo b; echo c; echo waiting; sleep 60").unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "start\r"),
            ("waiting", "\x1bo"),
            ("All tool output expanded", "\x06first-hidden"),
            ("1 of 1 matches", "\x1b"),
            ("Write to the model", "\x1b"),
            ("Interrupted", "\x04"),
        ],
    );
    let (out, _) = run_with(
        tmp.path(),
        &[],
        vec![complete(vec![call("a", "bash job")])],
        |c| {
            c.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && log.contains("1 stopped") && !log.contains("API_KEY=private"));
}

#[tokio::test]
async fn idle_catalog_warmup_and_unlisted_choice_need_no_model_post() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        process::Command,
    };
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let p = pty();
    fs::create_dir(home.join(".novi")).unwrap();
    fs::write(home.join(".novi/config.json"),r#"{"catalog_prefetch":true,"model":"old","status_line":{"command":"test -f .novi/models-*.json && echo cache-ready","refresh_s":1}}"#).unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", home)
        .env("TERM", "xterm")
        .env("OPENAI_API_KEY", "mock")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .current_dir(home)
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let reader = interact(
        p.master,
        &[
            ("cache-ready", "/model corect\r"),
            ("did you mean?", "\x1b"),
            ("Ask novi anything", "\x04"),
        ],
    );
    tokio::time::timeout(Duration::from_secs(7),async{
        let (socket,_)=server.accept().await.unwrap();let mut socket=BufReader::new(socket);let mut head=String::new();
        while !head.ends_with("\r\n\r\n"){assert!(socket.read_line(&mut head).await.unwrap()>0);}
        assert!(head.starts_with("GET /v1/models "));
        let body=r#"{"data":[{"id":"correct"}]}"#;
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        drop(socket);
        let out=child.wait_with_output().await.unwrap();let log=reader.join().unwrap();
        assert!(out.status.success() && out.stdout.is_empty() && log.contains("correct"));
    }).await.unwrap();
}

#[tokio::test]
async fn recalled_commands_exclude_private_shell_login_and_other_directories() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "!!echo private-demo\r"),
            ("Ask novi anything", "/trust\r"),
            ("--trust-project", "\x04"),
        ],
    );
    let (out, _) = run_with(home, &[], vec![], |c| {
        c.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    assert!(out.status.success());
    reader.join().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "\x12tru"),
            ("/trust", "\r\r"),
            ("--trust-project", "\x04"),
        ],
    );
    let (out, _) = run_with(home, &[], vec![], |c| {
        c.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && !log.contains("private-demo"));
    let other = home.join("other");
    fs::create_dir(&other).unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "\x12"),
            ("Search history", "\x1b"),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, _) = run_with(home, &[], vec![], |c| {
        c.current_dir(other)
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    assert!(out.status.success() && !reader.join().unwrap().contains("/trust"));
}

#[tokio::test]
async fn external_status_refreshes_on_model_switch_and_turn_without_waiting_for_timer() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let p = pty();
    fs::create_dir(home.join(".novi")).unwrap();
    fs::write(home.join(".novi/config.json"),serde_json::json!({"status_line":{"command":"s=$(cat); case $s in *'\"busy\":false'*'\"model_calls\":1'*) echo after-turn;; *'\"effort\":\"high\"'*'\"model\":\"alternate\"'*) echo changed-model;; *) echo initial-model;; esac","refresh_s":86400}}).to_string()).unwrap();
    let reader = interact(
        p.master,
        &[
            ("initial-model", "/model alternate\r"),
            ("changed-model", "hello\r"),
            ("after-turn", "\x04"),
        ],
    );
    let (out, req) = run_with(home, &[], vec![complete(vec![text("done")])], |c| {
        c.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    reader.join().unwrap();
    assert!(out.status.success());
    assert_eq!(req[0]["model"], "alternate");
}

#[tokio::test]
async fn cancelling_uncached_model_validation_keeps_previous_model() {
    use tokio::{net::TcpListener, process::Command};
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let p = pty();
    fs::create_dir(home.join(".novi")).unwrap();
    let original = r#"{"catalog_prefetch":true,"model":"old"}"#;
    fs::write(home.join(".novi/config.json"), original).unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reader = interact(
        p.master,
        &[("Checking model name", "\x1b"), ("Interrupted", "\x04")],
    );
    let child = Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .arg("/model other")
        .env("HOME", home)
        .env("TERM", "xterm")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", server.local_addr().unwrap()),
        )
        .current_dir(home)
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave.try_clone().unwrap())
        .stdout(p.slave)
        .kill_on_drop(true)
        .spawn()
        .unwrap()
        .wait_with_output();
    let out = tokio::time::timeout(Duration::from_secs(5), child)
        .await
        .unwrap()
        .unwrap();
    let log = reader.join().unwrap();
    assert!(out.status.success() && !log.contains("Model: other"));
    assert_eq!(
        fs::read_to_string(home.join(".novi/config.json")).unwrap(),
        original
    );
}

#[tokio::test]
async fn modified_enter_and_progress_use_the_interactive_path() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            (
                "Ask novi anything",
                "a\x1b[27;2;13~b\x1b[27;3;13~c\x1b[27;5;13~d\x1b[13;2ue\x1b[13;3uf\x1b[13;5ug\r",
            ),
            ("Done in", "\x04"),
        ],
    );
    let (out, requests) = run_with(home.path(), &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(common::first_task(&requests[0]), "a\nb\nc\nd\ne\nf\ng");
    assert!(
        requests[0]["instructions"]
            .as_str()
            .unwrap()
            .contains("## Progress updates")
    );
}

#[tokio::test]
async fn websocket_refusal_falls_back_before_create_and_stays_on_http() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let dir = tempdir().unwrap();
    let p = pty();
    fs::create_dir(dir.path().join(".novi")).unwrap();
    fs::write(
        dir.path().join(".novi/config.json"),
        r#"{"mid_turn_steering":true}"#,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "one\r"),
            ("Done in", "two\r"),
            ("Write to the model", ""),
            ("Ask novi anything", "\x04"),
        ],
    );
    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", dir.path())
        .env("TERM", "xterm")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .current_dir(dir.path())
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output();
    let server = async {
        let mut s = BufReader::new(listener.accept().await.unwrap().0);
        let mut header = String::new();
        while !header.ends_with("\r\n\r\n") {
            assert!(s.read_line(&mut header).await.unwrap() > 0);
        }
        assert!(header.starts_with("GET /v1/responses"));
        s.get_mut()
            .write_all(
                b"HTTP/1.1 426 Upgrade Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        drop(s);
        for msg in ["one", "two"] {
            let mut s = listener.accept().await.unwrap().0;
            let body = common::read_request(&mut s, None).await;
            assert!(body["input"].to_string().contains(msg));
            let payload = complete(vec![text("ok")]).to_string();
            s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",payload.len()).as_bytes()).await.unwrap();
        }
    };
    let out = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(child, server).0.unwrap()
    })
    .await
    .unwrap();
    let log = reader.join().unwrap();
    assert!(log.contains("using HTTP streaming"));
    assert_eq!(out.stdout, b"ok\nok\n");
}

#[tokio::test]
async fn screen_drag_copies_offscreen_rows_without_editor_or_scroll_hint() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("Done in", ""),
            (
                "Ask novi anything",
                concat!(
                    "draft-only\x1b[<0;30;19M",
                    "\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<32;1;1M\x1b[<0;1;1m"
                ),
            ),
            ("\x1b]52;c;", "\x15\x04"),
        ],
    );
    let answer = (0..70)
        .map(|i| format!("line-{i:02}\n"))
        .collect::<String>();
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![complete(vec![text(&answer)])],
        |cmd| {
            cmd.env("TERM", "xterm")
                .env("SSH_CONNECTION", "fake")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success());
    let data = log
        .split_once("\x1b]52;c;")
        .unwrap()
        .1
        .split('\x07')
        .next()
        .unwrap();
    let copy = String::from_utf8(STANDARD.decode(data).unwrap()).unwrap();
    assert!(
        copy.lines().count() >= 23
            && copy.contains("line-69\n✓ Done in")
            && !copy.contains(['│', '├', '╰', '─'])
            && !copy.contains("newer lines")
            && !copy.contains("draft-only"),
        "{copy}"
    );
}

#[tokio::test]
async fn ctrl_f_can_limit_matches_to_framed_user_messages() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "定位问题\r"),
            ("Done in", "\x06定位"),
            ("2 of 2 matches", "\t问题"),
            ("定位问题", "\x1b"),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![complete(vec![text("回复也包含定位问题")])],
        |cmd| {
            cmd.env("TERM", "xterm-256color")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        "回复也包含定位问题"
    );
    assert!(log.contains("1 of 1 matches"));
    let screen = last_screen(&log);
    assert!(
        screen.contains(
            " ╭─ Me ────────────────╮\n │ 定位问题            │\n ╰─────────────────────╯"
        ),
        "{screen}"
    );
    assert!(
        log.split("\x1b[K")
            .filter(|row| row.contains("定位问题"))
            .all(|row| !row.contains(";48;"))
    );
}

#[tokio::test]
async fn ctrl_f_keeps_the_caret_visible_in_small_terminals() {
    for height in [12, 2] {
        let home = tempdir().unwrap();
        let p = pty_size(height, 32);
        let reader = interact(
            p.master,
            &[(
                "Ask novi anything",
                "\x06abcdefghijklmnopqrstuv中文👩‍💻\x7f\x03\x04",
            )],
        );
        let (out, _) = run_with(home.path(), &[], vec![], |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        assert!(out.status.success());
        assert!(log.contains("uv中文👩‍💻"), "{log:?}");
        let (_, after_backspace) = log.rsplit_once("Search: ").unwrap();
        assert!(after_backspace.contains("uv中文\x1b"));
    }
}

#[tokio::test]
async fn ctrl_f_down_enables_letter_navigation_and_refining_prefers_previous() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "go\r"),
            ("Done in", "\x06findz"),
            ("3 of 3 matches", "\x1b[B"),
            ("1 of 3 matches", "n"),
            ("3 of 3 matches", "n"),
            ("2 of 3 matches", "a"),
            ("1 of 2 matches", "\x1b"),
            ("Ask novi anything", "\x04"),
        ],
    );
    let (out, _) = run_with(
        home.path(),
        &[],
        vec![complete(vec![text("findza\nlong\nmore\nfindzb\nfindza")])],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    assert!(out.status.success());
    reader.join().unwrap();
}

#[tokio::test]
async fn emacs_kills_yank_pop_and_word_case_reach_the_prompt() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            (
                "Ask novi anything",
                "one two\x17\x17NEW\x17\x19\x1by\x01\x1bu\r",
            ),
            ("Done in", "\x04"),
        ],
    );
    let (out, req) = run_with(home.path(), &[], vec![complete(vec![text("ok")])], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    assert!(out.status.success());
    reader.join().unwrap();
    assert_eq!(common::first_task(&req[0]), "ONE two");
}

#[tokio::test]
async fn websocket_read_failure_retries_then_switches_to_sse_once() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio::io::AsyncWriteExt;
    use tokio_tungstenite::{accept_async, tungstenite::Message};
    let dir = tempdir().unwrap();
    let p = pty();
    fs::create_dir(dir.path().join(".novi")).unwrap();
    fs::write(
        dir.path().join(".novi/config.json"),
        r#"{"mid_turn_steering":true,"stream_max_retries":1,"show_thinking":"full"}"#,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reader = interact(
        p.master,
        &[("Ask novi anything", "go\r"), ("Done in", "\x04")],
    );
    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"))
        .env_clear()
        .env("HOME", dir.path())
        .env("TERM", "xterm")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .current_dir(dir.path())
        .stdin(p.slave.try_clone().unwrap())
        .stderr(p.slave)
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output();
    let server = async {
        let mut input = Value::Null;
        for i in 0..2 {
            let mut socket = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            let msg: Value =
                serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            assert_eq!(msg["type"], "response.create");
            if i == 0 {
                input = msg["input"].clone();
            } else {
                assert_eq!(msg["input"], input);
            }
            for item in [
                json!({"type":"response.created","response":{"id":"r1"}}),
                json!({"type":"response.reasoning_summary_text.delta","delta":"discarded-summary"}),
                json!({"type":"response.reasoning_summary_part.done"}),
                json!({"type":"response.output_text.delta","delta":"discarded-preview"}),
            ] {
                socket.send(Message::text(item.to_string())).await.unwrap();
            }
            if i == 0 {
                socket.close(None).await.unwrap();
            }
        }
        for i in 0..2 {
            let mut s = listener.accept().await.unwrap().0;
            let msg = common::read_request(&mut s, None).await;
            assert_eq!(msg["input"], input);
            assert_eq!(msg["stream"], true);
            let body = if i == 0 {
                String::from(": ping\n\n")
            } else {
                format!(
                    "data: {}\n\n",
                    json!({"type":"response.completed","response":complete(vec![text("restored")])})
                )
            };
            s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        }
    };
    let out = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(child, server).0.unwrap()
    })
    .await
    .unwrap();
    let log = reader.join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(out.stdout, b"restored\n");
    let screen = last_screen(&log);
    assert_eq!(
        screen.matches("using HTTP streaming").count(),
        1,
        "{screen}"
    );
    assert!(!screen.contains("discarded-"), "{screen}");
    let path = transcript_path(dir.path());
    for file in [&path, &path.with_file_name("history.jsonl")] {
        assert!(!fs::read_to_string(file).unwrap().contains("discarded-"));
    }
}

#[tokio::test]
async fn stream_cancel_and_unacknowledged_steer_never_replay() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::AsyncWriteExt;
    use tokio_tungstenite::{accept_async, tungstenite::Message};
    for steering in [false, true] {
        let dir = tempdir().unwrap();
        let p = pty();
        fs::create_dir(dir.path().join(".novi")).unwrap();
        fs::write(
            dir.path().join(".novi/config.json"),
            serde_json::json!({"mid_turn_steering":steering}).to_string(),
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let reader = if steering {
            interact(
                p.master,
                &[
                    ("Ask novi anything", "go\r"),
                    ("Write to the model", "follow-up\r"),
                    ("back in the input", "\x15\x04"),
                ],
            )
        } else {
            interact(
                p.master,
                &[
                    ("Ask novi anything", "go\r"),
                    ("retry 1/5", "\x1b"),
                    ("Interrupted", "\x04"),
                ],
            )
        };
        let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_novi"))
            .env_clear()
            .env("HOME", dir.path())
            .env("TERM", "xterm")
            .env(
                "OPENAI_BASE_URL",
                format!("http://{}/v1", listener.local_addr().unwrap()),
            )
            .current_dir(dir.path())
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave)
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output();
        let server = async {
            let (mut s, _) = listener.accept().await.unwrap();
            if steering {
                let mut ws = accept_async(s).await.unwrap();
                assert!(
                    ws.next()
                        .await
                        .unwrap()
                        .unwrap()
                        .to_text()
                        .unwrap()
                        .contains("response.create")
                );
                ws.send(Message::text(
                    r#"{"type":"response.created","response":{"id":"test"}}"#,
                ))
                .await
                .unwrap();
                assert!(
                    ws.next()
                        .await
                        .unwrap()
                        .unwrap()
                        .to_text()
                        .unwrap()
                        .contains("follow-up")
                );
                ws.close(None).await.unwrap();
            } else {
                common::read_request(&mut s, None).await;
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nRetry-After: 60\r\nConnection: close\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"discard-me\"}\n\n").await.unwrap();
                drop(s);
            }
            listener.accept().await.unwrap();
            panic!("unexpected automatic replay");
        };
        let out = tokio::select! {out=child=>out.unwrap(),_=server=>unreachable!(),_=tokio::time::sleep(Duration::from_secs(6))=>panic!("did not stop")};
        let log = reader.join().unwrap();
        assert!(out.status.success() && out.stdout.is_empty(), "{log}");
        if steering {
            assert!(log.contains("not replayed"), "{log}");
        }
        let saved = fs::read_to_string(transcript_path(dir.path())).unwrap();
        assert!(!saved.contains("follow-up") && !saved.contains("discard-me"));
    }
}

#[tokio::test]
async fn status_line_uses_saved_session_age_and_failure_state() {
    let home = tempdir().unwrap();
    let d = home.path();
    let (out, _) = common::run(
        d,
        &["test"],
        vec![serde_json::json!({"error":{"message":"rejected"}})],
    )
    .await;
    assert!(!out.status.success());
    let path = transcript_path(d).with_file_name("session.json");
    let mut meta: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(meta["status"], "error");
    meta["created_at"] = serde_json::json!(chrono::Utc::now() - chrono::Duration::hours(1));
    fs::write(&path, meta.to_string()).unwrap();
    fs::write(d.join(".novi/config.json"),serde_json::json!({"status_line":{"command":"cat > status.tmp; mv status.tmp status-event; echo saved-session-state","refresh_s":86400}}).to_string()).unwrap();
    let p = pty();
    let reader = interact(p.master, &[("saved-session-state", "\x04")]);
    let (out, _) = run_with(
        d,
        &[
            "--resume",
            path.parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
        ],
        vec![],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    assert!(out.status.success());
    reader.join().unwrap();
    let v: serde_json::Value =
        serde_json::from_slice(&fs::read(d.join("status-event")).unwrap()).unwrap();
    assert_eq!(v["status"], "error");
    assert_eq!(v["session"], meta["id"]);
    assert!(v["elapsed_s"].as_f64().unwrap() >= 3600.);
}

#[tokio::test]
async fn mcp_picker_and_schema_use_the_full_list_without_a_model_call() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let p = pty();
    fs::create_dir(home.join(".novi")).unwrap();
    let script = r#"read init;echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'
    read ready; read tools; echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"early"}],"nextCursor":"two"}}'
    read tools;echo '{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"late","description":"later page","inputSchema":{"title":"schema-detail"}}]}}'"#;
    fs::write(
        home.join(".novi/config.json"),
        serde_json::json!({"mcp_servers":{"demo":{"command":"/bin/sh","args":["-c",script]}}})
            .to_string(),
    )
    .unwrap();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/mcp\r"),
            ("MCP servers", "\r"),
            ("later page", "/mcp demo late\r"),
            ("schema-detail", "\x04"),
        ],
    );
    let (out, _) = run_with(home, &[], vec![], |cmd| {
        cmd.env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{log}");
    assert!(log.contains("demo · 2 tools"));
}

#[tokio::test]
async fn binding_empty_sessions_support_local_commands_even_before_login() {
    let home = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[(
            "Ask novi anything",
            "/new\r/rename First title\r/context show\r/fork\r/rename Copy title\r/exit\r",
        )],
    );
    let (out, _) = run_with(home.path(), &[], vec![], |cmd| {
        cmd.env_remove("OPENAI_BASE_URL")
            .env_remove("OPENAI_API_KEY")
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty());
    assert!(
        log.contains("0 items")
            && log.contains("Forked into session")
            && !log.contains("no session;")
    );
    let infos: Vec<serde_json::Value> = fs::read_dir(home.path().join(".novi/sessions"))
        .unwrap()
        .map(|dir| {
            serde_json::from_slice(&fs::read(dir.unwrap().path().join("session.json")).unwrap())
                .unwrap()
        })
        .collect();
    assert_eq!(infos.len(), 2);
    let source = infos.iter().find(|v| v["title"] == "First title").unwrap();
    let copy = infos.iter().find(|v| v["title"] == "Copy title").unwrap();
    assert_eq!(source["id"], copy["parent"]);
    assert_eq!(copy["interactive"], true);
    assert!(log.contains(source["id"].as_str().unwrap()));
}

#[tokio::test]
async fn changed_session_connection_requires_explicit_consent_before_fork() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let (out, _) = common::run(
        dir,
        &["private"],
        vec![complete(vec![text("original reply")])],
    )
    .await;
    assert!(out.status.success());
    let path = transcript_path(dir);
    let meta = path.with_file_name("session.json");
    let id = path
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    let before = fs::read(&meta).unwrap();
    let history = fs::read(&path).unwrap();
    for allow in [false, true] {
        let p = pty();
        let mut script = vec![
            ("Session connection changed", ""),
            ("[y/N]", if allow { "y\r" } else { "n\r" }),
        ];
        if allow {
            script.extend([("Branched from", "after switch\r"), ("Done in", "\x04")]);
        }
        let reader = interact(p.master, &script);
        let responses = if allow {
            vec![complete(vec![text("done")])]
        } else {
            vec![]
        };
        let (out, req) = run_with(dir, &["--resume", id, "--fork"], responses, |cmd| {
            let url = cmd
                .as_std()
                .get_envs()
                .find(|(k, _)| *k == "OPENAI_BASE_URL")
                .unwrap()
                .1
                .unwrap()
                .to_str()
                .unwrap()
                .replace("127.0.0.1", "localhost");
            cmd.env("OPENAI_BASE_URL", url)
                .env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        assert_eq!(out.status.success(), allow, "{log}");
        assert!(log.contains("localhost") && !log.contains("unit-secret"));
        assert_eq!(fs::read(&meta).unwrap(), before);
        assert_eq!(fs::read(&path).unwrap(), history);
        assert_eq!(
            fs::read_dir(dir.join(".novi/sessions")).unwrap().count(),
            1 + usize::from(allow)
        );
        if allow {
            assert_eq!(out.stdout, b"done\n");
            assert!(req[0]["input"].to_string().contains("original reply"));
        } else {
            assert!(out.stdout.is_empty());
        }
    }
}

#[tokio::test]
async fn startup_picker_cancel_starts_fresh_and_continue_prefers_interactive_history() {
    let home = tempdir().unwrap();
    let dir = home.path();
    // A recycled PTY number can otherwise select the first tab's saved session.
    for (tab, args, marker, keys) in [
        ("old", vec![], "Ask novi anything", "old message\r"),
        (
            "picker",
            vec!["--resume"],
            "Ask novi anything",
            "new message\r",
        ),
        ("fresh", vec!["-c"], "Resumed · 1 model calls", "more\r"),
    ] {
        if args == ["-c"] {
            let (out, _) =
                common::run(dir, &["batch"], vec![complete(vec![text("batch reply")])]).await;
            assert!(out.status.success());
        }
        let p = pty();
        let mut script = vec![];
        if args == ["--resume"] {
            script.push(("Enter resume", "\x1b"));
        }
        script.extend([(marker, keys), ("Done in", "\x04")]);
        let reader = interact(p.master, &script);
        let (out, req) = run_with(dir, &args, vec![complete(vec![text("done")])], |cmd| {
            cmd.env("TERM", "xterm")
                .env("TERM_SESSION_ID", tab)
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        assert!(out.status.success() && !log.contains("cancelled"));
        let history = req[0]["input"].as_array().unwrap();
        if args == ["-c"] {
            assert_eq!(common::first_task(&req[0]), "new message");
            assert!(log.contains("$0.0100"));
            let history = last_screen(&log);
            let mut resumed = history.split_once(marker).unwrap().1.lines().skip(1);
            assert_eq!(resumed.next(), Some(""), "{history}");
            assert_eq!(
                resumed.next(),
                Some(" ╭─ Me ────────────────╮"),
                "{history}"
            );
            assert_eq!(
                resumed.next(),
                Some(" │ more                │"),
                "{history}"
            );
        } else {
            assert_eq!(history.len(), 1);
        }
    }
}

#[tokio::test]
async fn edited_empty_session_survives_restart_before_first_request() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let editor = dir.join("editor.sh");
    fs::write(
        &editor,
        r#"echo '{"items":[{"role":"user","content":"saved note"}]}' > "$1""#,
    )
    .unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "/new\r"),
            ("novi  v", "/rename Research\r/context\r"),
            ("Your edits are sent", "\x04"),
        ],
    );
    let (out, _) = run_with(dir, &[], vec![], |cmd| {
        cmd.env("VISUAL", format!("/bin/sh {}", editor.display()))
            .env("TERM", "xterm")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{log}");
    let path = transcript_path(dir);
    let journal = fs::read_to_string(path.with_file_name("history.jsonl")).unwrap();
    assert_eq!(journal.matches("You edited context").count(), 1);
    let (out, req) = common::run(
        dir,
        &["-c", "question"],
        vec![complete(vec![text("answer")])],
    )
    .await;
    assert_eq!(out.stdout, b"answer\n");
    assert_eq!(req[0]["input"][0]["content"], "saved note");
    assert!(!req[0].to_string().contains("You edited context"));
    let meta: serde_json::Value =
        serde_json::from_slice(&fs::read(path.with_file_name("session.json")).unwrap()).unwrap();
    assert_eq!(meta["context_edits"], 1);
    assert_eq!(meta["title"], "Research");
}

#[tokio::test]
async fn account_gateway_replaces_missing_credentials_and_preserves_unsent_draft() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let cfg = dir.join(".novi/config.json");
    fs::write(&cfg, r#"{"catalog_prefetch":false,"model":"original"}"#).unwrap();
    let p = pty();
    let mut reader = None;
    let (out, req) = run_with(
        dir,
        &[],
        vec![complete(vec![text("connected reply")])],
        |cmd| {
            let url = cmd
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == "OPENAI_BASE_URL")
                .unwrap()
                .1
                .unwrap()
                .to_str()
                .unwrap();
            let url = format!("{url}\r");
            reader = Some(interact(
                p.master,
                &[
                    ("Ask novi anything", "draft message\r"),
                    ("Sign in", "\x1b[F\r"),
                    ("Gateway name", "office\r"),
                    ("Gateway URL", &url),
                    ("Gateway protocol", "\r"),
                    ("Key variable", "\x15TEST_GATEWAY_KEY\r"),
                    ("Default model", "\x15office-model\r"),
                    ("[y/N]", "y\r"),
                    ("Message not sent", ""),
                    ("draft message", "\r"),
                    ("Done in", "\x04"),
                ],
            ));
            cmd.env_remove("NOVI_MODEL")
                .env_remove("OPENAI_BASE_URL")
                .env_remove("OPENAI_API_KEY")
                .env("TEST_GATEWAY_KEY", "gateway-secret")
                .env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.unwrap().join().unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(req[0]["model"], "office-model");
    assert!(req[0]["input"].to_string().contains("draft message"));
    let settings = fs::read_to_string(cfg).unwrap();
    assert!(!settings.contains("gateway-secret") && !log.contains("gateway-secret"));
    assert!(settings.contains("original") && settings.contains("TEST_GATEWAY_KEY"));
}

#[tokio::test]
async fn account_switch_keeps_the_active_connection_and_resumes_it_by_id() {
    use serde_json::{Value, json};
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let cfg = dir.join(".novi/config.json");
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "hello\r"),
            ("Done in", "/login gateway home\r"),
            ("[y/N]", "y\r"),
            ("Current conversation keeps", "same service\r"),
            ("second", ""),
            ("Done in", "/new\r"),
            ("novi  v", "/model\r"),
            ("home-two", "\x1b[B\r"),
            ("Model: home-two", "/status\r"),
            ("Accounts", "\x04"),
        ],
    );
    let configure = |cmd: &mut tokio::process::Command| {
        cmd.env_remove("OPENAI_BASE_URL")
            .env_remove("NOVI_MODEL")
            .env("TEST_GATEWAY_KEY", "office-secret")
            .env("HOME_KEY", "home-secret");
    };
    let (out,req)=run_with(dir,&[],vec![complete(vec![text("first")]),complete(vec![text("second")])],|cmd|{
        let url=cmd.as_std().get_envs().find(|(k,_)|*k=="OPENAI_BASE_URL").unwrap().1.unwrap().to_str().unwrap();
        let gateway=|alias:&str, key:&str|json!({"name":"gateway","alias":alias,"custom":{"api_base":url,"provider":"openai-responses"},"key_env":key,"model":format!("{alias}-one"),"models":[format!("{alias}-one"),format!("{alias}-two")]});
        fs::write(&cfg,json!({"service":gateway("office","TEST_GATEWAY_KEY"),"connections":{"profile/gateway/home":gateway("home","HOME_KEY")}}).to_string()).unwrap();
        configure(cmd);
        cmd.env("TERM","xterm").stdin(p.slave.try_clone().unwrap()).stderr(p.slave);
    }).await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && !log.contains("office-secret") && !log.contains("home-secret"));
    assert!(req.iter().all(|v| v["model"] == "office-one"));
    let saved: Value = serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
    assert_eq!(saved["service"]["model"], "home-two");
    assert_eq!(
        saved["connections"]["profile/gateway/office"]["model"],
        "office-one"
    );
    let (out, req) = run_with(
        dir,
        &["-p", "-c", "resume"],
        vec![complete(vec![text("back")])],
        configure,
    )
    .await;
    assert_eq!(out.stdout, b"back\n");
    assert_eq!(req[0]["model"], "office-one");
    assert!(req[0]["input"].to_string().contains("same service"));
    let (out, _) = run_with(dir, &["models"], vec![], configure).await;
    assert_eq!(out.stdout, b"home-one\nhome-two\n");
}

#[tokio::test]
async fn account_cli_selects_and_removes_aliases_without_touching_the_base() {
    let home = tempdir().unwrap();
    let dir = home.path();
    fs::create_dir(dir.join(".novi")).unwrap();
    let cfg = dir.join(".novi/config.json");
    fs::write(&cfg, r#"{"model":"local","catalog_prefetch":false}"#).unwrap();
    for (args, answer) in [
        (
            vec!["login", "deepseek", "work", "--key-env", "COMPANY_KEY"],
            "n\r",
        ),
        (
            vec!["login", "deepseek", "work", "--key-env", "COMPANY_KEY"],
            "y\r",
        ),
        (
            vec!["login", "deepseek", "personal", "--key-env", "PRIVATE_KEY"],
            "y\r",
        ),
        (vec!["login", "deepseek", "work"], "y\r"),
        (vec!["logout", "deepseek", "personal"], "y\r"),
    ] {
        let before = fs::read(&cfg).unwrap();
        let p = pty();
        let reader = interact(p.master, &[("[y/N]", answer)]);
        let (out, _) = run_with(dir, &args, vec![], |cmd| {
            cmd.env_remove("OPENAI_BASE_URL")
                .env_remove("NOVI_MODEL")
                .env("COMPANY_KEY", "secret-1")
                .env("PRIVATE_KEY", "secret-2")
                .env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        assert_eq!(out.status.success(), answer == "y\r", "{log}");
        if out.status.success() {
            let shell = log.rsplit_once("\x1b[?1049l").unwrap().1;
            let action = match args[0] {
                "logout" => "disconnected",
                _ if args.len() == 3 => "selected",
                _ => "connected",
            };
            assert!(shell.contains(action), "{shell:?}");
        }
        assert!(!log.contains("secret-"));
        let after = fs::read(&cfg).unwrap();
        if answer == "n\r" {
            assert_eq!(before, after);
        }
        assert!(!String::from_utf8_lossy(&after).contains("secret-"));
    }
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
    assert_eq!(saved["service"]["alias"], "work");
    assert_eq!(saved["service"]["key_env"], "COMPANY_KEY");
    assert_eq!(saved["model"], "local");
    assert_eq!(saved["connections"], serde_json::json!({}));
}

#[tokio::test]
async fn account_vertex_uses_project_hint_and_checks_adc_without_invoking_gcloud() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let root = dir.join(".novi");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("config.json"), r#"{"catalog_prefetch":false}"#).unwrap();
    let adc = dir.join("application_default_credentials.json");
    for present in [false, true] {
        if present {
            fs::write(&adc, "{}").unwrap();
        }
        let p = pty();
        let mut steps = vec![("demo-project", "\r")];
        if present {
            steps.push(("[y/N]", "y\r"));
        }
        let reader = interact(p.master, &steps);
        let (out, _) = run_with(dir, &["login", "vertex"], vec![], |cmd| {
            cmd.env_remove("OPENAI_BASE_URL")
                .env_remove("NOVI_MODEL")
                .env("TERM", "xterm")
                .env("GOOGLE_CLOUD_PROJECT", "demo-project")
                .env("NOVI_GCLOUD", "/usr/bin/false")
                .env("CLOUDSDK_CONFIG", dir)
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        })
        .await;
        let log = reader.join().unwrap();
        assert_eq!(out.status.success(), present, "{log}");
        assert_eq!(
            fs::read_to_string(root.join("config.json"))
                .unwrap()
                .contains("demo-project"),
            present
        );
    }
}

#[tokio::test]
async fn usage_and_window_stops_return_to_prompt_without_automatic_resubmission() {
    let dir = tempdir().unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "one\r"),
            ("Usage limit reached", ""),
            ("Ask novi anything", "two\r"),
            ("context too large", ""),
            ("Ask novi anything", "/new\r"),
            ("novi  v", "fresh\r"),
            ("Done in", "\x04"),
        ],
    );
    let limit = serde_json::json!({"type":"response.failed","response":{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"limit"}}});
    let full =
        serde_json::json!({"error":{"code":"context_length_exceeded","message":"context full"}});
    let (out, req) = run_with(
        dir.path(),
        &[],
        vec![
            format!("data: {limit}\n\n").into(),
            full,
            complete(vec![text("done")]),
        ],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success() && out.stdout == b"done\n", "{log}");
    assert_eq!(req[1]["input"][1]["content"][0]["text"], "two");
    assert_eq!(req[2]["input"].as_array().unwrap().len(), 1);
    assert_eq!(common::first_task(&req[2]), "fresh");
}

#[tokio::test]
async fn edit_animation_holds_following_reply_until_skipped() {
    let home = tempdir().unwrap();
    let d = home.path();
    fs::create_dir(d.join(".novi")).unwrap();
    fs::write(d.join(".novi/config.json"),serde_json::json!({"context_window":10000,"status_line":{"command":"case $(cat) in *'\"busy\":false'*'\"model_calls\":2'*) echo release-stage;; esac","refresh_s":86400}}).to_string()).unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[
            ("Ask novi anything", "hello\r"),
            ("release-stage", "x"),
            (" › \x1b[0mx", "\x15\x04"),
        ],
    );
    let mut edit = complete(vec![call(
        "c1",
        r#"printf '{"items":[]}' > "$NOVI_SESSION/transcript.json""#,
    )]);
    edit["usage"]["input_tokens"] = serde_json::json!(6800);
    let (out, _) = run_with(
        d,
        &[],
        vec![edit, complete(vec![text("after-animation")])],
        |cmd| {
            cmd.env("TERM", "xterm")
                .stdin(p.slave.try_clone().unwrap())
                .stderr(p.slave);
        },
    )
    .await;
    let log = reader.join().unwrap();
    assert!(out.status.success());
    let before_release = log.split_once("release-stage").unwrap().0;
    let stage = before_release.split_once("68%").unwrap().1;
    assert!(log.contains("type to skip animation"));
    assert!(
        !stage.contains("Ask novi anything"),
        "idle prompt shown during animation"
    );
    assert!(log.find("release-stage").unwrap() < log.find("after-animation").unwrap());
    assert!(
        log.find("The model edited its own context").unwrap()
            < log.find("after-animation").unwrap()
    );
}

#[tokio::test]
async fn logout_by_variable_disambiguates_and_cancellation_keeps_connections() {
    let tmp = tempdir().unwrap();
    let d = tmp.path();
    fs::create_dir(d.join(".novi")).unwrap();
    let cfg = d.join(".novi/config.json");
    let account = |alias: &str| serde_json::json!({"name":"deepseek","alias":alias,"model":"test","key_env":"TEST_LOCAL","keychain":true});
    let original=serde_json::json!({"service":account("work"),"connections":{"profile/deepseek/home":account("home")}}).to_string();
    fs::write(&cfg, &original).unwrap();
    let p = pty();
    let reader = interact(
        p.master,
        &[("Remove which credential?", "\r"), ("[y/N]", "n\r")],
    );
    let (out, _) = run_with(d, &["logout", "--key-env", "TEST_LOCAL"], vec![], |c| {
        c.env("TERM", "xterm")
            .env_remove("OPENAI_BASE_URL")
            .env("TEST_LOCAL", "private-test-token")
            .stdin(p.slave.try_clone().unwrap())
            .stderr(p.slave);
    })
    .await;
    let screen = reader.join().unwrap();
    assert!(!out.status.success() && !screen.contains("private-test-token"));
    assert_eq!(fs::read_to_string(cfg).unwrap(), original);
}
