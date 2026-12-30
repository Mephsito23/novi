//! Foreground entry points. A goal owns one session across process restarts.
use super::{Console, events};
use crate::{
    agent::{
        Agent, Limit, RunCost,
        goal::{self, Command, Goal, State, Status},
    },
    bash,
    config::Config,
    policy,
    project::Project,
    session::{self, Session},
    style::{Tone::Dim, Ui, clean},
    tui,
};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use sha2::{Digest, Sha256};
use std::{
    env,
    num::{NonZeroU64, NonZeroUsize},
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Args, Default)]
pub(super) struct Options {
    #[command(subcommand)]
    action: Option<Action>,
    /// Quoted persistent objective, constraints and acceptance criteria
    text: Option<String>,
    /// Tool restrictions (default: all tools including unsandboxed Bash). Repeat on resume
    #[arg(long, global = true, id = "goal_policy")]
    policy: Option<PathBuf>,
    /// Authorized, repeatable Bash acceptance check. Repeat exactly on resume
    #[arg(long, global = true)]
    check: Option<String>,
    /// Active seconds across resumes (default 7200)
    #[arg(long, global = true, id = "goal_runtime")]
    max_runtime: Option<NonZeroU64>,
    /// Total requests including retries, compaction and reviews
    #[arg(long, global = true, id = "goal_turns")]
    max_turns: Option<NonZeroUsize>,
    /// Total USD across resumes
    #[arg(long, global = true, id = "goal_cost")]
    max_cost_usd: Option<f64>,
    /// Require an independent tool-free review before completion
    #[arg(long, global = true)]
    final_review: bool,
    /// Request an advisory review every N main steps
    #[arg(long, global = true)]
    review_every: Option<NonZeroUsize>,
    /// Total independent reviews across resumes (default 10)
    #[arg(long, global = true)]
    max_reviews: Option<NonZeroUsize>,
    /// Use this model instead of the configured default
    #[arg(long, global = true, id = "goal_model")]
    model: Option<String>,
    /// Include trusted repository instructions
    #[arg(long, global = true, id = "goal_trust")]
    trust_project: bool,
    /// JSONL when executing, one JSON object for queries or commands
    #[arg(long, global = true, id = "goal_json")]
    json: bool,
    /// Read control messages from stdin during execution
    #[arg(long, global = true, id = "goal_control", requires = "goal_json")]
    pub control: bool,
    /// Idempotency key for a control, or select a receipt in status
    #[arg(long, global = true)]
    command_id: Option<String>,
}
#[derive(Subcommand)]
enum Action {
    /// Inspect the current checkpoint and control receipts
    Status { id: String },
    /// Move an inactive goal and its session to the session trash
    Rm {
        id: String,
        /// Confirm removal of both records
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Ask the running goal to reconsider before the next operation
    Steer { id: String, text: String },
    /// Request an independent direction check
    Review { id: String },
    /// Pause before the next operation
    Pause { id: String },
    /// Interrupt the foreground execution
    Cancel { id: String },
    /// Reopen the bound session or release an online pause
    Resume {
        id: String,
        /// Confirm you inspected partial changes and external effects
        #[arg(long)]
        ack_interrupted: bool,
    },
}
fn show(text: &str) {
    if tui::active() {
        tui::notice(text, Dim);
    } else {
        println!("{}", clean(text));
    }
}
fn status(id: &str, json: bool, command: Option<&str>) -> Result<()> {
    let s = goal::inspect(id)?;
    if let Some(key) = command {
        show(
            &s.receipts
                .get(key)
                .context("unknown command ID")?
                .to_string(),
        );
    } else if json {
        show(&serde_json::to_string(&s)?);
    } else {
        show(&format!(
            "{}\n{}\nSession {}",
            s.line(),
            s.goal,
            s.session_id
        ));
        if !s.summary.is_empty() {
            show(&s.summary);
        }
        if s.check_passed == Some(false) {
            show(&format!("Controller check failed: {}", s.check_output));
        }
        if s.needs_ack {
            show("Inspect partial effects before using --ack-interrupted");
        }
    }
    Ok(())
}
impl Options {
    pub(super) fn stream(&self) -> bool {
        self.json
            && matches!(self.action, None | Some(Action::Resume { .. }))
            && self.command_id.is_none()
    }
    pub(super) async fn run(self) -> Result<()> {
        ensure!(
            self.action.is_none() || self.text.is_none(),
            "expected a goal or a subcommand"
        );
        ensure!(
            !self.control || self.stream(),
            "--control requires a JSON goal execution"
        );
        let request = match &self.action {
            Some(Action::Status { id }) => {
                return status(id, self.json, self.command_id.as_deref());
            }
            Some(Action::Rm { id, yes }) => {
                ensure!(*yes && self.command_id.is_none(), "use goal rm ID --yes");
                let sid = goal::remove(id)?;
                if self.json {
                    show(
                        &serde_json::json!({"id":id,"session_id":sid,"status":"trashed"})
                            .to_string(),
                    );
                } else {
                    show(&format!(
                        "Moved goal {id} to trash; restore with novi sessions restore {sid}"
                    ));
                }
                return Ok(());
            }
            Some(Action::Pause { id }) => Some((id, "pause", None)),
            Some(Action::Cancel { id }) => Some((id, "cancel", None)),
            Some(Action::Steer { id, text }) => Some((id, "steer", Some(text.clone()))),
            Some(Action::Review { id }) => Some((id, "review", None)),
            Some(Action::Resume { id, .. }) if self.command_id.is_some() => {
                Some((id, "resume", None))
            }
            _ => None,
        };
        if let Some((id, action, text)) = request {
            let ack = goal::deliver(id, Command::new(action, self.command_id, text)?)?;
            show(&ack.to_string());
            return Ok(());
        }
        ensure!(
            self.command_id.is_none(),
            "--command-id requires a goal control"
        );
        if let Some(path) = &self.policy {
            policy::load(path).context("invalid policy")?;
        }
        let mut cfg = Config::load()?;
        if let Some(model) = &self.model {
            cfg.select(model)?;
        }
        let project = Project::load(self.trust_project)?;
        self.start(cfg, &project, Ui::new(Default::default())).await
    }
    async fn start(self, mut cfg: Config, project: &Project, ui: Ui) -> Result<()> {
        let cwd = env::current_dir()?.canonicalize()?;
        let root = goal::root()?;
        ensure!(
            !root.starts_with(&cwd),
            "set NOVI_HOME outside the workspace for goal mode"
        );
        let locks = session::directory(root.join("locks"))?;
        let path = session::directory(locks.join(format!(
            "{:x}",
            Sha256::digest(project.root.as_os_str().as_encoded_bytes())
        )))?;
        let _workspace =
            session::try_lock(&path)?.context("another goal is running in this project")?;
        if let Some(cmd) = &self.check {
            ensure!(
                !cmd.trim().is_empty()
                    && !cmd.contains('\0')
                    && policy::allows("bash")
                    && policy::command_allowed(cmd),
                "--check requires an authorized Bash command"
            );
        }
        RunCost::new(self.max_cost_usd)?;
        let check_digest = self
            .check
            .as_ref()
            .map(|s| format!("{:x}", Sha256::digest(s)));
        let policy = policy::binding().map(|(path, digest)| (path.to_owned(), digest.to_owned()));
        let (dir, lock, mut state, session, input) = if let Some(Action::Resume {
            id,
            ack_interrupted,
        }) = self.action
        {
            let dir = goal::directory(&id)?;
            let lock = session::try_lock(&dir)?
                .context("goal busy; for an online pause use resume ID --command-id KEY")?;
            let mut s = State::load(&dir)?;
            ensure!(s.binding == cfg.binding, "goal connection changed");
            ensure!(
                s.policy == policy && s.trusted == project.trusted,
                "resume requires the original --policy and project trust"
            );
            ensure!(
                s.check_digest == check_digest,
                "resume requires original --check"
            );
            ensure!(s.status != Status::Completed, "goal already completed");
            s.interrupted(&dir)?;
            ensure!(
                !s.needs_ack || ack_interrupted,
                "inspect partial changes and external effects before resuming with --ack-interrupted"
            );
            let session = Session::open(&s.session_id)?;
            ensure!(
                session.info.id == s.session_id
                    && session.info.goal_id.as_ref() == Some(&id)
                    && session.info.remote.is_none(),
                "goal session mismatch"
            );
            session.check_recovery()?;
            ensure!(
                session.info.turns as usize >= s.requests,
                "goal request count regressed"
            );
            s.requests = session.info.turns as usize;
            s.cost_usd = session.info.cost_usd;
            if s.reason == "no_action" {
                s.no_action = 0;
            }
            if s.reason == "check_failed" {
                s.failed_checks = 0;
            }
            if s.reason == "review" {
                s.repeated = 0;
            }
            let input = format!(
                "[harness] Resume the same goal. Inspect current state; do not repeat completed or uncertain operations. Previous stop: {} {}",
                s.reason, s.summary
            );
            s.summary.clear();
            s.reason.clear();
            s.checking = false;
            s.needs_ack = false;
            (dir, lock, s, session, input)
        } else {
            let mut text = self.text.context("expected a quoted goal")?;
            ensure!(
                !text.trim().is_empty() && text.len() <= 32768,
                "expected a goal of 1..32768 bytes"
            );
            if let Some(key) = &cfg.key {
                text = text.replace(key, "[redacted]");
            }
            text = bash::redact_output(&text);
            let tmp = tempfile::Builder::new()
                .prefix("")
                .rand_bytes(10)
                .tempdir_in(root)?;
            let id = tmp
                .path()
                .file_name()
                .and_then(|s| s.to_str())
                .context("invalid goal ID")?
                .to_owned();
            let lock = session::try_lock(tmp.path())?.context("goal busy")?;
            let mut session = Session::reserve(false)?;
            session.info.goal_id = Some(id.clone());
            let state = State {
                id,
                session_id: session.info.id.clone(),
                cwd,
                binding: cfg.binding.clone(),
                policy,
                trusted: project.trusted,
                goal: text.clone(),
                check_digest,
                max_runtime: 7200,
                max_reviews: 10,
                max_turns: match self.max_turns {
                    Some(n) => n.get(),
                    None => super::max_turns()?,
                },
                max_cost_usd: None,
                final_review: false,
                review_every: None,
                cost_usd: Some(0.),
                ..Default::default()
            };
            (tmp.keep(), lock, state, session, text)
        };
        if let Some(n) = self.max_runtime {
            state.max_runtime = n.get();
        }
        if let Some(n) = self.max_turns {
            state.max_turns = n.get();
        }
        if let Some(cap) = self.max_cost_usd {
            state.max_cost_usd = Some(cap);
        }
        if let Some(n) = self.review_every {
            state.review_every = Some(n.get());
        }
        state.final_review |= self.final_review;
        if let Some(n) = self.max_reviews {
            ensure!(
                n.get() >= state.reviews,
                "--max-reviews below consumed reviews"
            );
            state.max_reviews = n.get();
        }
        ensure!(
            !state.final_review || state.reviews < state.max_reviews,
            "raise total --max-reviews for required final review"
        );
        let remaining = Duration::from_secs(state.max_runtime).saturating_sub(state.elapsed);
        ensure!(
            !remaining.is_zero(),
            "goal budget exhausted; raise total --max-runtime"
        );
        ensure!(
            state.requests < state.max_turns,
            "goal budget exhausted; raise total --max-turns"
        );
        // This session belongs exclusively to the goal. Its durable total covers every run.
        if let Some(cap) = state.max_cost_usd {
            cfg.max_cost_usd = Some(cfg.max_cost_usd.map_or(cap, |v| cap.min(v)));
        }
        state.max_cost_usd = cfg.max_cost_usd;
        session.info.check_cost(cfg.max_cost_usd)?;
        cfg.progress_updates = Some(false);
        cfg.steering = Some(false);
        if !cfg.hooks.post_turn.is_empty() {
            tui::notice("Goal disables post_turn hooks after acceptance", Dim);
            cfg.hooks.post_turn.clear();
        }
        let input = input.as_str();
        let mut agent = Agent::new(session, cfg, false, false, state.max_turns, ui, project)?;
        let clock = Instant::now();
        let previous = state.elapsed;
        let timer = dir.join("runtime.json");
        let reserve = || {
            session::write(
                &timer,
                &serde_json::to_vec(
                    &(previous + (clock.elapsed() + Duration::from_secs(5)).min(remaining)),
                )?,
            )
        };
        reserve()?;
        state.status = Status::Running;
        let mut goal = Goal {
            dir,
            state,
            check: self.check,
            clock,
            online: self.control,
            _lock: lock,
        };
        goal.save()?;
        let id = &goal.state.id;
        tui::notice(&format!("Goal {id} · status: novi goal status {id}"), Dim);
        tui::goal::begin(&goal.state);
        let control_dir = goal.dir.clone();
        agent.attach_goal(goal)?;
        #[cfg(unix)]
        let broker =
            crate::extensions::mcp::acp::Broker::default().with_globals(&agent.session.info)?;
        let mut cancel = None;
        let outcome = tokio::time::timeout(remaining, async {
            let mut tick = tokio::time::interval(Duration::from_millis(100));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last = Instant::now();
            let task = agent.submit(input.into());
            #[cfg(unix)]
            let task = broker.during(task);
            let mut task = Box::pin(task);
            loop {
                tokio::select! {
                    biased;
                    _ = tick.tick() => {
                        if last.elapsed() >= Duration::from_secs(4) {
                            reserve()?;
                            last = Instant::now();
                        }
                        if let Some(cmd) = goal::cancellation(&control_dir)? {
                            cancel = Some(cmd);
                            return Ok(());
                        }
                    },
                    result = &mut task => return result,
                }
            }
        })
        .await;
        let goal = agent.goal.as_mut().context("missing goal")?;
        let result = match outcome {
            Err(_) => {
                goal.stop(&agent.session, "time_limit", true)?;
                Err(anyhow::anyhow!(
                    "max-runtime reached; inspect partial effects"
                ))
            }
            Ok(Err(e)) => {
                let reason = match e.downcast_ref::<Limit>() {
                    Some(Limit::Turns(_)) => "turn_limit",
                    Some(_) => "cost_limit",
                    None if goal.state.checking => "unknown_result",
                    _ => "execution_error",
                };
                goal.stop(&agent.session, reason, !e.is::<Limit>())?;
                Err(e)
            }
            Ok(Ok(())) => {
                if let Some(cmd) = cancel {
                    goal.cancel(&cmd, &agent.session)
                } else {
                    Ok(())
                }
            }
        };
        let s = &goal.state;
        tui::notice(&s.line(), Dim);
        if events::active() {
            events::goal_result(s)?;
        }
        if tui::active() && s.status == Status::Blocked {
            tui::goal::blocked(&s.id, &s.stats(), &s.summary);
            return Ok(());
        }
        result?;
        ensure!(
            s.status == Status::Completed,
            "goal ended without acceptance"
        );
        if s.check_digest.is_none() && !s.final_review {
            tui::notice(
                "Model declared completion; no independent acceptance check configured",
                Dim,
            );
        }
        if tui::active() {
            tui::reply(&clean(&s.summary));
        } else if !events::active() {
            show(&s.summary);
        }
        Ok(())
    }
}

pub(super) async fn interactive(console: &mut Console, arg: &str) -> Result<()> {
    ensure!(
        console.terminal && console.workspace().is_none_or(|w| !w.active),
        "/goal requires a local terminal"
    );
    if let Some(id) = arg.strip_prefix("status ") {
        return status(id.trim(), false, None);
    }
    ensure!(
        !arg.is_empty(),
        "usage: /goal TEXT | /goal status ID | /goal resume ID"
    );
    ensure!(
        !console.ask,
        "use novi goal --policy FILE for restricted goals; --ask cannot run unattended"
    );
    let mut options = Options::default();
    if let Some(id) = arg.strip_prefix("resume ") {
        options.action = Some(Action::Resume {
            id: id.trim().into(),
            ack_interrupted: false,
        });
    } else {
        options.text = Some(arg.to_owned());
    }
    let cfg = console.current_config()?;
    let question = format!(
        "Run independent goal in {:?} with file changes and unsandboxed Bash? Model charges apply. Esc interrupts. [y/N]",
        env::current_dir()?
    );
    ensure!(bash::confirm_message(question).await?, "cancelled");
    tui::goal::starting();
    tui::work(
        true,
        Box::pin(options.start(cfg, &console.project, console.ui)),
    )
    .await
}
