//! Senders own the inbox. Only the agent writes state, including applied receipts
//! and the guidance used to construct the next request, in one atomic replacement.
use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    #[serde(rename = "type")]
    pub action: String,
    pub command_id: String,
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pause_id: Option<String>,
}
impl Command {
    pub(crate) fn new(
        action: &str,
        command_id: Option<String>,
        text: Option<String>,
    ) -> Result<Self> {
        let command_id = match command_id {
            Some(id) => id,
            None => format!(
                "{:016x}",
                getrandom::u64().map_err(|e| anyhow::anyhow!("command ID: {e}"))?
            ),
        };
        Ok(Self {
            action: action.into(),
            command_id,
            text,
            pause_id: None,
        })
    }
    fn ack(&self, status: &str) -> Value {
        json!({"type":"control_ack","command_id":self.command_id,"action":self.action,"status":status})
    }
}
fn inbox(dir: &Path) -> Result<Vec<Command>> {
    Ok(match session::read(&dir.join("commands.json"))? {
        Some(bytes) => serde_json::from_slice(&bytes)?,
        None => vec![],
    })
}
// Never await, execute a tool, or read stdin while holding this lock.
fn lock(dir: &Path) -> Result<File> {
    let path = session::directory(dir.join("control"))?;
    for _ in 0..100 {
        if let Some(lock) = session::try_lock(&path)? {
            return Ok(lock);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    bail!("goal control busy; retry with the same command ID")
}
fn snapshot(dir: &Path) -> Result<(State, bool)> {
    let mut s = State::load(dir)?;
    let busy = session::try_lock(dir)?.is_none();
    if !busy {
        s.interrupted(dir)?;
    }
    let info = session::goal_info(&s.session_id)?;
    ensure!(
        info.goal_id.as_ref() == Some(&s.id),
        "goal session mismatch"
    );
    s.requests = info.turns as usize;
    s.cost_usd = info.cost_usd;
    Ok((s, busy))
}
pub(crate) fn inspect(id: &str) -> Result<State> {
    let dir = directory(id)?;
    let _guard = lock(&dir)?;
    let (mut s, _) = snapshot(&dir)?;
    for cmd in inbox(&dir)? {
        s.receipts
            .entry(cmd.command_id.clone())
            .or_insert_with(|| cmd.ack("queued"));
    }
    Ok(s)
}
pub(crate) fn remove(id: &str) -> Result<String> {
    let dir = directory(id)?;
    let _control = lock(&dir)?;
    let _goal = session::try_lock(&dir)?.context("goal busy")?;
    let state = State::load(&dir)?;
    session::trash_goal(&dir, id, &state.session_id)?;
    Ok(state.session_id)
}

pub(crate) fn deliver(id: &str, mut cmd: Command) -> Result<Value> {
    ensure!(cmd.pause_id.is_none(), "pause_id is assigned by the runner");
    ensure!(
        (1..=96).contains(&cmd.command_id.len())
            && cmd
                .command_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
        "invalid command ID"
    );
    match (&*cmd.action, cmd.text.as_mut()) {
        ("steer", Some(text)) if !text.trim().is_empty() && text.len() <= 8192 => {
            *text = bash::redact_output(text.trim())
        }
        ("pause" | "cancel" | "review" | "resume", None) => (),
        _ => bail!("invalid goal command or feedback (1–8192 bytes)"),
    }
    let dir = directory(id)?;
    let _guard = lock(&dir)?;
    let (s, busy) = snapshot(&dir)?;
    let mut cmds = inbox(&dir)?;
    if let Some(old) = cmds.iter().find(|c| c.command_id == cmd.command_id) {
        ensure!(
            old.action == cmd.action && old.text == cmd.text,
            "command ID already used for different feedback"
        );
        return Ok(s
            .receipts
            .get(&cmd.command_id)
            .cloned()
            .unwrap_or_else(|| cmd.ack("queued")));
    }
    ensure!(s.status != Status::Completed, "goal already completed");
    match &*cmd.action {
        "resume" => {
            ensure!(
                busy && s.status == Status::Paused && s.online_pause.is_some(),
                "not paused online"
            );
            cmd.pause_id = s.online_pause.clone();
        }
        "pause" => ensure!(busy && s.status == Status::Running, "goal not running"),
        "cancel" => ensure!(busy, "goal not running"),
        "review" => ensure!(
            cmds.iter()
                .filter(|c| c.action == "review" && !s.receipts.contains_key(&c.command_id))
                .count()
                < s.advisory_slots(),
            "goal review limit reached"
        ),
        _ => (),
    }
    if matches!(cmd.action.as_str(), "pause" | "resume" | "cancel") {
        ensure!(
            !cmds.iter().any(|old| old.action == cmd.action
                && old.pause_id == cmd.pause_id
                && !s.receipts.contains_key(&old.command_id)),
            "goal control already queued"
        );
    } else {
        ensure!(
            cmds.iter()
                .filter(|c| matches!(c.action.as_str(), "steer" | "review"))
                .count()
                < 1024,
            "goal command limit reached"
        );
    }
    if let Some(text) = &cmd.text {
        let bytes = cmds
            .iter()
            .filter_map(|c| c.text.as_ref())
            .map(String::len)
            .sum::<usize>();
        ensure!(
            bytes + text.len() <= 32768,
            "goal guidance exceeds 32768 bytes"
        );
    }
    let ack = cmd.ack("queued");
    cmds.push(cmd);
    session::write(&dir.join("commands.json"), &serde_json::to_vec(&cmds)?)?;
    Ok(ack)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Decision {
    Continue {},
    Steer { message: String },
    Pause { message: String },
}

pub(crate) fn cancellation(dir: &Path) -> Result<Option<Command>> {
    let commands = inbox(dir)?;
    if !commands.iter().any(|c| c.action == "cancel") {
        return Ok(None);
    }
    let state = State::load(dir)?;
    Ok(commands
        .into_iter()
        .find(|c| c.action == "cancel" && !state.receipts.contains_key(&c.command_id)))
}

impl Goal {
    pub(crate) fn cancel(&mut self, cmd: &Command, session: &Session) -> Result<()> {
        self.sync(session);
        self.state.status = Status::Paused;
        self.state.online_pause = None;
        self.state.needs_ack = true;
        self.state.reason = "cancelled".into();
        self.applied(cmd, None)?;
        Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled").into())
    }
    fn next_control(&self) -> Result<Option<Command>> {
        let paused = self.state.status == Status::Paused;
        Ok(inbox(&self.dir)?
            .into_iter()
            .filter(|cmd| !self.state.receipts.contains_key(&cmd.command_id))
            .filter(|cmd| !paused || matches!(&*cmd.action, "resume" | "cancel"))
            .min_by_key(|cmd| match &*cmd.action {
                "cancel" => 0,
                "pause" => 1,
                _ => 2,
            }))
    }
    pub(in crate::agent) fn pending(&self) -> Result<bool> {
        Ok(self.next_control()?.is_some())
    }
    pub(in crate::agent) async fn wait_for_control(&self) -> Result<()> {
        while !self.pending()? {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }
    pub(in crate::agent) fn admit(&self) -> Result<Option<File>> {
        let guard = lock(&self.dir)?;
        Ok((!self.pending()?).then_some(guard))
    }
    fn applied(&mut self, cmd: &Command, decision: Option<&str>) -> Result<()> {
        let mut ack = cmd.ack("applied");
        ack["turn"] = json!(self.state.requests);
        if let Some(action) = decision {
            ack["decision"] = json!(action);
        }
        self.receipt(cmd, ack)
    }
    fn receipt(&mut self, cmd: &Command, ack: Value) -> Result<()> {
        self.state
            .receipts
            .insert(cmd.command_id.clone(), ack.clone());
        self.save()?;
        events::emit(ack)?;
        Ok(())
    }
    pub(super) async fn controls(
        &mut self,
        session: &mut Session,
        model: &mut Model,
        remaining: &mut usize,
    ) -> Result<()> {
        loop {
            let Some(cmd) = self.next_control()? else {
                if self.state.status != Status::Paused {
                    return Ok(());
                }
                if *remaining == 0 || !self.online || !events::control_open() {
                    bail!("goal paused");
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            match &*cmd.action {
                "steer" => {
                    let text = model.redact(cmd.text.clone().context("missing guidance")?);
                    self.guide(text.clone());
                    self.applied(&cmd, None)?;
                    tui::notice(&format!("Goal guidance: {text}"), Tone::Dim);
                }
                "review" => {
                    if *remaining == 0 {
                        return Ok(());
                    }
                    self.review(session, model, remaining, None, Some(&cmd))
                        .await?;
                }
                "pause" => {
                    self.state.status = Status::Paused;
                    self.state.reason = "pause".into();
                    self.state.online_pause =
                        (self.online && *remaining > 0 && events::control_open())
                            .then(|| cmd.command_id.clone());
                    self.applied(&cmd, None)?;
                    events::emit(json!({"type":"paused"}))?;
                }
                "resume" => {
                    if cmd.pause_id.is_none() || cmd.pause_id != self.state.online_pause {
                        self.receipt(&cmd, cmd.ack("expired"))?;
                        continue;
                    }
                    self.state.online_pause = None;
                    self.state.status = Status::Running;
                    self.state.reason.clear();
                    self.applied(&cmd, None)?;
                    events::emit(json!({"type":"resumed"}))?;
                }
                "cancel" => return self.cancel(&cmd, session),
                _ => bail!("invalid goal control"),
            }
        }
    }
    pub(super) async fn review(
        &mut self,
        session: &mut Session,
        model: &mut Model,
        remaining: &mut usize,
        claim: Option<&str>,
        cmd: Option<&Command>,
    ) -> Result<bool> {
        let required = claim.is_some() || cmd.is_some();
        // Resume can enable final review after an advisory command was queued.
        if self.state.reviews >= self.state.max_reviews
            || (claim.is_none() && self.state.advisory_slots() == 0)
        {
            return self.pause(
                "review_limit",
                "review limit reached; raise total --max-reviews",
            );
        }
        ensure!(*remaining > 0, Limit::Turns(self.state.max_turns));
        session.info.check_cost(model.config.max_cost_usd)?;
        let recent: Vec<_> = session
            .transcript
            .items()
            .iter()
            .rev()
            .filter_map(|item| {
                let text = match item["type"].as_str()? {
                    "function_call" => format!("{} {}", item["name"], item["arguments"]),
                    "function_call_output" => item["output"].as_str()?.to_owned(),
                    "message" if item["role"] == "assistant" => {
                        session::content_text(&item["content"])
                    }
                    _ => return None,
                };
                Some(bash::truncate_middle(bash::redact_output(&text), 700, None))
            })
            .take(12)
            .collect();
        let context = model.redact(
            json!({
                "goal": self.state.goal, "guidance": self.state.guidance,
                "recent_newest_first": recent, "check_passed": self.state.check_passed,
                "check_output": self.state.check_output, "completion_claim": claim,
            })
            .to_string(),
        );
        {
            let _guard = lock(&self.dir)?;
            let next = self.next_control()?;
            if next.as_ref() != cmd {
                return Ok(false);
            }
            self.state.reviews += 1;
            self.save()?;
        }
        tui::goal::stage("Reviewing");
        events::emit(json!({"type":"goal_review_start","final":claim.is_some()}))?;
        model.config.authorize().await?;
        *remaining -= 1;
        session.info.turns = session.info.turns.saturating_add(1);
        let response = session
            .info
            .during_request(&session.transcript.dir, model.review(context))
            .await;
        if let Ok(response) = &response {
            session.info.account(&response.usage, &model.config);
        }
        session.save_info()?;
        self.sync(session);
        let decision = response.and_then(|r| {
            let t = r.digest(&mut Default::default())?;
            ensure!(
                !t.incomplete && t.calls.is_empty(),
                "invalid review response"
            );
            Ok(serde_json::from_str::<Decision>(&t.reply)?)
        });
        let (action, feedback) = match decision {
            Ok(Decision::Continue {}) => ("continue", String::new()),
            Ok(Decision::Steer { message }) if !message.trim().is_empty() => ("steer", message),
            Ok(Decision::Pause { message }) if !message.trim().is_empty() => ("pause", message),
            _ if required => {
                let note = "Independent review unavailable. Continue working and submit a fresh completion claim when ready.";
                session.append(vec![message("developer", note)])?;
                tui::notice(note, Tone::Warn);
                ("unavailable", note.into())
            }
            _ => {
                tui::notice("Periodic goal review unavailable", Tone::Warn);
                ("unavailable", String::new())
            }
        };
        let feedback = model.redact(bash::truncate_middle(
            bash::redact_output(&feedback),
            2000,
            None,
        ));
        if action == "steer" {
            if self.state.guidance.last() == Some(&feedback) {
                self.state.repeated = self.state.repeated.saturating_add(1);
            } else {
                self.state.repeated = 1;
                self.guide(feedback.clone());
            }
        } else {
            self.state.repeated = 0;
        }
        let paused = action == "pause";
        if paused {
            self.state.reason = "review".into();
            self.state.status = Status::Paused;
            self.state.summary = feedback.clone();
        }
        if let Some(cmd) = cmd {
            self.applied(cmd, Some(action))?;
        } else {
            self.save()?;
        }
        events::emit(json!({"type":"goal_review","action":action,"message":feedback}))?;
        ensure!(!paused, "goal paused by review: {feedback}");
        Ok(action == "continue")
    }
}
