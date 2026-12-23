//! Only programs and HTTP endpoints explicitly configured in the user's ~/.novi/config.json.
pub mod mcp;
use crate::bash::ProcessGroup;
use anyhow::{Context, Result, bail, ensure};
pub use mcp::{Mcp, Servers};
use serde::Deserialize;
use serde_json::Value;
use std::{env, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

#[derive(Deserialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum Script {
    Text(String),
    Spec {
        command: String,
        timeout_s: Option<u64>,
        refresh_s: Option<f64>,
    },
}
#[derive(Default, Deserialize, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct Hooks {
    #[serde(deserialize_with = "scripts")]
    pub on_session_start: Vec<Script>,
    #[serde(deserialize_with = "scripts")]
    pub pre_bash: Vec<Script>,
    #[serde(deserialize_with = "scripts")]
    pub post_bash: Vec<Script>,
    #[serde(deserialize_with = "scripts")]
    pub post_turn: Vec<Script>,
}
fn scripts<'de, D: serde::Deserializer<'de>>(
    source: D,
) -> std::result::Result<Vec<Script>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entries {
        One(Script),
        Many(Vec<Script>),
    }
    Ok(match Entries::deserialize(source)? {
        Entries::One(s) => vec![s],
        Entries::Many(s) => s,
    })
}
fn program(name: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(name);
    cmd.env_clear()
        .envs(env::vars_os().filter(|(k, _)| {
            matches!(
                k.to_str(),
                Some("PATH" | "HOME" | "LANG" | "TMPDIR" | "USER")
            )
        }))
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}
impl Script {
    pub fn refresh(&self) -> Duration {
        let seconds = match self {
            Self::Spec {
                refresh_s: Some(n), ..
            } => n.clamp(1., 86400.),
            _ => 5.,
        };
        Duration::from_secs_f64(seconds)
    }
    pub async fn run(&self, payload: &Value) -> Result<String> {
        let (line, seconds) = match self {
            Self::Text(s) => (s, 5),
            Self::Spec {
                command, timeout_s, ..
            } => (command, timeout_s.unwrap_or(5)),
        };
        ensure!(
            !line.trim().is_empty() && (1..=120).contains(&seconds),
            "invalid hook or timeout"
        );
        timeout(Duration::from_secs(seconds), async {
            let mut cmd = program(crate::platform::bash());
            // Lifecycle hooks only: neither status lines nor MCP servers need pane access.
            if payload.get("event").is_some() && env::var("HERDR_ENV").as_deref() == Ok("1") {
                for key in [
                    "HERDR_ENV",
                    "HERDR_PANE_ID",
                    "HERDR_BIN_PATH",
                    "HERDR_SOCKET_PATH",
                    "HERDR_SESSION",
                ] {
                    if let Some(value) = env::var_os(key) {
                        cmd.env(key, value);
                    }
                }
            }
            let mut group = ProcessGroup::spawn(cmd.stderr(Stdio::piped()).args([
                "--noprofile",
                "--norc",
                "-c",
                line,
            ]))?;
            let mut input = group.0.stdin.take().context("hook stdin")?;
            let mut output = group.0.stdout.take().context("hook stdout")?.take(65537);
            let mut stderr = group.0.stderr.take().context("hook stderr")?.take(65537);
            let mut data = serde_json::to_vec(payload)?;
            data.push(b'\n');
            let mut bytes = vec![];
            let mut errors = vec![];
            let send = async move { input.write_all(&data).await };
            let (sent, read, err_read) = tokio::join!(
                send,
                output.read_to_end(&mut bytes),
                stderr.read_to_end(&mut errors)
            );
            ensure!(
                read? <= 65536 && err_read? <= 65536,
                "hook output limit exceeded"
            );
            let status = group.0.wait().await?;
            let raw = String::from_utf8_lossy(&bytes);
            if !status.success() {
                // Only a blocking hook publishes its diagnostic to the model.
                ensure!(payload["event"] == "pre_bash", "hook {status}");
                let err = String::from_utf8_lossy(&errors);
                let reason = if err.trim().is_empty() {
                    raw.trim()
                } else {
                    err.trim()
                };
                let reason = crate::bash::redact_output(&crate::style::clean(reason));
                let reason: String = crate::style::single(&reason).chars().take(1000).collect();
                bail!("hook {status} · {reason}");
            }
            if payload["event"] == "pre_bash" {
                sent.context("hook input failed")?;
            }
            let raw = raw.lines().next().unwrap_or_default();
            let visible = crate::style::clean(raw);
            let safe = crate::bash::redact_output(&visible);
            Ok(if safe == visible {
                crate::style::status_sgr(raw)
            } else {
                crate::style::single(&safe)
            })
        })
        .await
        .context("hook timeout")?
    }
}
pub async fn notify(hooks: &[Script], payload: Value) {
    for hook in hooks {
        if let Err(e) = hook.run(&payload).await {
            crate::tui::line!("novi: hook: {e}");
        }
    }
}
