//! CLI JSONL transport, per-run deadlines and optional stdin controls.
use super::{event_log::EventLog, events};
use crate::{model::ApiError, session};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    io::{self, BufRead, Read},
    num::NonZeroU64,
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::sync::{Notify, mpsc};

#[derive(Default, clap::Args)]
pub(super) struct Options {
    /// Caller correlation ID (not an idempotency key)
    #[arg(long, requires = "task_json")]
    request_id: Option<String>,
    /// Append JSONL events to a private per-run file in the session
    #[arg(long, requires = "task_json")]
    record_events: bool,
    /// Maximum size of each replay file in MiB (default 100)
    #[arg(long, requires = "record_events")]
    event_log_max_mb: Option<NonZeroU64>,
    /// Remove older event logs in this session when recording starts
    #[arg(long, requires = "record_events")]
    event_retention_days: Option<NonZeroU64>,
    /// Seconds between heartbeat events
    #[arg(long, requires = "task_json")]
    heartbeat: Option<NonZeroU64>,
    /// Maximum wall time in seconds (including pauses)
    #[arg(long, requires = "task_json")]
    max_runtime: Option<NonZeroU64>,
    /// Maximum seconds without model or tool activity
    #[arg(long, requires = "task_json")]
    idle_timeout: Option<NonZeroU64>,
    /// Accept JSONL controls on stdin. With -p -, send a task frame first
    #[arg(long, requires = "task_json")]
    pub control: bool,
    #[arg(skip)]
    pub task_frame: bool,
}
struct Run {
    id: String,
    options: Options,
    seq: u64,
    session: Option<String>,
    goal: Option<String>,
    dir: Option<PathBuf>,
    log: Option<EventLog>,
    pipe: super::pipe::Pipe,
    start: Instant,
    last: Instant,
    snapshot: Instant,
    state: &'static str,
    tool: Value,
    first: Option<String>,
    paused: bool,
    pause_id: Option<String>,
    submitting: Vec<String>,
    commands: std::collections::HashSet<String>,
    tool_calls: u64,
    turns: u64,
    bound: std::rc::Rc<Notify>,
    resume: std::rc::Rc<Notify>,
    queued: Vec<(String, String)>,
}
tokio::task_local! {static RUN:RefCell<Run>;}
impl Run {
    fn new(options: Options) -> Result<Self> {
        let now = Instant::now();
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("run id: {e}"))?;
        Ok(Self {
            id: format!("{:032x}", u128::from_le_bytes(bytes)),
            options,
            seq: 0,
            session: None,
            goal: None,
            dir: None,
            log: None,
            pipe: super::pipe::Pipe::open()?,
            start: now,
            last: now,
            snapshot: now,
            state: "initializing",
            tool: Value::Null,
            first: None,
            paused: false,
            pause_id: None,
            submitting: vec![],
            commands: Default::default(),
            tool_calls: 0,
            turns: 0,
            bound: Default::default(),
            resume: Default::default(),
            queued: vec![],
        })
    }
    fn snapshot(&self) -> Value {
        json!({
            "state":self.state,"elapsed_ms":self.start.elapsed().as_millis(),
            "idle_ms":self.last.elapsed().as_millis(),"current_tool":self.tool,
            "run_id":self.id,"request_id":self.options.request_id,"session_id":self.session,
            "seq":self.seq,"pid":std::process::id(),"updated_at":chrono::Utc::now(),
            "turns":self.turns,"tool_calls":self.tool_calls,
            "last_activity_at":chrono::Utc::now()-self.last.elapsed(),"queued":self.queued.len()
        })
    }
    fn tick(&mut self, beat: &mut Instant) -> Result<()> {
        ensure!(
            self.options
                .max_runtime
                .is_none_or(|s| self.start.elapsed().as_secs() < s.get()),
            "max runtime reached"
        );
        ensure!(
            self.state == "paused"
                || self
                    .options
                    .idle_timeout
                    .is_none_or(|s| self.last.elapsed().as_secs() < s.get()),
            "idle timeout reached"
        );
        self.pipe.check()?;
        if self.session.is_some()
            && self
                .options
                .heartbeat
                .is_some_and(|s| beat.elapsed().as_secs() >= s.get())
        {
            let mut event = self.snapshot();
            event["type"] = "heartbeat".into();
            self.write(event)?;
            *beat = Instant::now();
        }
        Ok(())
    }
    fn save_snapshot(&mut self) -> io::Result<()> {
        if let Some(dir) = &self.dir {
            session::write(
                &dir.join("run.json"),
                self.snapshot().to_string().as_bytes(),
            )
            .map_err(io::Error::other)?;
            self.snapshot = Instant::now();
        }
        Ok(())
    }
    fn ack(
        &mut self,
        action: &str,
        id: &str,
        status: &str,
        reason: Option<&str>,
    ) -> io::Result<()> {
        if matches!(status, "applied" | "expired") {
            self.commands.remove(id);
        }
        let mut event = json!({"type":"control_ack","action":action,"command_id":id,"status":status,"reason":reason});
        if action == "status" {
            event["snapshot"] = self.snapshot();
        }
        self.write(event)
    }
    fn write(&mut self, mut event: Value) -> io::Result<()> {
        let old = self.state;
        match event["type"].as_str().unwrap_or_default() {
            "model_call" => self.state = "waiting_model",
            "text" | "reasoning" => self.state = "streaming",
            "tool_start" => {
                self.state = "running_tool";
                self.tool = json!({"name":event["name"],"call_id":event["call_id"],"path":event["args"]["path"]});
            }
            "tool_end" => {
                self.tool = Value::Null;
                self.state = "processing";
            }
            "retry" => self.state = "retrying",
            "compaction_start" => self.state = "compacting",
            "paused" => self.state = "paused",
            "resumed" => self.state = "processing",
            "result" => {
                if let Some(id) = self.pause_id.take() {
                    let _ = self.ack("pause", &id, "expired", Some("RUN_ENDED"));
                }
                for (id, _) in std::mem::take(&mut self.queued) {
                    self.submitting.push(id);
                }
                for id in std::mem::take(&mut self.submitting) {
                    let _ = self.ack("append", &id, "expired", Some("RUN_ENDED"));
                }
                self.state = "finished";
                event["elapsed_ms"] = json!(self.start.elapsed().as_millis());
            }
            _ => (),
        }
        if !matches!(
            event["type"].as_str(),
            Some("heartbeat" | "control_ack" | "retry")
        ) {
            self.last = Instant::now();
        }
        self.seq += 1;
        event["schema"] = 2.into();
        event["seq"] = self.seq.into();
        event["run_id"] = json!(self.id);
        event["request_id"] = json!(self.options.request_id);
        event["session_id"] = json!(self.session);
        if let Some(id) = &self.goal {
            event["goal_id"] = json!(id);
        }
        event["timestamp"] = json!(chrono::Utc::now());
        let terminal = event["type"] == "result";
        let mut line = format!("{event}\n").into_bytes();
        if let Some(log) = self.log.as_mut() {
            if log.needs_marker(line.len(), terminal) {
                let marker = json!({"type":"event_log_truncated","schema":2,"seq":self.seq,"run_id":self.id,"request_id":self.options.request_id,"session_id":self.session,"timestamp":event["timestamp"]});
                let bytes = format!("{marker}\n").into_bytes();
                log.append(&bytes)?;
                log.truncated = true;
                self.seq += 1;
                event["seq"] = self.seq.into();
                line = format!("{event}\n").into_bytes();
                if let Err(err) = self.pipe.send(bytes)
                    && !terminal
                {
                    return Err(err);
                }
            }
            if terminal && log.truncated {
                event["event_log_truncated"] = true.into();
                line = format!("{event}\n").into_bytes();
            }
            if let Err(err) = log.record(&event, &line) {
                self.log = None;
                return Err(err);
            }
        }
        if !terminal
            && (self.seq == 1
                || self.state != old
                || event["type"] == "control_ack"
                || self.snapshot.elapsed() >= Duration::from_secs(1))
        {
            self.save_snapshot()?;
        }
        self.pipe.send(line)
    }
}
pub(super) fn bind(session: &session::Session) -> Result<()> {
    RUN.with(|r| {
        let mut r = r.borrow_mut();
        let dir = &session.transcript.dir;
        r.session = Some(session.info.id.clone());
        r.goal = session.info.goal_id.clone();
        r.dir = Some(dir.clone());
        r.bound.notify_one();
        if r.options.record_events {
            r.log = Some(EventLog::open(
                dir,
                &r.id,
                r.options.event_log_max_mb.map_or(100, NonZeroU64::get),
                r.options.event_retention_days.map(NonZeroU64::get),
            )?);
        }
        Ok(())
    })
}
pub(super) fn release_snapshot() {
    // The driver no longer owns the session lock when it emits terminal events.
    RUN.with(|r| r.borrow_mut().dir = None);
}
pub(super) fn write(event: &Value) -> io::Result<()> {
    RUN.with(|r| r.borrow_mut().write(event.clone()))
}
pub(crate) fn run_id() -> Option<String> {
    RUN.try_with(|r| r.borrow().id.clone()).ok()
}
pub(crate) fn phase() -> &'static str {
    RUN.try_with(|r| r.borrow().state).unwrap_or("initializing")
}
pub(crate) fn activity() {
    let _ = RUN.try_with(|r| r.borrow_mut().last = Instant::now());
}
pub(crate) fn counters(info: &session::Info) {
    let _ = RUN.try_with(|r| {
        let mut r = r.borrow_mut();
        r.tool_calls = info.tool_calls;
        r.turns = info.turns;
    });
}
pub(crate) fn stage(state: &'static str) -> io::Result<()> {
    RUN.try_with(|r| {
        let mut r = r.borrow_mut();
        r.state = state;
        r.save_snapshot()
    })
    .unwrap_or(Ok(()))
}
pub(crate) fn queued() -> Vec<String> {
    RUN.try_with(|r| {
        let mut r = r.borrow_mut();
        std::mem::take(&mut r.queued)
            .into_iter()
            .map(|(id, text)| {
                r.submitting.push(id);
                text
            })
            .collect()
    })
    .unwrap_or_default()
}
// The durable user message, not a later network request, commits an append.
// Console::send combines queued follow-ups; a continuing turn saves one at a time.
pub(crate) fn applied(combined: bool) -> io::Result<()> {
    RUN.try_with(|r| {
        let mut r = r.borrow_mut();
        let n = if combined {
            r.submitting.len()
        } else {
            r.submitting.len().min(1)
        };
        let ids: Vec<_> = r.submitting.drain(..n).collect();
        let mut delivery = Ok(());
        for id in ids {
            delivery = delivery.and(r.ack("append", &id, "applied", None));
        }
        delivery
    })
    .unwrap_or(Ok(()))
}
pub(super) async fn drain() -> io::Result<()> {
    if let Ok(wait) = RUN.try_with(|r| r.borrow().pipe.drain()) {
        wait.await?;
    }
    Ok(())
}
pub(crate) async fn boundary() -> Result<()> {
    drain().await?;
    while let Ok(Some(resume)) = RUN.try_with(|r| {
        let r = r.borrow();
        r.paused.then(|| r.resume.clone())
    }) {
        events::emit(json!({"type":"paused"}))?;
        RUN.with(|r| {
            let mut r = r.borrow_mut();
            if let Some(id) = r.pause_id.take() {
                r.ack("pause", &id, "applied", None)?;
            }
            Ok::<_, io::Error>(())
        })?;
        resume.notified().await;
    }
    Ok(())
}
pub(super) async fn first_task() -> Result<String> {
    let ready = RUN.with(|r| r.borrow().resume.clone());
    ready.notified().await;
    RUN.with(|r| r.borrow_mut().first.take())
        .context("invalid control: missing task")
}
pub(crate) fn control_open() -> bool {
    RUN.try_with(|r| r.borrow().options.control)
        .unwrap_or(false)
}
fn control(line: &str) -> Result<()> {
    let parsed = serde_json::from_str::<Value>(line);
    RUN.with(|r| -> Result<()> {
        let mut r = r.borrow_mut();
        if r.goal.is_some() && !parsed.as_ref().is_ok_and(|v| v["type"].is_string()) {
            let id = parsed.as_ref().ok().and_then(|v| v["command_id"].as_str());
            return Ok(r.write(json!({"type":"control_ack","action":null,"command_id":id,
                "status":"rejected","reason":"INVALID_CONTROL"}))?);
        }
        let v = parsed.context("invalid control")?;
        let action = v["type"].as_str().context("invalid control")?;
        if let Some(goal) = &r.goal {
            let id = v["command_id"].as_str();
            let ack = if action == "status" {
                json!({"type":"control_ack","status":"applied","action":action,"command_id":id,
                    "snapshot":crate::agent::goal::inspect(goal)?})
            } else {
                let result = serde_json::from_str(line).map_err(anyhow::Error::from)
                    .and_then(|cmd| crate::agent::goal::deliver(goal,cmd));
                result.unwrap_or_else(|e| json!({"type":"control_ack","status":"rejected",
                    "action":action,"command_id":id,"reason":e.to_string()}))
            };
            return Ok(r.write(ack)?);
        }
        if r.options.task_frame && action != "cancel" {
            ensure!(action == "task", "invalid control: expected task frame");
            let text = v["text"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .context("invalid control: missing task text")?;
            r.first = Some(text.to_owned());
            r.options.task_frame = false;
            r.resume.notify_one();
            return Ok(());
        }
        let id = match v.get("command_id") {
            None => {
                let mut n = r.seq + 1;
                while r.commands.contains(&format!("cmd-{n}")) {n+=1;}
                format!("cmd-{n}")
            }
            Some(v) => {
                let Some(id)=v.as_str().filter(|s| !s.is_empty() && s.len()<=256) else {
                    let rejection=json!({"type":"control_ack","action":action,"command_id":null,"status":"rejected","reason":"INVALID_COMMAND_ID"});
                    return Ok(r.write(rejection)?);
                };
                id.to_owned()
            }
        };
        let (status, reason) = match action {
            _ if r.commands.contains(&id) => ("rejected", Some("DUPLICATE_COMMAND_ID")),
            "cancel" => {
                if r.session.is_some() {
                    let _ = r.ack(action, &id, "applied", None);
                }
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled").into());
            }
            "status" => ("applied", None),
            _ if matches!(r.state, "finishing_hooks" | "finishing") => {
                ("rejected", Some("RUN_FINISHING"))
            }
            "pause" if r.paused => ("rejected", Some("ALREADY_PAUSED")),
            "pause" => {
                r.paused = true;
                r.pause_id = Some(id.clone());
                ("accepted", None)
            }
            "resume" if !r.paused => ("rejected", Some("NOT_PAUSED")),
            "resume" => {
                r.paused = false;
                if let Some(pending) = r.pause_id.take() {
                    r.ack("pause", &pending, "expired", Some("SUPERSEDED"))?;
                }
                if r.state == "paused" {
                    r.resume.notify_one();
                    r.write(json!({"type":"resumed"}))?;
                }
                ("applied", None)
            }
            "append" if r.queued.len()+r.submitting.len() >= 32 => ("rejected", Some("QUEUE_FULL")),
            "append" => {
                if let Some(text) = v["text"].as_str().filter(|s| !s.trim().is_empty()) {
                    r.queued.push((id.clone(), text.to_owned()));
                    ("accepted", None)
                } else {
                    ("rejected", Some("INVALID_CONTROL"))
                }
            }
            _ => ("rejected", Some("INVALID_CONTROL")),
        };
        if status=="accepted" { r.commands.insert(id.clone()); }
        r.ack(action, &id, status, reason)?;
        Ok(())
    })
}
fn controls() -> mpsc::Receiver<io::Result<String>> {
    let (tx, rx) = mpsc::channel(8);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            let mut drain = false;
            let msg = match input.by_ref().take(262145).read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(n) if n <= 262144 => String::from_utf8(line)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
                Ok(_) => {
                    drain = !line.ends_with(b"\n");
                    Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "control exceeds 256 KiB",
                    ))
                }
                Err(e) => Err(e),
            };
            if tx.blocking_send(msg).is_err() {
                break;
            }
            if drain && let Err(e) = input.skip_until(b'\n') {
                let _ = tx.blocking_send(Err(e));
                break;
            }
        }
    });
    rx
}
async fn next_control(
    input: &mut Option<mpsc::Receiver<io::Result<String>>>,
) -> Option<io::Result<String>> {
    let Some(rx) = input else {
        return std::future::pending().await;
    };
    // Delay acknowledgements until the session journal exists. Binding can happen
    // during the same select! poll, so explicitly wake the waiting receiver.
    if let Some(bound) = RUN.with(|r| {
        let r = r.borrow();
        (r.session.is_none() && !r.options.task_frame).then(|| r.bound.clone())
    }) {
        bound.notified().await;
    }
    rx.recv().await
}
async fn monitor(task: impl Future<Output = Result<()>>) -> Result<()> {
    let mut input = RUN.with(|r| r.borrow().options.control.then(controls));
    if RUN.with(|r| {
        r.borrow()
            .options
            .request_id
            .as_ref()
            .is_some_and(|id| id.len() > 256)
    }) {
        anyhow::bail!("invalid request ID")
    }
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut beat = Instant::now();
    tokio::pin!(task);
    loop {
        tokio::select! {
            _ = tick.tick() => RUN.with(|r|r.borrow_mut().tick(&mut beat))?,
            line = next_control(&mut input) => match line {
                Some(Err(e)) if e.kind() == io::ErrorKind::InvalidData && RUN.with(|r|r.borrow().goal.is_some()) => control("")?,
                Some(line)=>control(&line.context("invalid control")?)?,
                None=>{
                    input=None;
                    RUN.with(|r|r.borrow_mut().options.control=false);
                    ensure!(!RUN.with(|r|r.borrow().options.task_frame),"invalid control: expected task frame");
                    if RUN.with(|r|r.borrow().paused){return Err(io::Error::new(io::ErrorKind::Interrupted,"controller disconnected during pause").into());}
                }
            },
            result = &mut task => return result,
        }
    }
}
pub(super) async fn run(task: impl Future<Output = Result<()>>, options: Options) -> Result<()> {
    RUN.scope(RefCell::new(Run::new(options)?), async {
        let result = events::run(Box::pin(monitor(task))).await;
        if result.is_err() {
            // Never wait on a stalled consumer during cancellation.
            let _ = tokio::time::timeout(Duration::from_millis(200), drain()).await;
        } else {
            // The terminal result itself may be large. Its delivery must also
            // respect the wall deadline and shutdown signals.
            super::interruptible(true, async {
                let remaining = RUN.with(|r| {
                    let r = r.borrow();
                    r.options
                        .max_runtime
                        .map(|s| Duration::from_secs(s.get()).saturating_sub(r.start.elapsed()))
                });
                if let Some(left) = remaining {
                    tokio::time::timeout(left, drain())
                        .await
                        .context("max runtime reached")??;
                } else {
                    drain().await?;
                }
                Ok(())
            })
            .await?;
        }
        result
    })
    .await
}

