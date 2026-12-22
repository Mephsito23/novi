use anyhow::{Result, bail, ensure};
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
use tokio::{io::AsyncReadExt, net::unix::pipe, process::Command};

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

pub async fn invoke(call: &Value, dir: &Path, yes: bool, terminal: bool) -> Result<String> {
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
    if let Some(description) = args.description {
        eprintln!("bash: {description:?}");
    }
    if !yes {
        ensure!(
            terminal,
            "Bash requires terminal confirmation or --yes; nothing was run"
        );
        eprint!(
            "cwd: {:?}\ncommand: {:?}\nRun without sandbox and send output to the model? [y/N] ",
            env::current_dir()?,
            args.command
        );
        if !matches!(crate::read_input(false).await?.trim(), "y" | "Y" | "yes") {
            bail!("Bash denied; command not run");
        }
    }
    Ok(execute(&args.command, dir, timeout)
        .await
        .unwrap_or_else(|e| format!("bash: {e}; check for partial effects before retrying")))
}

// Ctrl-C drops the task future; kill the whole group, not just the shell.
struct ProcessGroup(tokio::process::Child);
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

async fn execute(command: &str, dir: &Path, seconds: u64) -> Result<String> {
    let start = Instant::now();
    let (write, mut read) = pipe::pipe()?;
    let fd = write.into_blocking_fd()?;
    let child = Command::new("/bin/bash")
        .args(["--noprofile", "--norc", "-c", command])
        .env_clear()
        .envs(env::vars_os().filter(|(k, _)| {
            matches!(
                k.to_str(),
                Some("HOME" | "PATH" | "LANG" | "USER" | "TMPDIR" | "LC_ALL" | "SHELL" | "TZ")
            )
        }))
        .env("NOVI_SESSION", dir)
        .stdin(Stdio::null())
        .stdout(fd.try_clone()?)
        .stderr(fd)
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let mut group = ProcessGroup(child);
    let mut output = Vec::new();
    let mut truncated = false;
    let capture = async {
        let mut buf = [0; 8192];
        loop {
            let n = read.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            let keep = n.min(OUTPUT_LIMIT - output.len());
            output.extend_from_slice(&buf[..keep]);
            truncated |= n != keep;
        }
        group.0.wait().await
    };
    let result = tokio::time::timeout(Duration::from_secs(seconds), capture).await;
    drop(group);
    let tail = match result {
        Ok(status) => {
            let status = status?;
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| status.to_string());
            format!("[exit {code}, {:.1}s]", start.elapsed().as_secs_f64())
        }
        Err(_) => {
            format!("[killed after {seconds}s timeout; effects unknown]")
        }
    };
    let mut text = redact_output(&String::from_utf8_lossy(&output));
    if truncated {
        text.push_str("\n[output truncated at 40000 bytes]");
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&tail);
    Ok(text)
}

// Best effort for accidental disclosure in command output, not a shell sandbox.
fn redact_output(output: &str) -> String {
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

#[cfg(test)]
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
