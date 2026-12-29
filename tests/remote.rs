#![cfg(unix)]
mod common;
use common::{call, complete, run, run_with, text, transcript_path};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};
use tempfile::tempdir;

// Only the transport is fake: the subprocess on the other end is the actual worker.
fn ssh(dir: &Path) -> String {
    fs::create_dir(dir.join("remote")).unwrap();
    let path = dir.join("ssh");
    fs::write(
        &path,
        r##"#!/bin/sh
set -eu
[ -z "${OPENAI_API_KEY-}${OPENAI_BASE_URL-}${NOVI_SESSION-}" ] || exit 99
printf '%s' "$*" | tr '\n' ' ' >> "$HOME/ssh.log"
printf '\n' >> "$HOME/ssh.log"
while [ "$1" != -- ]; do shift; done
[ "$2" = user@server ] && [ "$#" = 3 ] || exit 98
export HOME="$HOME/remote"
cd "$HOME"
[ ! -f offline ] || exit 255
if [ -f portable ]; then PATH=/usr/bin:/bin; fi
exec /bin/sh -c "$3"
"##,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    let bin = Path::new(env!("CARGO_BIN_EXE_novi")).parent().unwrap();
    format!("{}:{}:/usr/bin:/bin", dir.display(), bin.display())
}

fn tool(id: &str, name: &str, args: Value) -> Value {
    json!({"type":"function_call", "name":name, "call_id":id, "arguments":args.to_string()})
}

#[tokio::test]
async fn ssh_routes_the_whole_batch_and_never_replays_on_disconnect() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let path = ssh(dir);
    let project = dir.join("remote/a 'project'");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("source"), "on-server").unwrap();
    fs::write(dir.join("source"), "on-client").unwrap();
    let calls = vec![
        tool("a", "read", json!({"path":"source"})),
        tool(
            "b",
            "edit",
            json!({"path":"source", "old":"server", "new":"host"}),
        ),
        tool(
            "c",
            "write",
            json!({"path":"new", "content":"$(touch injected)"}),
        ),
        tool("d", "search", json!({"pattern":"on-host"})),
        call("e", "nread source; echo other > source"),
        tool(
            "f",
            "write",
            json!({"path":"source", "content":"bad", "overwrite":true}),
        ),
        tool("g", "read", json!({"path":"../source"})),
        call("h", "touch ../offline"),
        call("i", "touch must-not-run"),
    ];
    let (out, requests) = run_with(
        dir,
        &[
            "--yes",
            "--remote",
            "user@server -p 2202 -i ~/.ssh/test -J relay",
            "--remote-dir",
            "~/a 'project'",
            "-p",
            "check",
        ],
        vec![complete(calls), complete(vec![text("done")])],
        |cmd| {
            cmd.env("PATH", path);
        },
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), "done");
    let context = requests[0]["input"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        context.contains("SSH user@server:2202:")
            && context.contains("a 'project'")
            && !context.contains(".ssh/test"),
        "{context}"
    );
    let outputs: Vec<_> = requests[1]["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["output"].as_str())
        .collect();
    for (i, needle) in [
        (0, "on-server"),
        (1, "+on-host"),
        (3, "on-host"),
        (4, "on-host"),
        (5, "file changed"),
        (6, "project-relative"),
        (8, "outcome unknown"),
    ] {
        assert!(outputs[i].contains(needle), "{outputs:?}");
    }
    assert_eq!(
        fs::read_to_string(project.join("source")).unwrap(),
        "other\n"
    );
    assert_eq!(
        fs::read_to_string(project.join("new")).unwrap(),
        "$(touch injected)"
    );
    assert_eq!(fs::read_to_string(dir.join("source")).unwrap(), "on-client");
    for name in ["injected", "must-not-run"] {
        assert!(!dir.join(name).exists() && !project.join(name).exists());
    }
    let log = fs::read_to_string(dir.join("ssh.log")).unwrap();
    assert_eq!(log.lines().count(), 10);
    assert!(
        log.contains("-oStrictHostKeyChecking=yes")
            && log.contains("-p 2202")
            && log.contains("-J relay")
    );
    assert!(!log.contains("touch"));
    let (out, _) = run(dir, &["-p", "--yes", "-c", "next"], vec![]).await;
    assert!(
        !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("--remote HOST")
    );
}