pub(super) fn error_code(err: &anyhow::Error) -> &'static str {
    if err
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
    {
        return "OUTPUT_DISCONNECTED";
    }
    if let Some(limit) = err.downcast_ref::<crate::agent::Limit>() {
        use crate::agent::Limit::*;
        return match limit {
            InvalidBudget => "INVALID_BUDGET",
            UnknownCost => "COST_UNKNOWN",
            Cost(_) => "BUDGET_EXCEEDED",
            Turns(_) => "MAX_TURNS",
        };
    }
    if let Some(kind) = err.downcast_ref::<session::Failure>() {
        use session::Failure::*;
        return match kind {
            Corrupt => "SESSION_CORRUPTED",
            Recovery => "RECOVERY_FAILED",
            MissingLog => "EVENT_LOG_NOT_FOUND",
            CorruptLog => "EVENT_LOG_CORRUPTED",
            Storage => "STORAGE_ERROR",
        };
    }
    if err.is::<crate::config::MissingCredential>() {
        return "AUTH_REQUIRED";
    }
    if err.is::<crate::model::Refusal>() {
        return "MODEL_REFUSAL";
    }
    if let Some(api) = err.downcast_ref::<ApiError>() {
        return match (api.kind, api.status, api.code.as_str()) {
            (crate::model::Rejection::ContextFull, _, _) => "CONTEXT_FULL",
            (crate::model::Rejection::UsageLimit, _, _) => "USAGE_LIMIT",
            (_, Some(401 | 403), _) | (_, _, "invalid_api_key" | "authentication_error") => {
                "AUTH_REQUIRED"
            }
            (_, Some(429), _) => "RATE_LIMITED",
            (_, Some(404), _) | (_, _, "model_not_found") => "MODEL_UNAVAILABLE",
            (_, Some(500..=599), _) => "PROVIDER_UNAVAILABLE",
            _ => "MODEL_ERROR",
        };
    }
    if err.is::<reqwest::Error>() || err.is::<crate::model::stream::Interrupted>() {
        return "NETWORK_ERROR";
    }
    let message = err.to_string();
    for (prefix, code) in [
        ("stdout blocked", "OUTPUT_BLOCKED"),
        (
            "local image paths require terminal confirmation",
            "INTERACTION_REQUIRED",
        ),
        ("invalid session ID", "INVALID_SESSION_ID"),
        ("invalid run id", "INVALID_RUN_ID"),
        ("invalid request ID", "INVALID_REQUEST_ID"),
        ("session not found", "SESSION_NOT_FOUND"),
        ("ambiguous session", "SESSION_AMBIGUOUS"),
        ("session in use", "SESSION_BUSY"),
        ("resume this session", "WORKSPACE_MISMATCH"),
        ("session connection", "CONNECTION_CONFIRMATION"),
        ("saved connection", "CONNECTION_UNAVAILABLE"),
        ("invalid policy", "INVALID_POLICY"),
        ("invalid control", "INVALID_CONTROL"),
        ("max runtime", "MAX_RUNTIME"),
        ("idle timeout", "IDLE_TIMEOUT"),
        ("no task", "INVALID_INPUT"),
        ("invalid model", "INVALID_MODEL"),
        ("resuming an SSH", "REMOTE_REQUIRED"),
    ] {
        if message.starts_with(prefix) {
            return code;
        }
    }
    if err.is::<crate::agent::tools::Denied>() {
        return "TOOL_DENIED";
    }
    if err
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted)
    {
        return "INTERRUPTED";
    }
    if err.is::<io::Error>() {
        return "STORAGE_ERROR";
    }
    if phase() == "initializing" {
        "CONFIG_ERROR"
    } else {
        "RUN_ERROR"
    }
}
