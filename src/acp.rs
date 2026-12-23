//! ACP v1 over newline-delimited JSON. One active text session, rooted at the
//! launch directory. Client-supplied cwd, tools and prompts grant no authority.
use crate::{agent::Agent, config::Config, project::Project, session::Session, style::Ui};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use tokio::sync::mpsc;

tokio::task_local! {static SESSION:String;}
pub fn active() -> bool {
    SESSION.try_with(|_| ()).is_ok()
}
fn send(message: Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{message}")?;
    out.flush()
}
fn update(sid: &str, kind: &str, text: &str) -> io::Result<()> {
    send(
        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":{"sessionUpdate":kind,"content":{"type":"text","text":text}}}}),
    )
}
pub fn event(v: &Value) -> io::Result<()> {
    if v["type"] == "result"
        && let Some(text) = v["summary"].as_str()
    {
        SESSION.with(|id| update(id, "agent_message_chunk", text))?;
    }
    Ok(())
}
fn error(id: &Value, msg: &str) -> io::Result<()> {
    send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":msg}}))
}
struct Server {
    initialized: bool,
    agent: Option<Agent>,
    yes: bool,
    max_turns: usize,
}
impl Server {
    async fn request(&mut self, req: &Value, lines: &mut mpsc::Receiver<String>) -> Result<Value> {
        ensure!(req["jsonrpc"] == "2.0", "expected JSON-RPC 2.0");
        let method = req["method"].as_str().context("missing method")?;
        let p = &req["params"];
        if method == "initialize" {
            ensure!(
                !self.initialized && p["protocolVersion"].as_u64().is_some_and(|n| n >= 1),
                "invalid initialization"
            );
            self.initialized = true;
            return Ok(
                json!({"protocolVersion":1,"agentInfo":{"name":"novi","version":env!("CARGO_PKG_VERSION")},"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":false,"embeddedContext":false}},"authMethods":[]}),
            );
        }
        ensure!(self.initialized, "initialize first");
        if matches!(method, "session/new" | "session/load") {
            let cwd = std::path::Path::new(p["cwd"].as_str().context("missing cwd")?);
            ensure!(
                cwd.is_absolute() && cwd.canonicalize()? == std::env::current_dir()?,
                "start novi acp in the requested cwd"
            );
            ensure!(
                p["mcpServers"].is_null() || p["mcpServers"] == json!([]),
                "client MCP servers unsupported"
            );
            let load = method == "session/load";
            let project = Project::load(false)?;
            let mut session = if load {
                Session::open(p["sessionId"].as_str().context("missing sessionId")?)?
            } else {
                Session::reserve(false)?
            };
            let cfg = Config::for_session(&session, None).await?;
            if !load {
                session.info.remember(&cfg);
                session.initialize()?;
            }
            let id = session.info.id.clone();
            let agent = Agent::new(
                session,
                cfg,
                self.yes,
                false,
                self.max_turns,
                Ui::new(Default::default()),
                &project.context,
            )?;
            if load {
                let mut sent = Ok(());
                agent.session.visit_history(|item| {
                    let kind = match item["role"].as_str() {
                        Some("user") => "user_message_chunk",
                        Some("assistant") => "agent_message_chunk",
                        _ => return,
                    };
                    if sent.is_ok() {
                        sent = update(&id, kind, &crate::session::content_text(&item["content"]));
                    }
                })?;
                sent?;
            }
            self.agent = Some(agent);
            return Ok(if load {
                json!({})
            } else {
                json!({"sessionId":id})
            });
        }
        ensure!(method == "session/prompt", "unsupported method");
        let agent = self.agent.as_mut().context("no active session")?;
        let sid = agent.session.info.id.clone();
        ensure!(p["sessionId"] == sid, "unknown session");
        let mut parts = vec![];
        for b in p["prompt"].as_array().context("missing prompt")? {
            ensure!(b["type"] == "text", "expected text blocks");
            parts.push(b["text"].as_str().context("missing text")?);
        }
        let text = parts.join("\n");
        ensure!(!text.trim().is_empty(), "empty prompt");
        let result = {
            let draft = Default::default();
            let turn = SESSION.scope(sid.clone(), agent.submit(&text, &draft));
            tokio::pin!(turn);
            loop {
                tokio::select! {
                    result=&mut turn=>break Some(result),
                    line=lines.recv()=>{
                        let Some(line)=line else{break None};let Ok(msg)=serde_json::from_str::<Value>(&line)else{continue};
                        if msg["method"]=="session/cancel"&&msg["params"]["sessionId"]==sid{break None;}
                        if !msg["id"].is_null(){error(&msg["id"],"session busy")?;}
                    }
                }
            }
        };
        match result {
            Some(Ok(())) => Ok(json!({"stopReason":"end_turn"})),
            Some(Err(err)) => {
                agent.session.recover()?;
                bail!(err)
            }
            None => {
                agent.finish_turn("interrupted").await?;
                agent.session.recover()?;
                Ok(json!({"stopReason":"cancelled"}))
            }
        }
    }
}
pub async fn run(yes: bool, max_turns: usize) -> Result<()> {
    let (tx, mut lines) = mpsc::channel(8);
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            let mut line = String::new();
            use std::io::Read;
            if !matches!(
                stdin.by_ref().take(4_000_001).read_line(&mut line),
                Ok(1..=4_000_000)
            ) || tx.blocking_send(line).is_err()
            {
                break;
            }
        }
    });
    let mut server = Server {
        initialized: false,
        agent: None,
        yes,
        max_turns,
    };
    while let Some(line) = lines.recv().await {
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            error(&Value::Null, "invalid JSON")?;
            continue;
        };
        let id = &req["id"];
        if id.is_null() {
            continue;
        }
        match server.request(&req, &mut lines).await {
            Ok(result) => send(json!({"jsonrpc":"2.0","id":id,"result":result}))?,
            Err(err) => error(id, &crate::style::single(&err.to_string()))?,
        }
    }
    Ok(())
}
