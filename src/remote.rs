//! One OpenSSH channel per operation. Only the CLI chooses the destination;
//! neither tool arguments nor file contents are interpolated into an SSH command.
use crate::{bash, session::Info};
use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    env,
    io::{self, BufRead, Read},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Parser)]
#[command(name = "ssh", disable_help_flag = true)]
#[serde(deny_unknown_fields)]
pub struct Target {
    host: String,
    #[arg(short = 'p')]
    port: Option<u16>,
    #[arg(short = 'i')]
    identity: Option<String>,
    #[arg(short = 'J')]
    jump: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub target: Target,
    pub cwd: String,
    pub active: bool,
    #[serde(default)]
    pub portable: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Probe {
    Native(String),
    Portable { cwd: String },
}

impl Info {
    pub fn ssh(&self) -> Option<&Workspace> {
        self.remote.as_ref().filter(|w| w.active)
    }
}

impl Target {
    pub fn parse_ssh(args: &str) -> Result<Self> {
        let words = shlex::split(args).context("invalid SSH quoting")?;
        Self::try_parse_from(std::iter::once("ssh".to_owned()).chain(words)).map_err(Into::into)
    }

    fn command(&self) -> Result<Command> {
        let valid = |s: &str| {
            let host = if let Some((user, host)) = s.split_once('@') {
                if user.is_empty()
                    || user.starts_with('-')
                    || !user
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                {
                    return false;
                }
                host
            } else {
                s
            };
            !host.is_empty()
                && !host.starts_with('-')
                && host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-:[]".contains(&c))
        };
        ensure!(
            valid(&self.host),
            "invalid SSH host; use [user@]host or an SSH alias"
        );
        let mut cmd = Command::new("ssh");
        cmd.env_clear()
            .envs(env::vars_os().filter(|(k, _)| {
                matches!(
                    k.to_str(),
                    Some("HOME" | "PATH" | "USER" | "LANG" | "SSH_AUTH_SOCK")
                )
            }))
            .args([
                "-T",
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-oConnectTimeout=10",
                "-oForwardAgent=no",
                "-oClearAllForwardings=yes",
                "-oPermitLocalCommand=no",
            ]);
        if let Some(port) = self.port {
            ensure!(port != 0, "invalid SSH port");
            cmd.arg("-p").arg(port.to_string());
        }
        if let Some(key) = &self.identity {
            ensure!(
                (key.starts_with("~/") || Path::new(key).is_absolute())
                    && !key.chars().any(char::is_control),
                "use an absolute SSH key path or ~/..."
            );
            cmd.args(["-oIdentitiesOnly=yes", "-i", key]);
        }
        if let Some(jump) = &self.jump {
            ensure!(jump.split(',').all(valid), "invalid SSH jump host");
            cmd.args(["-J", jump]);
        }
        cmd.args(["--", &self.host]);
        Ok(cmd)
    }

    pub async fn connect(self, cwd: &str) -> Result<Workspace> {
        crate::tui::phase("Connecting over SSH");
        let probe = self
            .request(cwd, &Job::Probe, 15, false)
            .await
            .context("SSH probe failed")?;
        let (cwd, portable) = match probe {
            Probe::Native(path) => (path, false),
            Probe::Portable { cwd } => (cwd, true),
        };
        ensure!(
            cwd.starts_with('/') && !cwd.chars().any(char::is_control),
            "invalid remote directory"
        );
        Ok(Workspace {
            target: self,
            cwd,
            active: true,
            portable,
        })
    }