#[tokio::test]
async fn ssh_reports_timeout_and_verifies_directory_move_versions() {
    for portable in [false, true] {
        let tmp = tempdir().unwrap();
        let d = tmp.path();
        let path = ssh(d);
        let root = d.join("remote");
        if portable {
            fs::write(root.join("portable"), "").unwrap();
        }
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/file"), "original").unwrap();
        let calls = vec![
            tool(
                "timeout",
                "bash",
                json!({"command":"sleep 4","timeout_s":1}),
            ),
            tool("mkdir", "mkdir", json!({"path":"dir"})),
            tool("unread", "move", json!({"path":"src","to":"other"})),
            tool("read", "read", json!({"path":"src/file"})),
            tool("move", "move", json!({"path":"src","to":"dir/moved"})),
            tool("again", "read", json!({"path":"dir/moved/file"})),
            tool("delete", "delete", json!({"path":"dir/moved/file"})),
        ];
        let (out, _) = run_with(
            d,
            &["--yes", "--remote", "user@server", "-p", "--json", "check"],
            vec![complete(calls), complete(vec![text("ok")])],
            |cmd| {
                cmd.env("PATH", path);
            },
        )
        .await;
        assert!(out.status.success(), "{out:?}");
        let events: Vec<Value> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let end = |id: &str| {
            events
                .iter()
                .find(|e| e["type"] == "tool_end" && e["call_id"] == id)
                .unwrap()
        };
        assert_eq!(end("timeout")["timed_out"], true);
        assert_eq!(end("timeout")["status"], "timeout");
        assert_eq!(events.last().unwrap()["tool_summary"]["timeout"], 1);
        assert_eq!(end("unread")["status"], "failed");
        for id in ["mkdir", "read", "move", "again", "delete"] {
            assert_eq!(end(id)["status"], "succeeded", "{}", end(id));
        }
        assert!(
            !root.join("src").exists()
                && !root.join("other").exists()
                && root.join("dir/moved").is_dir()
                && !root.join("dir/moved/file").exists()
        );
    }
}
#[tokio::test]
async fn failed_ssh_resume_does_not_create_a_fork() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let path = ssh(dir);
    let (out, _) = run_with(
        dir,
        &["-p", "--yes", "--remote", "user@server", "first"],
        vec![complete(vec![text("done")])],
        |cmd| {
            cmd.env("PATH", &path);
        },
    )
    .await;
    assert!(out.status.success());
    let session = transcript_path(dir).with_file_name("session.json");
    let before = fs::read(&session).unwrap();
    let id = session
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    for args in [
        vec!["-p", "--yes", "-c", "--fork", "next"],
        vec!["-p", "--yes", "--resume", id, "--fork", "next"],
    ] {
        let (out, _) = run(dir, &args, vec![]).await;
        assert!(
            !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("--remote HOST")
        );
        assert_eq!(fs::read_dir(dir.join(".novi/sessions")).unwrap().count(), 1);
        assert_eq!(fs::read(&session).unwrap(), before);
    }
    fs::write(dir.join("remote/offline"), "").unwrap();
    let (out, _) = run_with(
        dir,
        &[
            "-p",
            "--yes",
            "-c",
            "--fork",
            "--remote",
            "user@server",
            "next",
        ],
        vec![],
        |cmd| {
            cmd.env("PATH", path);
        },
    )
    .await;
    assert!(
        !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("SSH probe failed")
    );
    assert_eq!(fs::read_dir(dir.join(".novi/sessions")).unwrap().count(), 1);
    assert_eq!(fs::read(&session).unwrap(), before);
}

