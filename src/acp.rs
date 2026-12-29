//! ACP v1 over newline-delimited JSON-RPC, rooted at the launch directory.
mod content;
mod wire;
#[cfg(unix)]
use crate::extensions::mcp::acp::Broker;
#[cfg(unix)]
pub use crate::extensions::mcp::acp::mcp_env;
#[cfg(windows)]
pub fn mcp_env() -> Option<(&'static str, String)> {
    None
}
use crate::{
    agent::Agent, cli::events, config::Config, project::Project, session::Session, style::Ui,
};
use anyhow::{Context, Result, bail, ensure};
use content::{CURRENT, Updates};
pub use content::{active, complete_text, event, take_summary, tool_output};
use futures_util::{StreamExt, future::LocalBoxFuture, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    io,
    path::Path,
};
use tokio::sync::oneshot;

#[derive(Debug)]
struct RpcError(i32, &'static str);
impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}
impl std::error::Error for RpcError {}
fn invalid(msg: &'static str) -> RpcError {
    RpcError(-32602, msg)
}
fn string<'a>(obj: &'a Value, key: &str) -> Result<&'a str> {
    obj[key]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .context(invalid("Missing or invalid string parameter"))
}
fn reply(id: &Value, result: Result<Value>) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(err) => {
            // Provider diagnostics and MCP settings may contain secrets.
            let error = err
                .downcast_ref::<RpcError>()
                .unwrap_or(&RpcError(-32603, "novi could not complete the request"));
            json!({"jsonrpc":"2.0","id":id,"error":{"code":error.0,"message":error.1}})
        }
    }
}
struct Conversation {
    agent: Agent,
    #[cfg(unix)]
    broker: Broker,
}
impl Conversation {
    async fn prompt(&mut self, blocks: Value, mut cancel: oneshot::Receiver<()>) -> Result<Value> {
        let agent = &mut self.agent;
        let (text, draft) = tokio::select! {
            biased;
            _ = &mut cancel => return Ok(json!({"stopReason":"cancelled"})),
            draft = content::prepare(blocks, agent.model.config.image_limit) =>
                draft.context(invalid("Invalid prompt content"))?,
        };
        let result = events::acp(async {
            let turn = agent.submit(&text, &draft);
            #[cfg(unix)]
            let turn = self.broker.during(turn);
            tokio::select! {
                biased;
                _ = cancel => None,
                result = wire::buffered(turn) => result.ok(),
            }
        })
        .await?;
        if result.is_none() {
            agent.finish_turn("interrupted").await?;
        }
        if !matches!(result, Some(Ok(()))) {
            use crate::agent::tools::Denied;
            let denial = match &result {
                Some(Err(err)) => err.downcast_ref::<Denied>(),
                _ => None,
            };
            agent.session.recover()?;
            wire::buffered(async { CURRENT.with(|out| out.interrupt(denial.is_some())) }).await??;
            if let Some(reason) = denial {
                bail!(RpcError(
                    -32000,
                    match reason {
                        Denied::Policy => "Tool not run: denied by policy",
                        Denied::Disabled(_) =>
                            "Tool execution disabled. Start novi acp --yes only for a trusted client and project",
                    }
                ))
            }
        }
        let reason = match result {
            Some(Ok(())) => "end_turn",
            None => "cancelled",
            Some(Err(err)) => match crate::agent::failure_status(&err) {
                "stopped_max_turns" => "max_turn_requests",
                "context_full" => "max_tokens",
                _ if err.is::<crate::model::Refusal>() => "refusal",
                _ => return Err(err),
            },
        };
        Ok(json!({"stopReason":reason}))
    }
}
struct Pending {
    id: Value,
    cancel: Option<oneshot::Sender<()>>,
}
type Finished = (String, Option<Box<Conversation>>, Result<Value>);
type Turn = LocalBoxFuture<'static, Finished>;
struct Server {
    initialized: bool,
    idle: HashMap<String, Box<Conversation>>,
    busy: HashMap<String, Pending>,
    turns: FuturesUnordered<Turn>,
    yes: bool,
    max_turns: usize,
}
impl Server {
    async fn open(&mut self, p: &Value, load: bool, request_id: &Value) -> Result<Option<Value>> {
        let cwd = Path::new(string(p, "cwd")?);
        let root = std::env::current_dir()?;
        ensure!(
            cwd.is_absolute() && cwd.canonicalize().is_ok_and(|path| path == root),
            invalid("Start novi acp in the requested cwd")
        );
        let sid = if load { string(p, "sessionId")? } else { "" };
        ensure!(
            !self.busy.contains_key(sid),
            RpcError(-32000, "Session is busy")
        );
        ensure!(
            self.idle.contains_key(sid) || self.idle.len() + self.busy.len() < 64,
            RpcError(-32001, "Too many open sessions")
        );
        let servers = match p.get("mcpServers") {
            Some(raw) => raw
                .as_array()
                .context(invalid("mcpServers must be an array"))?
                .as_slice(),
            None => &[],
        };
        ensure!(
            servers.is_empty() || (self.yes && cfg!(unix)),
            invalid("Client MCP servers require novi acp --yes on Unix")
        );
        let mut project = Project::load(false)?;
        #[cfg(unix)]
        let broker = Broker::new(servers, &project.servers)
            .context(invalid("Invalid or duplicate MCP server configuration"))?;
        let mut session = if load {
            if let Some(old) = self.idle.get(sid) {
                old.agent.session.reopen()?
            } else {
                Session::open(sid).map_err(|e| {
                    if e.to_string().starts_with("session in use:") {
                        RpcError(-32000, "Session is busy")
                    } else {
                        invalid("Session unavailable")
                    }
                })?
            }
        } else {
            Session::reserve(false)?
        };
        ensure!(
            !load || (session.info.id == sid && session.info.cwd.as_ref() == Some(&root)),
            invalid("Unknown session or mismatched cwd")
        );
        ensure!(
            session.info.ssh().is_none(),
            invalid("Resume SSH workspaces in the Novi CLI")
        );
        let cfg = Config::for_session(&session, None).await.map_err(|e| {
            if e.is::<crate::config::MissingCredential>() {
                RpcError(-32000, "Authentication required. Run novi login first")
            } else {
                RpcError(-32603, "Check novi configuration and saved connection")
            }
        })?;
        project
            .servers
            .retain(|name| !session.info.acp_mcp_names.contains(name));
        #[cfg(unix)]
        {
            project.servers.extend(broker.names().cloned());
            session.info.acp_mcp_names.extend(broker.names().cloned());
        }
        #[cfg(unix)]
        let broker = broker.with_globals(&session.info)?;
        if !load {
            session.info.remember(&cfg);
            session.initialize()?;
        }
        let id = session.info.id.clone();
        let (yes, max_turns) = (self.yes || crate::policy::active(), self.max_turns);
        let build = move || {
            Agent::new(
                session,
                cfg,
                yes,
                false,
                max_turns,
                Ui::new(Default::default()),
                &project,
            )
        };
        let conversation = |agent| {
            Box::new(Conversation {
                agent,
                #[cfg(unix)]
                broker,
            })
        };
        if !load {
            self.idle.insert(id.clone(), conversation(build()?));
            return Ok(Some(json!({"sessionId":id})));
        }
        // Hold the old conversation until the replacement has replayed successfully.
        let old = self.idle.remove(&id);
        self.busy.insert(
            id.clone(),
            Pending {
                id: request_id.clone(),
                cancel: None,
            },
        );
        let save = !servers.is_empty();
        let writer = wire::writer();
        let mut updates = Updates::new(id.clone());
        self.turns.push(Box::pin(async move {
            let loaded = tokio::task::spawn_blocking(move || -> Result<_> {
                // Agent construction scans the journal for previously executed calls.
                let agent = build()?;
                updates.replay(&agent, writer)?;
                if save {
                    agent.session.save_info()?;
                }
                Ok(agent)
            })
            .await
            .map_err(anyhow::Error::from)
            .flatten();
            match loaded {
                Ok(agent) => (id, Some(conversation(agent)), Ok(json!({}))),
                Err(err) => (id, old, Err(err)),
            }
        }));
        Ok(None)
    }
    async fn dispatch(&mut self, method: &str, p: &mut Value, id: &Value) -> Result<Option<Value>> {
        ensure!(p.is_object(), invalid("params must be an object"));
        if method == "initialize" {
            ensure!(!self.initialized, RpcError(-32600, "Already initialized"));
            ensure!(
                p["protocolVersion"].as_u64().is_some_and(|n| n >= 1)
                    && p.get("clientCapabilities").is_none_or(Value::is_object),
                invalid("Invalid initialization")
            );
            self.initialized = true;
            return Ok(Some(json!({
                "protocolVersion": 1,
                "agentInfo": {"name":"novi", "version":env!("CARGO_PKG_VERSION")},
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": {"image":true,"embeddedContext":true},
                    "mcpCapabilities": {"http":self.yes && cfg!(unix),"sse":false}
                },
                "authMethods": []
            })));
        }
        ensure!(self.initialized, RpcError(-32600, "Initialize first"));
        match method {
            "session/new" | "session/load" => self.open(p, method == "session/load", id).await,
            "session/close" | "session/set_model" => {
                let sid = string(p, "sessionId")?;
                ensure!(
                    !self.busy.contains_key(sid),
                    RpcError(-32000, "Session is busy")
                );
                if method == "session/close" {
                    self.idle.remove(sid).context(invalid("Unknown session"))?;
                } else {
                    let agent = &mut self
                        .idle
                        .get_mut(sid)
                        .context(invalid("Unknown session"))?
                        .agent;
                    let mut cfg = agent.model.config.clone();
                    cfg.select(string(p, "modelId")?)
                        .context(invalid("Invalid model"))?;
                    agent.switch_model(cfg);
                }
                Ok(Some(json!({})))
            }
            "session/cancel" => {
                let sid = string(p, "sessionId")?;
                if let Some(pending) = self.busy.get_mut(sid) {
                    pending.cancel.take();
                } else {
                    ensure!(self.idle.contains_key(sid), invalid("Unknown session"));
                }
                Ok(Some(json!({})))
            }
            "session/prompt" => {
                let sid = string(p, "sessionId")?;
                ensure!(
                    !self.busy.contains_key(sid),
                    RpcError(-32000, "Session is busy")
                );
                let mut conversation = self.idle.remove(sid).context(invalid("Unknown session"))?;
                let (tx, rx) = oneshot::channel();
                self.busy.insert(
                    sid.into(),
                    Pending {
                        id: id.clone(),
                        cancel: Some(tx),
                    },
                );
                let sid = sid.to_owned();
                let blocks = p["prompt"].take();
                self.turns.push(Box::pin(CURRENT.scope(
                    Updates::new(sid.clone()),
                    async move {
                        let result = conversation.prompt(blocks, rx).await;
                        (sid, Some(conversation), result)
                    },
                )));
                Ok(None)
            }
            _ => bail!(RpcError(-32601, "Method not found")),
        }
    }
    async fn receive(&mut self, line: &[u8]) -> Option<Value> {
        let Ok(mut req) = serde_json::from_slice::<Value>(line) else {
            return Some(reply(
                &Value::Null,
                Err(RpcError(-32700, "Parse error").into()),
            ));
        };
        let mut params = req
            .get_mut("params")
            .map(Value::take)
            .unwrap_or_else(|| json!({}));
        let id = &req["id"];
        if req["jsonrpc"] != "2.0"
            || !req["method"].is_string()
            || !(id.is_null() || id.is_string() || id.is_i64() || id.is_u64())
        {
            return Some(reply(
                &Value::Null,
                Err(RpcError(-32600, "Invalid request").into()),
            ));
        }
        let method = req["method"].as_str().unwrap_or_default();
        let notification = req.get("id").is_none();
        if notification && method != "session/cancel" {
            return None;
        }
        if !notification && self.busy.values().any(|pending| pending.id == *id) {
            return Some(reply(
                &Value::Null,
                Err(RpcError(-32600, "Duplicate outstanding request id").into()),
            ));
        }
        let result = self.dispatch(method, &mut params, id).await.transpose();
        result
            .filter(|_| !notification)
            .map(|result| reply(id, result))
    }
    fn finish(&mut self, (sid, conversation, result): Finished) -> Result<Value> {
        let pending = self.busy.remove(&sid).context("missing pending request")?;
        if let Some(conversation) = conversation {
            self.idle.insert(sid, conversation);
        }
        Ok(reply(&pending.id, result))
    }
    async fn serve(mut self) -> Result<()> {
        let mut input = wire::input();
        #[cfg(unix)]
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        #[cfg(unix)]
        let stop = term.recv();
        #[cfg(windows)]
        let stop = std::future::pending::<()>();
        tokio::pin!(stop);
        let writer = wire::writer();
        let mut replies = VecDeque::new();
        loop {
            tokio::select! {
                _ = &mut stop => break,
                _ = writer.closed() => break,
                permit = writer.reserve(), if !replies.is_empty() => {
                    let Ok(permit) = permit else {break};
                    permit.send(replies.pop_front().unwrap());
                }
                Some(done) = self.turns.next(), if !self.turns.is_empty() => {
                    replies.push_back(self.finish(done)?);
                }
                line = input.recv(), if replies.len() < 64 => {
                    let Some(line) = line else { break };
                    if line.len() > wire::LIMIT {
                        let error = RpcError(-32600, "ACP message exceeds 16 MiB");
                        replies.push_back(reply(&Value::Null, Err(error.into())));
                        break;
                    }
                    replies.extend(self.receive(&line).await);
                }
            }
        }
        for pending in self.busy.values_mut() {
            pending.cancel.take();
        }
        while let Some(done) = self.turns.next().await {
            replies.push_back(self.finish(done)?);
        }
        for msg in replies {
            if writer.send(msg).await.is_err() {
                break;
            }
        }
        Ok(())
    }
}
pub async fn run(yes: bool, max_turns: usize) -> Result<()> {
    let server = Server {
        initialized: false,
        idle: HashMap::new(),
        busy: HashMap::new(),
        turns: FuturesUnordered::new(),
        yes,
        max_turns,
    };
    wire::run(server.serve()).await
}
