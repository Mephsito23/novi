//! Configured and session-scoped MCP services. Only an explicit call can invoke a tool.
#[cfg(unix)]
pub mod acp;
#[cfg(unix)]
mod persistent;
mod transport;
use crate::style::single;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    env,
    time::Duration,
};
use transport::Client;

const LIMIT: usize = 4_000_000;
type Pairs = BTreeMap<String, String>;
pub type Servers = BTreeMap<String, Server>;
#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Server {
    #[cfg(unix)]
    #[serde(skip)]
    Session(std::path::PathBuf),
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: Pairs,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<std::path::PathBuf>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        persistent: bool,
    },
    Http {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: Pairs,
    },
}
impl Server {
    pub fn description(&self) -> Result<String> {
        Ok(match self {
            #[cfg(unix)]
            Self::Session(_) => "ACP session server".to_owned(),
            Self::Stdio {
                command,
                persistent,
                ..
            } => format!(
                "stdio · {}{}",
                single(command),
                if *persistent { " · persistent" } else { "" }
            ),
            Self::Http { url, .. } => {
                format!("HTTP · {}", address(url)?.origin().ascii_serialization())
            }
        })
    }
    fn validate(&self, literal: bool) -> Result<()> {
        match self {
            #[cfg(unix)]
            Self::Session(_) => {}
            Self::Stdio {
                command, args, env, ..
            } => {
                ensure!(
                    !command.trim().is_empty()
                        && !command.contains('\0')
                        && !args.iter().any(|s| s.contains('\0')),
                    "invalid MCP command"
                );
                for (name, value) in env {
                    ensure!(
                        identifier(name) && !value.contains('\0'),
                        "invalid MCP environment entry"
                    );
                    if !literal {
                        expand(value, None)?;
                    }
                }
            }
            Self::Http { url, headers } => {
                address(url)?;
                for (k, v) in headers {
                    transport::header_name(k)?;
                    reqwest::header::HeaderValue::from_str(v)?;
                    if !literal {
                        expand(v, None)?;
                    }
                }
            }
        }
        Ok(())
    }
}
fn address(raw: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw).context("invalid MCP URL")?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    ensure!(
        (url.scheme() == "https" || local && url.scheme() == "http")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "MCP requires HTTPS or loopback HTTP without credentials, query or fragment"
    );
    Ok(url)
}
fn valid_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}
fn identifier(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
// Validate templates without requiring credentials at registration time.
fn expand(value: &str, mut secrets: Option<&mut Vec<String>>) -> Result<String> {
    let mut rest = value;
    let mut out = String::new();
    while let Some((prefix, tail)) = rest.split_once("${") {
        let (name, next) = tail.split_once('}').context("unfinished MCP variable")?;
        // Magpie writes Cursor-style ${env:NAME} references.
        let name = name.strip_prefix("env:").unwrap_or(name);
        ensure!(identifier(name), "invalid MCP variable");
        out += prefix;
        if let Some(list) = &mut secrets {
            let secret = env::var(name)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .with_context(|| format!("set {name} for MCP"))?;
            out += &secret;
            list.push(secret);
        }
        rest = next;
    }
    out += rest;
    Ok(out)
}
fn pairs(entries: &[String]) -> Result<Pairs> {
    let mut pairs = Pairs::new();
    for entry in entries {
        let (k, v) = entry.split_once('=').context("expected NAME=VALUE")?;
        ensure!(
            pairs.insert(k.to_owned(), v.to_owned()).is_none(),
            "duplicate MCP setting"
        );
    }
    Ok(pairs)
}
#[derive(clap::Args)]
pub struct Mcp {
    #[command(subcommand)]
    action: Option<Action>,
}
#[derive(clap::Subcommand)]
enum Action {
    /// List configured names without starting any servers
    List,
    /// Register a stdio command after -- or an HTTP endpoint
    Add {
        server: String,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        header: Vec<String>,
        #[arg(long)]
        env: Vec<String>,
        #[arg(long)]
        persistent: bool,
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Stop the persistent stdio server for this directory
    #[cfg(unix)]
    Stop { server: String },
    #[cfg(unix)]
    #[command(name = "_serve", hide = true)]
    Serve { server: String },
    /// Remove a server from user configuration
    Remove { server: String },
    /// Initialize and list tools without calling them
    Check {
        server: Option<String>,
        #[arg(long, default_value = "120")]
        timeout: f64,
    },
    /// List all tools or inspect one schema
    Tools {
        server: String,
        tool: Option<String>,
        #[arg(long, default_value = "120")]
        timeout: f64,
        #[arg(long)]
        json: bool,
    },
    /// Invoke once with JSON arguments, or - to read stdin
    Call {
        server: String,
        tool: String,
        #[arg(default_value = "{}")]
        arguments: String,
        #[arg(long, default_value = "120")]
        timeout: f64,
        #[arg(long, conflicts_with = "json")]
        text: bool,
        #[arg(long)]
        json: bool,
    },
}
fn duration(seconds: f64) -> Result<Duration> {
    let d = Duration::try_from_secs_f64(seconds).context("invalid MCP timeout")?;
    ensure!(
        !d.is_zero() && std::time::Instant::now().checked_add(d).is_some(),
        "MCP timeout must be positive and finite"
    );
    Ok(d)
}
fn visible_servers() -> Result<Servers> {
    #[cfg(unix)]
    {
        acp::visible_servers()
    }
    #[cfg(windows)]
    {
        crate::config::servers()
    }
}
pub fn list() -> Result<Value> {
    Ok(json!(visible_servers()?.keys().collect::<Vec<_>>()))
}
impl Mcp {
    pub async fn run(self) -> Result<()> {
        let result = match self.action.unwrap_or(Action::List) {
            Action::List => list()?,
            Action::Add {
                server,
                url,
                env,
                header,
                command,
                persistent,
            } => {
                ensure!(valid_name(&server), "invalid MCP server name");
                let spec = match (url, command.split_first()) {
                    (Some(url), None) if env.is_empty() && !persistent => Server::Http {
                        url,
                        headers: pairs(&header)?,
                    },
                    (None, Some((program, args))) if header.is_empty() => Server::Stdio {
                        command: program.clone(),
                        args: args.to_vec(),
                        env: pairs(&env)?,
                        persistent,
                        cwd: None,
                    },
                    _ => bail!(
                        "use --url URL [--header NAME=VALUE] or [--env NAME=VALUE] [--persistent] -- COMMAND [ARGS...]"
                    ),
                };
                spec.validate(false)?;
                crate::config::edit_settings(|cfg| {
                    ensure!(
                        cfg["mcpServers"].get(&server).is_none(),
                        "MCP server managed by Magpie"
                    );
                    ensure!(
                        cfg["mcp_servers"].get(&server).is_none(),
                        "MCP server already exists · remove it first"
                    );
                    cfg["mcp_servers"][&server] = serde_json::to_value(spec)?;
                    Ok(())
                })?;
                json!({"added":server})
            }
            #[cfg(unix)]
            Action::Serve { server } => return persistent::serve(&server).await,
            #[cfg(unix)]
            Action::Stop { server } => {
                let servers = crate::config::servers()?;
                let spec = servers.get(&server).context("unknown MCP server")?;
                ensure!(
                    matches!(
                        spec,
                        Server::Stdio {
                            persistent: true,
                            ..
                        }
                    ),
                    "not a persistent stdio server"
                );
                persistent::stop(&server, spec).await?;
                json!({"stopped":server})
            }
            Action::Remove { server } => {
                // Only stop the exact configuration removed by the checked write.
                let mut removed = None;
                crate::config::edit_settings(|cfg| {
                    removed = cfg["mcp_servers"]
                        .as_object_mut()
                        .and_then(|m| m.remove(&server));
                    if removed.is_none() && cfg["mcpServers"].get(&server).is_some() {
                        bail!("MCP server managed by Magpie; unassign it in the library");
                    }
                    ensure!(removed.is_some(), "unknown MCP server");
                    Ok(())
                })?;
                #[cfg(unix)]
                if let Some(
                    spec @ Server::Stdio {
                        persistent: true, ..
                    },
                ) = removed.map(serde_json::from_value).transpose()?
                    && let Err(e) = persistent::stop(&server, &spec).await
                {
                    eprintln!("novi: MCP stop: {}", single(&e.to_string()));
                }
                json!({"removed":server})
            }
            Action::Check { server, timeout } => {
                let wait = duration(timeout)?;
                let servers = visible_servers()?;
                let names = server
                    .map(|name| vec![name])
                    .unwrap_or_else(|| servers.keys().cloned().collect());
                ensure!(!names.is_empty(), "no MCP servers configured");
                let mut reports = Vec::new();
                let mut failures = 0;
                for name in names {
                    let spec = servers.get(&name).context("unknown MCP server")?;
                    match run_server(&name, spec, None, wait).await {
                        Ok(data) => {
                            let connection = spec.description()?;
                            let count = data["tools"].as_array().map_or(0, Vec::len);
                            reports
                                .push(json!({"server":name,"connection":connection,"tools":count}));
                        }
                        Err(e) => {
                            failures += 1;
                            eprintln!("{}: {}", single(&name), single(&format!("{e:#}")));
                        }
                    }
                }
                if !reports.is_empty() {
                    println!("{}", serde_json::to_string_pretty(&reports)?);
                }
                ensure!(failures == 0, "{failures} MCP check(s) failed");
                return Ok(());
            }
            Action::Tools {
                server,
                tool,
                timeout,
                json,
            } => {
                let mut data = tools(&server, tool.as_deref(), duration(timeout)?).await?;
                if json && tool.is_none() {
                    data["tools"].take()
                } else {
                    data
                }
            }
            Action::Call {
                server,
                tool,
                arguments,
                timeout,
                text,
                json,
            } => {
                let raw = if arguments == "-" {
                    crate::read_input(true).await?
                } else {
                    arguments
                };
                ensure!(raw.len() <= LIMIT, "MCP arguments exceed 4 MB");
                let args: Value = serde_json::from_str(&raw).context("invalid MCP arguments")?;
                ensure!(args.is_object(), "arguments must be a JSON object");
                let mut data = request(&server, Some((&tool, args)), duration(timeout)?).await?;
                if data["isError"] == true {
                    bail!("MCP tool returned an error: {}", detail(&data));
                }
                if !json {
                    save_media(&mut data)?;
                }
                if text {
                    println!("{}", crate::style::clean(&result_text(&data)));
                    return Ok(());
                }
                data
            }
        };
        println!("{}", serde_json::to_string_pretty(&result)?);
        Ok(())
    }
}
fn result_text(data: &Value) -> String {
    let mut lines = vec![];
    for part in data["content"].as_array().into_iter().flatten() {
        lines.push(match part["type"].as_str() {
            Some("text") => part["text"].as_str().unwrap_or_default().to_string(),
            Some("resource") => part["resource"]["text"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| format!("[resource {}]", part["resource"]["uri"])),
            Some("resource_link") => format!("[resource {}]", part["uri"]),
            Some("image" | "audio") => format!(
                "[{} · {}]",
                part["type"].as_str().unwrap_or_default(),
                part["path"].as_str().unwrap_or("binary content")
            ),
            _ => part.to_string(),
        });
    }
    if lines.is_empty() {
        return data.get("structuredContent").unwrap_or(data).to_string();
    }
    lines.join("\n")
}
fn detail(v: &Value) -> String {
    let s = v
        .as_str()
        .or_else(|| v["message"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| result_text(v));
    single(&crate::bash::redact_output(&crate::style::clean(&s)))
        .chars()
        .take(1000)
        .collect()
}
fn save_media(data: &mut Value) -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::io::Write;
    for part in data["content"].as_array_mut().into_iter().flatten() {
        let Some(kind @ ("image" | "audio")) = part["type"].as_str() else {
            continue;
        };
        let Some(encoded) = part["data"].as_str() else {
            continue;
        };
        let bytes = STANDARD
            .decode(encoded)
            .context("invalid MCP media data · tool already responded")?;
        let ext = match part["mimeType"].as_str() {
            Some("image/png") => "png",
            Some("image/jpeg") => "jpg",
            Some("image/webp") => "webp",
            Some("image/gif") => "gif",
            Some("audio/wav") => "wav",
            Some("audio/mpeg") => "mp3",
            Some("audio/ogg") => "ogg",
            _ => "bin",
        };
        let dir = crate::session::directory(crate::session::home()?.join("mcp-media"))?;
        let mut file = tempfile::Builder::new()
            .prefix(&format!("{kind}-"))
            .suffix(&format!(".{ext}"))
            .tempfile_in(dir)?;
        file.write_all(&bytes)?;
        let (_, path) = file.keep()?;
        part.as_object_mut()
            .context("invalid MCP part")?
            .remove("data");
        part["path"] = json!(path);
    }
    Ok(())
}
pub async fn tools(name: &str, tool: Option<&str>, wait: Duration) -> Result<Value> {
    let mut data = request(name, None, wait).await?;
    if let Some(tool) = tool {
        let rows = data["tools"].as_array_mut().context("missing MCP tools")?;
        if let Some(row) = rows.iter_mut().find(|r| r["name"] == tool) {
            return Ok(row.take());
        }
        let available = rows
            .iter()
            .filter_map(|r| r["name"].as_str())
            .take(30)
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "unknown MCP tool {} · available: {}",
            single(tool),
            single(&available)
        );
    }
    Ok(data)
}
async fn request(name: &str, call: Option<(&str, Value)>, wait: Duration) -> Result<Value> {
    let servers = visible_servers()?;
    let server = servers.get(name).context("unknown MCP server")?;
    run_server(name, server, call, wait).await
}
async fn run_server(
    _name: &str,
    server: &Server,
    call: Option<(&str, Value)>,
    wait: Duration,
) -> Result<Value> {
    server.validate(false)?;
    tokio::time::timeout(wait, async {
        #[cfg(unix)]
        if let Server::Session(path) = server {
            return acp::request(path, _name, call, wait).await;
        }
        #[cfg(unix)]
        if matches!(
            server,
            Server::Stdio {
                persistent: true,
                ..
            }
        ) {
            return persistent::request(_name, server, call, wait).await;
        }
        let mut client = Client::open(server).await?;
        client.run(call).await
    })
    .await
    .context("MCP timeout; check effects before retrying")?
}