#[tokio::test]
async fn ssh_reads_referenced_skills_locally_but_not_project_files() {
    let home = tempdir().unwrap();
    let dir = home.path().canonicalize().unwrap();
    let path = ssh(&dir);
    let skill = dir.join(".novi/skills/demo/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(
        &skill,
        "---\nname: demo\ndisable-model-invocation: true\n---\nlocal skill body",
    )
    .unwrap();
    fs::write(
        dir.join(".novi/config.json"),
        r#"{"skill_mode":"reference"}"#,
    )
    .unwrap();
    fs::write(dir.join("source"), "client only").unwrap();
    fs::write(dir.join("remote/source"), "server only").unwrap();
    let calls = vec![
        tool("a", "read", json!({"path":skill})),
        tool("b", "read", json!({"files":[skill]})),
        tool("c", "read", json!({"files":[skill,"source"]})),
        tool("d", "read", json!({"path":"source"})),
    ];
    let (out, req) = run_with(
        &dir,
        &["-p", "--yes", "--remote", "user@server", "/demo check"],
        vec![complete(calls), complete(vec![text("done")])],
        |cmd| {
            cmd.env("PATH", path);
        },
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    let outputs: Vec<_> = req[1]["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["output"].as_str())
        .collect();
    assert!(
        outputs[0].contains("local skill body") && outputs[1].contains("local skill body"),
        "{outputs:?}"
    );
    assert!(outputs[2].contains("separate"));
    assert!(outputs[3].contains("server only"));
    assert!(!req[1].to_string().contains("client only"));
    assert_eq!(
        fs::read_to_string(dir.join("ssh.log"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[tokio::test]
async fn ssh_without_remote_novi_uses_python_without_installing_anything() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let path = ssh(dir);
    let remote = dir.join("remote");
    fs::write(remote.join("portable"), "").unwrap();
    fs::write(remote.join("demo.py"), "def first():\n    pass\n").unwrap();
    fs::write(remote.join(".env"), "excluded-value").unwrap();
    std::os::unix::fs::symlink("../", remote.join("outside")).unwrap();
    let calls = vec![
        call("a", "printf '%s' remote-ok"),
        tool("b", "read", json!({"path":"demo.py"})),
        tool(
            "c",
            "edit",
            json!({"path":"demo.py", "old":"first", "new":"second"}),
        ),
        tool(
            "d",
            "write",
            json!({"path":"a 'file'", "content":"$(touch injected)"}),
        ),
        tool("e", "search", json!({"pattern":"second"})),
        tool("f", "glob", json!({"pattern":"**/*.py"})),
        tool("g", "read", json!({"path":".env"})),
        tool(
            "h",
            "write",
            json!({"path":"outside/escape", "content":"bad"}),
        ),
        call("i", "echo changed > demo.py"),
        tool(
            "j",
            "write",
            json!({"path":"demo.py", "content":"bad", "overwrite":true}),
        ),
    ];
    let (out, requests) = run_with(
        dir,
        &["--yes", "--remote", "user@server", "-p", "check"],
        vec![complete(calls), complete(vec![text("done")])],
        |cmd| {
            cmd.env("PATH", path);
        },
    )
    .await;
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("portable (Python)"));
    assert!(
        requests[0]["input"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Portable mode")
    );
    let outputs: Vec<_> = requests[1]["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["output"].as_str())
        .collect();
    for (i, needle) in [
        (0, "remote-ok"),
        (1, "def first"),
        (2, "+def second"),
        (4, "def second"),
        (5, "demo.py"),
        (6, "excluded path"),
        (7, "exit 1"),
        (9, "file changed"),
    ] {
        assert!(outputs[i].contains(needle), "{outputs:?}");
    }
    assert!(!requests[1].to_string().contains("excluded-value"));
    assert_eq!(
        fs::read_to_string(remote.join("demo.py")).unwrap(),
        "changed\n"
    );
    assert_eq!(
        fs::read_to_string(remote.join("a 'file'")).unwrap(),
        "$(touch injected)"
    );
    assert!(!dir.join("escape").exists() && !remote.join("injected").exists());
    assert_eq!(fs::read_dir(remote).unwrap().count(), 5);
}

#[tokio::test]
async fn slash_commands_change_only_the_selected_workspace() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let path = ssh(dir);
    fs::create_dir(dir.join("remote/app")).unwrap();
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut master = fs::File::from(pty.master);
    writeln!(master,"/remote ssh user@server\n/remote cd app\n/remote cd missing\n/remote status\n/remote exec touch remote-one\n/remote disconnect\n!!touch local\n/remote reconnect\n!!touch remote-two\n/exit").unwrap();
    let reader = std::thread::spawn(move || {
        let mut output = vec![];
        // A PTY master may return EIO instead of EOF after the slave closes.
        let _ = master.read_to_end(&mut output);
        String::from_utf8_lossy(&output).into_owned()
    });
    let (out, _) = run_with(dir, &[], vec![], |cmd| {
        cmd.env("PATH", path)
            .stdin(pty.slave.try_clone().unwrap())
            .stderr(pty.slave);
    })
    .await;
    let terminal = reader.join().unwrap();
    assert!(
        out.status.success() && terminal.contains("tools run remotely"),
        "{terminal}"
    );
    for name in ["remote-one", "remote-two"] {
        assert!(dir.join("remote/app").join(name).exists() && !dir.join(name).exists());
    }
    assert!(dir.join("local").exists() && !dir.join("remote/app/local").exists());
    let meta: Value = serde_json::from_slice(
        &fs::read(transcript_path(dir).with_file_name("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(meta["remote"]["active"], true);
    assert!(
        meta["remote"]["cwd"]
            .as_str()
            .unwrap()
            .ends_with("/remote/app")
    );
}

#[tokio::test]
async fn ssh_requires_explicit_permission_and_rejects_untrusted_options() {
    let home = tempdir().unwrap();
    let dir = home.path();
    let path = ssh(dir);
    for args in [
        vec!["--remote", "user@server"],
        vec!["--yes", "--remote", "user@server -o ProxyCommand=bad"],
        vec!["--yes", "--remote", "user@server -p 0"],
        vec!["--yes", "--remote", "user:password@server"],
        vec!["ssh-worker"],
    ] {
        let (out, _) = run_with(dir, &args, vec![], |cmd| {
            cmd.env("PATH", &path);
        })
        .await;
        assert!(!out.status.success() && out.stdout.is_empty() && !out.stderr.is_empty());
    }
    assert!(!dir.join("ssh.log").exists());
}
