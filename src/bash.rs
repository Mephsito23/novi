use anyhow::Result;
#[cfg(unix)]
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use serde_json::{Value, json};
use std::{
    env,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
#[cfg(unix)]
use tokio::net::unix::pipe;
use tokio::{io::AsyncReadExt, process::Command};

const OUTPUT_LIMIT: usize = 40_000;

pub fn spec() -> Value {
    json!({
        "type":"function", "name":"bash", "strict":false,
        "description":"Run Bash in the project directory. First choice for pipelines, loops, conditionals, Git, builds and tests. In scripts prefer nread over cat, nsearch over rg/grep on files, nglob over find, nast_search for syntax and nsymbols for outlines. Filter their output normally. For standalone file operations call native tools directly; use edit/write for changes. Returns combined stdout/stderr and exit code. Default timeout: 120 seconds. $NOVI_SESSION contains transcript.json.",
        "parameters": {"type":"object", "properties":{
            "command":{"type":"string"},
            "description":{"type":"string", "description":"Briefly describe the action and its effects in the user's language."},
            "timeout_s":{"type":"integer", "minimum":1, "maximum":86400}
        }, "required":["command"], "additionalProperties":false}
    })
}

// Ctrl-C drops the task future; kill the whole group, not just the shell.
pub struct ProcessGroup(
    pub tokio::process::Child,
    // Kept alive until the child scope ends. Closing the last handle kills the job.
    #[cfg(windows)]
    #[allow(dead_code)]
    std::os::windows::io::OwnedHandle,
);
impl ProcessGroup {
    pub fn spawn(cmd: &mut Command) -> std::io::Result<Self> {
        cmd.kill_on_drop(true);
        #[cfg(unix)]
        {
            // A process group alone lets interactive shells claim Novi's controlling tty.
            // setsid also creates the process group used by Drop.
            // SAFETY: the child only calls async-signal-safe setsid and converts errno.
            unsafe {
                cmd.pre_exec(|| {
                    nix::unistd::setsid()?;
                    Ok(())
                });
            }
            // macOS can write malloc diagnostics to inherited fd 2 inside fork,
            // before std installs the child's pipes. Cover only synchronous spawn,
            // including background TUI tasks that don't inherit the VIEW task-local.
            #[cfg(target_os = "macos")]
            if crossterm::terminal::is_raw_mode_enabled()? {
                use rustix::stdio::dup2_stderr;
                use std::os::fd::{AsFd, OwnedFd};

                struct Restore(OwnedFd);
                impl Drop for Restore {
                    fn drop(&mut self) {
                        let _ = rustix::io::retry_on_intr(|| dup2_stderr(&self.0));
                    }
                }

                let stderr = std::io::stderr().lock();
                let saved = stderr.as_fd().try_clone_to_owned()?;
                dup2_stderr(std::fs::File::create("/dev/null")?)?;
                let _restore = Restore(saved);
                return Ok(Self(cmd.spawn()?));
            }
            Ok(Self(cmd.spawn()?))
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(0x08000000);
            for key in ["SystemRoot", "USERPROFILE", "TEMP", "TMP", "PATH"] {
                if let Some(value) = env::var_os(key) {
                    cmd.env(key, value);
                }
            }
            let child = cmd.spawn()?;
            let job = crate::platform::job(&child)?;
            Ok(Self(child, job))
        }
    }
}
#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        let Some(id) = self.0.id() else { return };
        let group = Pid::from_raw(id as i32);
        // On macOS a concurrent fork may miss the first group signal. Reap the
        // leader and retry until the group disappears; bound shutdown time.
        let deadline = Instant::now() + Duration::from_millis(100);
        loop {
            let gone = killpg(group, Signal::SIGKILL) == Err(nix::errno::Errno::ESRCH);
            let _ = self.0.try_wait();
            if gone || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

pub async fn confirm(
    command: &str,
    timeout: u64,
    share: bool,
    remote: Option<&crate::remote::Workspace>,
) -> Result<bool> {
    let msg = format!(
        "cwd: {:?} · {timeout}s\n$ {command:?}\nRun without sandbox{}? [y/N]",
        match remote {
            Some(workspace) => workspace.label(),
            None => env::current_dir()?.display().to_string(),
        },
        if share {
            " and send output to the model"
        } else {
            " privately"
        }
    );
    confirm_message(msg).await
}

pub(crate) async fn confirm_message(msg: String) -> Result<bool> {
    if crate::tui::active() {
        let (w, h) = crate::style::size();
        if unicode_width::UnicodeWidthStr::width(msg.as_str()) / w.max(1) + 8 >= h {
            crate::tui::line!("{msg}");
            return crate::tui::confirm(
                "Review the entire command above before approving [y/N]".into(),
            )
            .await;
        }
        crate::tui::confirm(msg).await
    } else {
        eprint!("{msg} ");
        Ok(matches!(
            crate::read_input(false).await?.trim(),
            "y" | "Y" | "yes"
        ))
    }
}

pub(crate) fn exit_status(code: impl std::fmt::Display, elapsed: Duration) -> String {
    // Do not round a sub-second command up across the TUI's one-second threshold.
    let millis = elapsed.as_millis();
    let time = if (950..1000).contains(&millis) {
        format!("0.{millis}")
    } else {
        format!("{:.1}", elapsed.as_secs_f64())
    };
    format!("[exit {code}, {time}s]")
}

// Count command sites, not argv or expanded shell traces (which can contain secrets).
pub fn command_names(script: &str, key: Option<&str>) -> Vec<String> {
    let Ok(tree) = ast_grep_core::AstGrep::try_new(script, ast_grep_language::SupportLang::Bash)
    else {
        return Vec::new();
    };
    tree.root()
        .dfs()
        .filter(|node| node.kind() == "command_name")
        .filter_map(|node| {
            let words = shlex::split(&node.text())?;
            let [word] = words.as_slice() else {
                return None;
            };
            let name = word.rsplit('/').next()?;
            if name.is_empty()
                || name.len() > 255
                || key.is_some_and(|k| name.contains(k))
                || !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_-.+:[".contains(c))
            {
                return None;
            }
            Some(name.to_owned())
        })
        .collect()
}

pub async fn execute(
    command: &str,
    dir: Option<&Path>,
    seconds: u64,
    key: Option<&str>,
    remote: Option<&crate::remote::Workspace>,
) -> Result<String> {
    crate::tui::shell_command(command, key);
    Ok(run_command(command, dir, seconds, key, remote).await?.0)
}
// Use the running executable, not a possibly older `novi` on PATH. Keep project
// paths stable across `cd` and leave Bash builtins (especially `read`) alone.
const TOOL_FUNCTIONS: &str = r#"
_novi_root=$PWD
_novi_tool() ( builtin cd -- "$_novi_root" && exec "$NOVI_BIN" tool "$@" )
nread() { _novi_tool read "$@"; }
nglob() { _novi_tool glob "$@"; }
nsearch() { _novi_tool search "$@"; }
nast_search() { _novi_tool ast_search "$@"; }
nsymbols() { _novi_tool symbols "$@"; }
"#;

pub(crate) async fn run_command(
    command: &str,
    dir: Option<&Path>,
    seconds: u64,
    key: Option<&str>,
    remote: Option<&crate::remote::Workspace>,
) -> Result<(String, Option<i32>, bool)> {
    if let Some(workspace) = remote {
        let job = crate::remote::Job::Bash {
            command: command.into(),
            seconds,
        };
        let (text, code, timed_out): (String, Option<i32>, bool) =
            workspace.run(job, seconds).await?;
        let mut text = redact_output(&text);
        if let Some(key) = key {
            text = text.replace(key, "[redacted]");
        }
        return Ok((text, code, timed_out));
    }
    let start = Instant::now();
    #[cfg(unix)]
    let (fd, mut read) = {
        let (write, read) = pipe::pipe()?;
        (write.into_blocking_fd()?, read)
    };
    #[cfg(windows)]
    let (fd, mut read) = {
        let (read, write) = std::io::pipe()?;
        let handle = std::os::windows::io::OwnedHandle::from(read);
        (
            write,
            tokio::fs::File::from_std(std::fs::File::from(handle)),
        )
    };
    let mut group = ProcessGroup::spawn(
        Command::new(crate::platform::bash())
            .args(["--noprofile", "--norc", "-c"])
            .arg(format!("{TOOL_FUNCTIONS}{command}"))
            .env_clear()
            .env("NOVI_BIN", env::current_exe()?)
            .envs(env::vars_os().filter(|(k, _)| {
                matches!(
                    k.to_str(),
                    Some(
                        "HOME"
                            | "NOVI_HOME"
                            | "PATH"
                            | "LANG"
                            | "USER"
                            | "TMPDIR"
                            | "LC_ALL"
                            | "SHELL"
                            | "TZ"
                    )
                )
            }))
            .envs(dir.map(|p| ("NOVI_SESSION", p)))
            .envs(crate::acp::mcp_env())
            .stdin(Stdio::null())
            .stdout(fd.try_clone()?)
            .stderr(fd),
    )?;
    let mut output = Vec::new();
    let mut truncated = false;
    let mut last = 0;
    let mut withheld = false;

    let mut overwrite = false;
    let capture = async {
        let mut buf = [0; 8192];
        loop {
            let n = read.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            let keep = n.min(4_000_000 - output.len());
            output.extend_from_slice(&buf[..keep]);
            truncated |= n != keep;
            // Redact whole lines before trimming. A label or private key header can cross reads.
            crate::cli::events::activity();
            if (crate::tui::active() || crate::cli::events::active())
                && !withheld
                && let Some(newline) = buf[..keep]
                    .iter()
                    .rposition(|&b| matches!(b, b'\n' | b'\r'))
            {
                let end = output.len() - keep + newline + 1;
                let lines = String::from_utf8_lossy(&output[last..end]);
                last = end;
                withheld = lines.contains("PRIVATE KEY-----");
                let mut preview = String::new();
                let mut replace_last = false;
                if !withheld {
                    for part in lines.split_inclusive(['\n', '\r']) {
                        if overwrite && part != "\n" {
                            if !preview.contains('\n') {
                                replace_last = true;
                            }
                            preview.truncate(preview.rfind('\n').map_or(0, |i| i + 1));
                        }
                        let mut safe = redact_output(part.trim_end_matches(['\n', '\r']));
                        if let Some(secret) = key {
                            safe = safe.replace(secret, "[redacted]");
                        }
                        preview.push_str(safe.trim_end_matches('\n'));
                        overwrite = part.ends_with('\r');
                        if !overwrite {
                            preview.push('\n');
                        }
                    }
                }
                if crate::acp::active() {
                    crate::acp::tool_output(&preview, replace_last, withheld)?;
                } else if crate::cli::events::active() {
                    crate::cli::events::tool_output(&preview, replace_last, withheld)?;
                } else {
                    crate::tui::live_tool(&preview, replace_last, withheld);
                }
            }
        }
        group.0.wait().await
    };
    let result = tokio::time::timeout(Duration::from_secs(seconds), capture).await;
    drop(group);
    let timed_out = result.is_err();
    let (tail, exit_code) = match result {
        Ok(status) => {
            let status = status?;
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| status.to_string());
            (exit_status(code, start.elapsed()), status.code())
        }
        Err(_) => (
            format!("[killed after {seconds}s timeout; effects unknown]"),
            None,
        ),
    };
    let normalized = String::from_utf8_lossy(&output)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut text = redact_output(&normalized);
    if let Some(secret) = key {
        text = text.replace(secret, "[redacted]");
    }
    if truncated {
        text.push_str("\n[output truncated at 4000000 bytes]");
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&tail);
    Ok((text, exit_code, timed_out))
}

pub fn archive(dir: &Path, text: &str) -> Option<String> {
    let save = || -> Result<String> {
        use std::io::Write;
        let mut file = tempfile::Builder::new()
            .prefix("output-")
            .suffix(".txt")
            .tempfile_in(dir)?;
        file.write_all(text.as_bytes())?;
        let (_, path) = file.keep()?;
        Ok(path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned())
    };
    match save() {
        Ok(name) => Some(name),
        Err(err) => {
            crate::tui::line!("novi: could not save tool output: {err}");
            None
        }
    }
}

// The journal is editable. Only regular capture files in this session are eligible.
pub fn capture(dir: &Path, name: &str) -> Option<String> {
    use std::io::Read;
    let id = name.strip_prefix("output-")?.strip_suffix(".txt")?;
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    let path = dir.join(name);
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let f = crate::platform::private_file().read(true).open(path).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    f.take(4_001_025).read_to_string(&mut text).ok()?;
    (text.len() <= 4_001_024).then(|| redact_output(&text))
}

pub fn for_model(text: String) -> String {
    truncate_middle(text, OUTPUT_LIMIT, None)
}

pub fn truncate_middle(mut text: String, limit: usize, archive: Option<&str>) -> String {
    if limit == 0 || text.len() <= limit {
        return text;
    }
    // run_command appends these lines after capturing stdout and stderr. Keep
    // them intact even when the user only wants a few characters of output.
    let is_status = |line: &str| line.starts_with("[exit ") || line.starts_with("[killed after ");
    let body = match text.rsplit_once('\n') {
        None if is_status(&text) => return text,
        Some((body, status)) if is_status(status) => body
            .strip_suffix("\n[output truncated at 4000000 bytes]")
            .unwrap_or(body),
        _ => &text,
    };
    let chars = body.chars().count();
    if chars > limit {
        let head = limit / 2;
        let left = body.char_indices().nth(head).map_or(body.len(), |p| p.0);
        let right = body
            .char_indices()
            .rev()
            .nth(limit - head - 1)
            .map_or(body.len(), |p| p.0);
        let location = archive
            .map(|name| format!("; captured output: $NOVI_SESSION/{name}"))
            .unwrap_or_default();
        text.replace_range(
            left..right,
            &format!("\n…[{} chars truncated{location}]…\n", chars - limit),
        );
    }
    text
}
// Best effort for accidental disclosure in command output, not a shell sandbox.
pub fn redact_output(output: &str) -> String {
    if output.contains("PRIVATE KEY-----") {
        return "[output withheld: private key]".into();
    }
    output
        .split_inclusive('\n')
        .map(|line| {
            let upper = line.to_ascii_uppercase();
            if let Some((label, _)) = upper.split_once(['=', ':'])
                && [
                    "API_KEY",
                    "APIKEY",
                    "API-KEY",
                    "SECRET",
                    "TOKEN",
                    "PASSWORD",
                    "AUTHORIZATION",
                ]
                .iter()
                .any(|k| label.contains(k))
            {
                return "[redacted]\n";
            }
            line
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn counts_bash_command_names_not_arguments_or_script_data() {
        let script = r#"LANG=C /bin/cat file | grep 'fake | sed' && head -2
            # awk
            echo "$(pwd)"; 'cat' <<'EOF'
            not_a_tool | other
EOF
            "$tool"; unit-secret; ./build.sh > log
        "#;
        assert_eq!(
            command_names(script, Some("unit-secret")),
            ["cat", "grep", "head", "echo", "pwd", "cat", "build.sh"]
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn tui_keeps_fork_diagnostics_off_screen_but_captures_command_errors() {
        // Isolate the process-wide atfork handler and raw mode from the test runner.
        if env::var_os("NOVI_TEST_FORK_CHILD").is_none() {
            let pty = nix::pty::openpty(None, None).unwrap();
            let result = std::process::Command::new(env::current_exe().unwrap())
                .args(["--exact", "bash::tests::tui_keeps_fork_diagnostics_off_screen_but_captures_command_errors", "--nocapture"])
                .env_clear()
                .env("NOVI_TEST_FORK_CHILD", "1")
                .stdin(pty.slave)
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
            assert_eq!(String::from_utf8_lossy(&result.stderr), "restored\n");
            return;
        }

        extern "C" fn diagnostic() {
            // SAFETY: write is async-signal-safe and the buffer is static.
            let msg = b"fork warning\n";
            unsafe { nix::libc::write(2, msg.as_ptr().cast(), msg.len()) };
        }
        crossterm::terminal::enable_raw_mode().unwrap();
        // SAFETY: the callback lives for this process and only calls write(2).
        assert_eq!(
            unsafe { nix::libc::pthread_atfork(None, None, Some(diagnostic)) },
            0
        );
        let mut group = ProcessGroup::spawn(
            Command::new("/bin/bash")
                .args(["-c", "echo error >&2"])
                .stderr(Stdio::piped()),
        )
        .unwrap();
        let mut text = String::new();
        group
            .0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut text)
            .await
            .unwrap();
        assert!(group.0.wait().await.unwrap().success());
        assert_eq!(text, "error\n");
        assert!(ProcessGroup::spawn(&mut Command::new("/nonexistent/novi")).is_err());
        // The disposable PTY closes with this subprocess.
        eprintln!("restored");
    }

    #[tokio::test]
    async fn detached_command_still_stops_its_process_group_on_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut command = Command::new("/bin/bash");
        command
            .env_clear()
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .args(["-c", "echo $$ > pid; /bin/sleep 10; exit 0"]);
        let group = ProcessGroup::spawn(&mut command).unwrap();
        let pid = Pid::from_raw(group.0.id().unwrap() as i32);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pid_file.exists() {
            assert!(Instant::now() < deadline);
            tokio::task::yield_now().await;
        }
        assert_eq!(nix::unistd::getsid(Some(pid)).unwrap(), pid);
        drop(group);
        assert_eq!(killpg(pid, None), Err(nix::errno::Errno::ESRCH));
    }
}
