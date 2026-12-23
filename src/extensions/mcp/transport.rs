use super::*;
use crate::{bash::ProcessGroup, extensions::program};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStderr, ChildStdin, ChildStdout},
};

pub(super) fn header_name(key: &str) -> Result<HeaderName> {
    let name = HeaderName::from_bytes(key.as_bytes())?;
    ensure!(
        !matches!(
            name.as_str(),
            "host"
                | "connection"
                | "transfer-encoding"
                | "content-length"
                | "content-type"
                | "accept"
                | "mcp-session-id"
                | "mcp-protocol-version"
        ),
        "reserved MCP header"
    );
    Ok(name)
}
struct Http {
    url: reqwest::Url,
    client: reqwest::Client,
    headers: HeaderMap,
}
struct Stdio {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    stderr: ChildStderr,
    line: Vec<u8>,
    _process: ProcessGroup,
}
enum Transport {
    Pipe(Box<Stdio>),
    Web(Http),
}
pub(super) struct Client {
    transport: Transport,
    id: u64,
    secrets: Vec<String>,
}

fn redact(text: &str, secrets: &[String]) -> String {
    let mut safe = text.to_owned();
    for key in secrets {
        if !key.is_empty() && safe.contains(key) {
            safe = safe
                .split("[redacted]")
                .map(|part| part.replace(key, "[redacted]"))
                .collect::<Vec<_>>()
                .join("[redacted]");
        }
    }
    safe
}
fn scrub(data: &mut Value, secrets: &[String]) {
    if secrets.is_empty() {
        return;
    }
    match data {
        Value::String(s) => *s = redact(s, secrets),
        Value::Array(a) => a.iter_mut().for_each(|v| scrub(v, secrets)),
        Value::Object(o) => {
            for (k, mut v) in std::mem::take(o) {
                scrub(&mut v, secrets);
                o.insert(redact(&k, secrets), v);
            }
        }
        _ => {}
    }
}
impl Client {
    pub(super) async fn open(server: &Server) -> Result<Self> {
        let mut secrets = vec![];
        let transport = match server {
            Server::Stdio {
                command,
                args,
                env,
                cwd,
                ..
            } => {
                let mut cmd = program(command);
                cmd.args(args).stderr(std::process::Stdio::piped());
                if let Some(dir) = cwd {
                    cmd.current_dir(dir);
                }
                for (name, raw) in env {
                    let value = expand(raw, Some(&mut secrets))?;
                    let key = name.to_ascii_uppercase();
                    if !value.is_empty()
                        && ["KEY", "SECRET", "TOKEN", "PASSWORD", "AUTH", "CREDENTIAL"]
                            .iter()
                            .any(|s| key.contains(s))
                    {
                        secrets.push(value.clone());
                    }
                    cmd.env(name, value);
                }
                let mut group =
                    ProcessGroup::spawn(&mut cmd).context("could not start MCP server")?;
                Transport::Pipe(Box::new(Stdio {
                    stderr: group.0.stderr.take().context("MCP stderr")?,
                    line: Vec::new(),
                    input: group.0.stdin.take().context("MCP stdin")?,
                    output: BufReader::new(group.0.stdout.take().context("MCP stdout")?),
                    _process: group,
                }))
            }
            Server::Http {
                url,
                headers: configured,
            } => {
                let client = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .build()?;
                let mut headers = HeaderMap::new();
                for (key, raw) in configured {
                    let expanded = expand(raw, Some(&mut secrets))?;
                    let mut value = HeaderValue::from_str(&expanded)?;
                    if let Some((_, token)) = expanded.split_once(' ')
                        && key.eq_ignore_ascii_case("authorization")
                    {
                        secrets.push(token.to_owned());
                    }
                    if !expanded.is_empty() {
                        secrets.push(expanded);
                    }
                    value.set_sensitive(true);
                    headers.insert(header_name(key)?, value);
                }
                headers.insert(
                    "accept",
                    HeaderValue::from_static("application/json, text/event-stream"),
                );
                Transport::Web(Http {
                    url: address(url)?,
                    client,
                    headers,
                })
            }
        };
        secrets.sort_unstable_by_key(|s| std::cmp::Reverse(s.len()));
        secrets.dedup();
        let mut client = Self {
            transport,
            id: 0,
            secrets,
        };
        let initialize = json!({
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"novi","version":env!("CARGO_PKG_VERSION")}
        });
        let hello = client.rpc("initialize", initialize).await?;
        let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        match &mut client.transport {
            Transport::Pipe(pipe) => pipe.send(&ready).await?,
            Transport::Web(http) => {
                let version = hello["protocolVersion"]
                    .as_str()
                    .context("missing MCP protocol version")?;
                ensure!(
                    matches!(version, "2025-06-18" | "2025-03-26" | "2025-11-25"),
                    "unsupported MCP protocol version"
                );
                http.headers
                    .insert("mcp-protocol-version", HeaderValue::from_str(version)?);
                http.post(&ready, &client.secrets).await?;
            }
        }
        Ok(client)
    }
    #[cfg(unix)]
    pub(super) async fn accept(
        &mut self,
        listener: &tokio::net::UnixListener,
    ) -> Result<tokio::net::UnixStream> {
        let Transport::Pipe(pipe) = &mut self.transport else {
            bail!("only stdio can be persistent")
        };
        let mut left = LIMIT;
        loop {
            tokio::select! {
                socket=listener.accept()=>return Ok(socket?.0),
                reply=Stdio::receive(&mut pipe.output,&mut pipe.line,&mut left)=>{
                    if let Some(msg)=reply? && let Some(response)=server_request(&msg)? {pipe.send(&response).await?;}
                }
            }
        }
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        let id = self.id;
        let req = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let mut reply = match &mut self.transport {
            Transport::Pipe(pipe) => pipe.request(&req, id, &self.secrets).await?,
            Transport::Web(http) => http.request(&req, id, &mut self.secrets).await?,
        };
        if !reply["error"].is_null() {
            scrub(&mut reply["error"], &self.secrets);
            bail!("MCP {method} failed: {}", detail(&reply["error"]));
        }
        ensure!(reply["result"].is_object(), "missing MCP {method} result");
        Ok(reply["result"].take())
    }
    pub(super) async fn run(&mut self, call: Option<(&str, Value)>) -> Result<Value> {
        let mut data = if let Some((name, args)) = call {
            self.rpc("tools/call", json!({"name":name,"arguments":args}))
                .await?
        } else {
            let mut tools = vec![];
            let mut params = json!({});
            let mut cursors = HashSet::new();
            let mut bytes = 0;
            loop {
                let mut page = self.rpc("tools/list", params).await?;
                bytes += serde_json::to_vec(&page)?.len();
                ensure!(bytes <= LIMIT, "MCP tool list exceeds 4 MB");
                let entries = page["tools"]
                    .as_array_mut()
                    .context("missing MCP tool list")?;
                ensure!(
                    entries
                        .iter()
                        .all(|t| t["name"].as_str().is_some_and(|s| !s.is_empty())),
                    "invalid MCP tool name"
                );
                tools.append(entries);
                let next = &page["nextCursor"];
                if next.is_null() || next == "" {
                    break;
                }
                let cursor = next.as_str().context("invalid MCP cursor")?;
                ensure!(cursors.insert(cursor.to_owned()), "repeated MCP cursor");
                ensure!(cursors.len() < 50, "MCP tool list exceeded 50 pages");
                params = json!({"cursor":cursor});
            }
            json!({"tools":tools})
        };
        scrub(&mut data, &self.secrets);
        Ok(data)
    }
}
// Keep server requests separate from replies even when their numeric IDs collide.
fn server_request(msg: &Value) -> Result<Option<Value>> {
    ensure!(msg["jsonrpc"] == "2.0", "invalid MCP JSON-RPC message");
    if let Some(method) = msg["method"].as_str()
        && !msg["id"].is_null()
    {
        let id = &msg["id"];
        ensure!(id.is_string() || id.is_number(), "invalid MCP request ID");
        return Ok(Some(if method == "ping" {
            json!({"jsonrpc":"2.0","id":id,"result":{}})
        } else {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unsupported"}})
        }));
    }
    Ok(None)
}
impl Stdio {
    async fn send(&mut self, msg: &Value) -> Result<()> {
        self.input
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .context("MCP server closed stdin")
    }
    // read_until keeps partial bytes if the idle read loses a race with accept().
    async fn receive(
        output: &mut BufReader<ChildStdout>,
        pending: &mut Vec<u8>,
        left: &mut usize,
    ) -> Result<Option<Value>> {
        let limit = (*left + 1).saturating_sub(pending.len());
        let n = output.take(limit as u64).read_until(b'\n', pending).await?;
        ensure!(n > 0, "MCP server disconnected before replying");
        *left = left
            .checked_sub(pending.len())
            .context("MCP output limit exceeded")?;
        let line = std::mem::take(pending);
        if line.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        Ok(Some(
            serde_json::from_slice(&line).context("invalid MCP response")?,
        ))
    }
    async fn request(&mut self, req: &Value, id: u64, secrets: &[String]) -> Result<Value> {
        self.send(req).await?;
        let mut left = LIMIT;
        let mut diagnostic = vec![];
        let mut err_open = true;
        let mut chunk = [0; 4096];
        loop {
            // Drain stderr concurrently so a noisy server cannot block stdout.
            let msg = tokio::select! {
                n=self.stderr.read(&mut chunk),if err_open=>{
                    let n=n?;err_open=n!=0;
                    diagnostic.extend_from_slice(&chunk[..n.min(65536-diagnostic.len())]);continue;
                },
                msg=Self::receive(&mut self.output,&mut self.line,&mut left)=>msg,
            };
            let msg = match msg {
                Ok(Some(msg)) => msg,
                Ok(None) => continue,
                Err(err) => {
                    let _ = tokio::time::timeout(
                        Duration::from_millis(100),
                        (&mut self.stderr)
                            .take((65536 - diagnostic.len()) as u64)
                            .read_to_end(&mut diagnostic),
                    )
                    .await;
                    let reason = detail(&Value::String(redact(
                        &String::from_utf8_lossy(&diagnostic),
                        secrets,
                    )));
                    if reason.trim().is_empty() {
                        return Err(err);
                    }
                    bail!("{err} · {reason}");
                }
            };
            if let Some(reply) = server_request(&msg)? {
                self.send(&reply).await?;
            } else if msg["method"].is_null() {
                ensure!(msg["id"] == id, "unexpected MCP response id");
                return Ok(msg);
            }
        }
    }
}
impl Http {
    async fn post(&self, msg: &Value, secrets: &[String]) -> Result<reqwest::Response> {
        let mut res = self
            .client
            .post(self.url.clone())
            .headers(self.headers.clone())
            .json(msg)
            .send()
            .await
            .map_err(|e| e.without_url())?;
        let status = res.status();
        if !status.is_success() {
            ensure!(
                !status.is_redirection(),
                "MCP HTTP {status} · redirects and retries disabled"
            );
            let bytes = res.chunk().await.ok().flatten().unwrap_or_default();
            let text = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| text.into_owned());
            bail!(
                "MCP HTTP {status} · {}",
                detail(&Value::String(redact(&message, secrets)))
            );
        }
        Ok(res)
    }
    async fn receive(&self, msg: Value, id: u64, secrets: &[String]) -> Result<Option<Value>> {
        if let Some(reply) = server_request(&msg)? {
            self.post(&reply, secrets).await?;
        }
        Ok((msg["method"].is_null() && msg["id"] == id).then_some(msg))
    }
    async fn request(&mut self, msg: &Value, id: u64, secrets: &mut Vec<String>) -> Result<Value> {
        let mut response = self.post(msg, secrets).await?;
        if id == 1
            && let Some(session) = response.headers().get("mcp-session-id")
        {
            let mut value = session.clone();
            value.set_sensitive(true);
            let key = value.to_str()?;
            ensure!(!key.is_empty(), "empty MCP session ID");
            secrets.push(key.into());
            self.headers.insert("mcp-session-id", value);
        }
        if response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.to_ascii_lowercase().starts_with("text/event-stream"))
        {
            return crate::model::stream::read_events(
                response,
                LIMIT,
                Duration::from_secs(300),
                async |_, event| self.receive(event, id, secrets).await,
            )
            .await?
            .context("MCP stream ended before the requested result");
        }
        let mut bytes = vec![];
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
            ensure!(
                bytes.len() + chunk.len() <= LIMIT,
                "MCP output limit exceeded"
            );
            bytes.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&bytes)?;
        let entries = match value {
            Value::Array(v) => v,
            v => vec![v],
        };
        let mut found = None;
        for entry in entries {
            if let Some(data) = self.receive(entry, id, secrets).await? {
                ensure!(found.is_none(), "duplicate MCP response");
                found = Some(data);
            }
        }
        found.context("missing MCP response with requested ID")
    }
}
