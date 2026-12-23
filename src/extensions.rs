//! Only programs explicitly configured in the user's ~/.novi/config.json.
use crate::bash::ProcessGroup;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

#[derive(Deserialize, Clone)]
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
    pub on_session_start: Vec<Script>,
    pub pre_bash: Vec<Script>,
    pub post_bash: Vec<Script>,
    pub post_turn: Vec<Script>,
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
            let mut group = ProcessGroup::spawn(program(crate::platform::bash()).args([
                "--noprofile",
                "--norc",
                "-c",
                line,
            ]))?;
            let mut input = group.0.stdin.take().context("hook stdin")?;
            let mut output = group.0.stdout.take().context("hook stdout")?.take(65537);
            let data = serde_json::to_vec(payload)?;
            let mut bytes = vec![];
            let send = async move { input.write_all(&data).await };
            let (_, read) = tokio::join!(send, output.read_to_end(&mut bytes));
            ensure!(read? <= 65536, "hook output limit exceeded");
            ensure!(group.0.wait().await?.success(), "hook rejected or failed");
            let raw = String::from_utf8_lossy(&bytes);
            let visible = crate::style::clean(&raw);
            let safe = crate::bash::redact_output(&visible);
            Ok(if safe == visible {
                crate::style::status_sgr(&raw)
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    command: String,
    #[serde(default)]
    args: Vec<String>,
}
#[derive(clap::Subcommand)]
pub enum Mcp {
    List,
    Tools {
        server: String,
        tool: Option<String>,
    },
    Call {
        server: String,
        tool: String,
        #[arg(default_value = "{}")]
        arguments: String,
    },
}
impl Mcp {
    pub async fn run(&self) -> Result<Value> {
        let servers = crate::config::servers()?;
        let (name, method, params) = match self {
            Self::List => return Ok(json!(servers.keys().collect::<Vec<_>>())),
            Self::Tools { server, .. } => (server, "tools/list", json!({})),
            Self::Call {
                server,
                tool,
                arguments,
            } => {
                let args: Value = serde_json::from_str(arguments)?;
                ensure!(args.is_object(), "arguments must be a JSON object");
                (server, "tools/call", json!({"name":tool,"arguments":args}))
            }
        };
        let server = servers.get(name).context("unknown MCP server")?;
        let value = timeout(Duration::from_secs(120), server.request(method, params))
            .await
            .context("MCP timeout; check effects before retrying")??;
        ensure!(value["isError"] != true, "MCP tool returned an error");
        if let Self::Tools {
            tool: Some(name), ..
        } = self
        {
            return value["tools"]
                .as_array()
                .and_then(|a| a.iter().find(|t| t["name"] == *name))
                .cloned()
                .context("unknown MCP tool");
        }
        Ok(value)
    }
}
impl Server {
    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let mut group = ProcessGroup::spawn(program(&self.command).args(&self.args))?;
        let mut input = group.0.stdin.take().context("MCP stdin")?;
        let mut output =
            BufReader::new(group.0.stdout.take().context("MCP stdout")?.take(4_000_000));
        let init = json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"novi","version":env!("CARGO_PKG_VERSION")}});
        for (id, method, params) in [(1, "initialize", init), (2, method, params)] {
            let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
            input.write_all(format!("{msg}\n").as_bytes()).await?;
            loop {
                let mut line = String::new();
                ensure!(
                    output.read_line(&mut line).await? > 0,
                    "MCP disconnected or output limit exceeded"
                );
                let msg: Value = serde_json::from_str(&line)?;
                ensure!(msg["jsonrpc"] == "2.0", "invalid JSON-RPC message");
                if msg["method"].is_string() {
                    if !msg["id"].is_null() {
                        let reply = json!({"jsonrpc":"2.0","id":msg["id"],"error":{"code":-32601,"message":"unsupported"}});
                        input.write_all(format!("{reply}\n").as_bytes()).await?;
                    }
                    continue;
                }
                ensure!(msg["id"] == id, "unexpected MCP response id");
                ensure!(
                    msg["error"].is_null() && msg["result"].is_object(),
                    "MCP {method} failed"
                );
                if id == 2 {
                    return Ok(msg["result"].clone());
                }
                input
                    .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
                    .await?;
                break;
            }
        }
        bail!("missing MCP response")
    }
}
pub type Servers = BTreeMap<String, Server>;
