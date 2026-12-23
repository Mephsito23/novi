use anyhow::{Result, bail, ensure};
#[cfg(unix)]
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use serde::Deserialize;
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
        "description":"Run Bash in the project directory. Returns combined stdout/stderr and exit code. Default timeout: 120 seconds. $NOVI_SESSION contains transcript.json.",
        "parameters": {"type":"object", "properties":{
            "command":{"type":"string"},
            "description":{"type":"string", "description":"Briefly describe the action and its effects in the user's language."},
            "timeout_s":{"type":"integer", "minimum":1, "maximum":86400}
        }, "required":["command"], "additionalProperties":false}
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bash {
    command: String,
    description: Option<String>,
    timeout_s: Option<u64>,
}

pub async fn invoke(
    call: &Value,
    session: &mut crate::session::Session,
    yes: bool,
    terminal: bool,
    ui: crate::style::Ui,
    model: &crate::model::Model,
    cache: &mut Option<crate::model::cache::Cache>,
) -> Result<String> {
    let cfg = &model.config;
    if call["name"] != "bash" {
        return Ok("Unknown tool. Only bash is available; nothing was run.".into());
    }
    let args = call["arguments"].as_str().unwrap_or("");
    let Ok(args) = serde_json::from_str::<Bash>(args) else {
        return Ok("bash: invalid arguments; nothing was run".into());
    };
    let timeout = args.timeout_s.unwrap_or(120);
    if !(1..=86400).contains(&timeout)
        || args.command.trim().is_empty()
        || args.command.contains('\0')
    {
        return Ok("bash: expected a command and timeout_s in 1..86400; nothing was run".into());
    }
    if crate::tui::active() {
        let mut command = redact_output(&args.command);
        if let Some(key) = &cfg.key {
            command = command.replace(key, "[redacted]");
        }
        crate::tui::action(&command);
    } else if !crate::cli::events::active() {
        if ui.live {
            ui.command(&args.command, args.description.as_deref(), timeout, !yes);
        } else if let Some(description) = args.description {
            eprintln!("bash: {description:?}");
        }
    }
    if !yes {
        ensure!(
            terminal,
            "Bash requires terminal confirmation or --yes; nothing was run"
        );
        let allowed = if crate::tui::active() {
            confirm(&args.command, timeout, true).await?
        } else {
            if ui.live {
                eprintln!(" │  cwd: {:?}", env::current_dir()?);
                eprint!(
                    "{} ",
                    ui.paint(
                        crate::style::Tone::Warn,
                        " ├─ Run without sandbox and send output to the model? [y/N]"
                    )
                );
            } else {
                eprint!(
                    "cwd: {:?}\ncommand: {:?}\nRun without sandbox and send output to the model? [y/N] ",
                    env::current_dir()?,
                    args.command
                );
            }
            matches!(crate::read_input(false).await?.trim(), "y" | "Y" | "yes")
        };
        if !allowed {
            bail!("Bash denied; command not run");
        }
    }
    let cwd = env::current_dir()?;
    // A local policy hook must inspect the exact command it is asked to allow.
    let hook_command = &args.command;
    let payload = json!({"event":"pre_bash","session":session.info.id,"cwd":cwd,"command":hook_command,"timeout_s":timeout});
    for hook in &cfg.hooks.pre_bash {
        if let Err(err) = hook.run(&payload).await {
            let why = model.redact(crate::style::single(&err.to_string()));
            return Ok(format!(
                "pre_bash rejected or failed; command not run · {why}"
            ));
        }
    }
    crate::tui::start_tool();
    let dir = session.transcript.dir.clone();
    let started = Instant::now();
    let command = run_command(&args.command, Some(&dir), timeout, cfg.key.as_deref());
    let (output, exit_code) = ui
        .activity("Running Bash")
        .wait(crate::model::cache::Cache::during(
            cache, model, session, command,
        ))
        .await
        .unwrap_or_else(|e| {
            (
                format!("bash: {e}; check for partial effects before retrying"),
                None,
            )
        });
    crate::extensions::notify(
        &cfg.hooks.post_bash,
        json!({"event":"post_bash","session":session.info.id,"cwd":cwd,"command":hook_command,"status":output.lines().last(),"exit_code":exit_code,"duration_s":started.elapsed().as_secs_f64()}),
    )
    .await;
    Ok(output)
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
            Ok(Self(cmd.process_group(0).spawn()?))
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

pub async fn confirm(command: &str, timeout: u64, share: bool) -> Result<bool> {
    let msg = format!(
        "cwd: {:?} · {timeout}s\n$ {command:?}\nRun without sandbox{}? [y/N]",
        env::current_dir()?,
        if share {
            " and send output to the model"
        } else {
            " privately"
        }
    );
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

pub async fn execute(
    command: &str,
    dir: Option<&Path>,
    seconds: u64,
    key: Option<&str>,
) -> Result<String> {
    Ok(run_command(command, dir, seconds, key).await?.0)
}
async fn run_command(
    command: &str,
    dir: Option<&Path>,
    seconds: u64,
    key: Option<&str>,
) -> Result<(String, Option<i32>)> {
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
            .args(["--noprofile", "--norc", "-c", command])
            .env_clear()
            .envs(env::vars_os().filter(|(k, _)| {
                matches!(
                    k.to_str(),
                    Some("HOME" | "PATH" | "LANG" | "USER" | "TMPDIR" | "LC_ALL" | "SHELL" | "TZ")
                )
            }))
            .envs(dir.map(|p| ("NOVI_SESSION", p)))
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
            if crate::tui::active()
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
                crate::tui::live_tool(&preview, replace_last, withheld);
            }
        }
        group.0.wait().await
    };
    let result = tokio::time::timeout(Duration::from_secs(seconds), capture).await;
    drop(group);
    let (tail, exit_code) = match result {
        Ok(status) => {
            let status = status?;
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| status.to_string());
            (
                format!("[exit {code}, {:.1}s]", start.elapsed().as_secs_f64()),
                status.code(),
            )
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
    Ok((text, exit_code))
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

    #[tokio::test]
    async fn cancelling_during_fork_stops_the_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut command = Command::new("/bin/bash");
        command
            .env_clear()
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .args(["-c", "echo $$ > pid; /bin/sleep 10; exit 0"])
            .process_group(0)
            .kill_on_drop(true);
        let group = ProcessGroup(command.spawn().unwrap());
        let pid = Pid::from_raw(group.0.id().unwrap() as i32);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pid_file.exists() {
            assert!(Instant::now() < deadline);
            tokio::task::yield_now().await;
        }
        drop(group);
        assert_eq!(killpg(pid, None), Err(nix::errno::Errno::ESRCH));
    }
}