    async fn request<T: DeserializeOwned>(
        &self,
        cwd: &str,
        operation: &Job,
        seconds: u64,
        portable: bool,
    ) -> Result<T> {
        let mut input = serde_json::to_vec(&(cwd, operation))?;
        input.push(b'\n');
        ensure!(input.len() <= MAX_PACKET, "SSH request too large");
        let mut cmd = self.command()?;
        // Select once, before any tool runs. Never retry a failed operation on another backend.
        const NATIVE: &str = "exec novi ssh-worker --allow-tools";
        if portable || matches!(operation, Job::Probe) {
            let source = shlex::try_quote(include_str!("remote.py")).context("quote SSH helper")?;
            let python = format!("exec python3 -I -B -c {source}");
            if portable {
                cmd.arg(python);
            } else {
                cmd.arg(format!("if command -v novi >/dev/null; then {NATIVE}; elif command -v python3 >/dev/null; then {python}; else echo 'Remote host requires python3 or novi in PATH' >&2; exit 127; fi"));
            }
        } else {
            cmd.arg(NATIVE);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = bash::ProcessGroup::spawn(&mut cmd).context("start ssh")?;
        let mut stdin = child.0.stdin.take().context("SSH stdin")?;
        let stdout = child.0.stdout.take().context("SSH stdout")?;
        let stderr = child.0.stderr.take().context("SSH stderr")?;
        let exchange = async {
            let mut output = Vec::new();
            let mut errors = Vec::new();
            let (sent, _, _, status) = tokio::try_join!(
                async { Ok::<_, anyhow::Error>(stdin.write_all(&input).await) },
                bounded(stdout, &mut output, MAX_PACKET),
                bounded(stderr, &mut errors, 65536),
                async { Ok(child.0.wait().await?) }
            )?;
            if !status.success() {
                let reason = bash::redact_output(&String::from_utf8_lossy(&errors));
                anyhow::bail!("ssh {status}: {}", crate::style::single(&reason));
            }
            sent?;
            serde_json::from_slice(&output).context("invalid SSH worker response")
        };
        tokio::time::timeout(Duration::from_secs(seconds), exchange)
            .await
            .context("SSH timeout")?
    }
}

const MAX_PACKET: usize = 32_000_000;

async fn bounded(
    stream: impl tokio::io::AsyncRead + Unpin,
    data: &mut Vec<u8>,
    max: usize,
) -> Result<()> {
    stream.take(max as u64 + 1).read_to_end(data).await?;
    ensure!(data.len() <= max, "SSH response too large");
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub enum Job {
    Probe,
    Bash {
        command: String,
        seconds: u64,
    },
    Native {
        request: String,
        image_limit: usize,
        versions: crate::agent::tools::Versions,
    },
}

// This process serves exactly one channel. Never load local account/session settings.
pub async fn worker() -> Result<()> {
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_PACKET as u64)
        .read_until(b'\n', &mut input)?;
    ensure!(input.last() == Some(&b'\n'), "incomplete SSH request");
    let (cwd, job): (String, Job) = serde_json::from_slice(&input)?;
    let path = match cwd.as_str() {
        "~" => crate::platform::home()?,
        s if s.starts_with("~/") => crate::platform::home()?.join(&s[2..]),
        s => PathBuf::from(s),
    };
    env::set_current_dir(&path).with_context(|| format!("open remote directory {path:?}"))?;
    let actual = env::current_dir()?.canonicalize()?;
    if matches!(job, Job::Probe) {
        return Ok(serde_json::to_writer(io::stdout(), &actual)?);
    }
    ensure!(
        actual == path && path.is_absolute(),
        "remote directory changed; reconnect"
    );
    // EOF cancels a pending native operation or drops the Bash process group.
    let execute = async {
        match job {
            Job::Probe => unreachable!(),
            Job::Bash { command, seconds } => {
                ensure!((1..=86400).contains(&seconds), "invalid timeout");
                let result = bash::run_command(&command, None, seconds, None, None).await;
                reply(result)
            }
            Job::Native {
                request,
                image_limit,
                versions,
            } => {
                let result = crate::agent::tools::worker(&request, image_limit, versions).await;
                reply(result)
            }
        }
    };
    tokio::select! {
        _ = crate::read_input(false) => anyhow::bail!("SSH channel closed"),
        result = execute => result,
    }
}

fn reply<T: Serialize>(result: Result<T>) -> Result<()> {
    serde_json::to_writer(io::stdout(), &result.map_err(|e| format!("{e:#}")))?;
    Ok(())
}

impl Workspace {
    pub fn label(&self) -> String {
        let port = self
            .target
            .port
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        format!("SSH {}{port}:{}", self.target.host, self.cwd)
    }

    pub async fn cd(&self, path: &str) -> Result<Self> {
        let path = if path.starts_with('/') || path == "~" || path.starts_with("~/") {
            path.to_owned()
        } else {
            format!("{}/{path}", self.cwd)
        };
        self.target.clone().connect(&path).await
    }

    pub async fn run<T: DeserializeOwned>(&self, operation: Job, seconds: u64) -> Result<T> {
        ensure!(self.active, "SSH disconnected");
        let result: Result<T, String> = self
            .target
            .request(&self.cwd, &operation, seconds + 15, self.portable)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "{}: {e:#}; outcome unknown, check before retrying",
                    self.label()
                )
            })?;
        result.map_err(anyhow::Error::msg)
    }
}
