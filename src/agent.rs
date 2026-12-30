//! One task loop shared by interactive, print, ACP and controller sessions.
mod budget;
mod context;
pub(crate) mod goal;
mod input;
mod interactive;
mod output;
pub(crate) mod progress;
mod recovery;
mod request;
pub(crate) mod tools;

use crate::{
    cli::events, config::Config, model::Model, session::Session, style::Ui, transcript::message,
    tui,
};
use anyhow::{Context, Result, bail, ensure};
pub use budget::{Limit, RunCost};
pub(crate) use input::TaskInput;
pub use recovery::failure_status;
use request::{Requests, Step};
use serde_json::json;
use std::{collections::HashSet, time::Instant};

pub struct Agent {
    pub model: Model,
    pub(crate) goal: Option<Box<goal::Goal>>,
    initial_context: Option<String>,
    warned: bool,
    title_candidate: bool,
    pending_title: Option<(String, String)>,
    turn_started: Option<Instant>,
    pub ui: Ui,
    context_estimate: Option<u64>,
    pub session: Session,
    ask: bool,
    terminal: bool,
    max_turns: usize,
    run_remaining: usize,
    start: Instant,
    seen: HashSet<String>,
    versions: tools::Versions,
    skill_paths: std::sync::Arc<[std::path::PathBuf]>,
    turn_skills: Vec<std::path::PathBuf>,
}

// The outer SIGINT handler drops the entire driver, including all ACP turns.
// Save under the session lock even when async finish_turn cannot run.
impl Drop for Agent {
    fn drop(&mut self) {
        if self.turn_started.is_some() {
            self.session.info.status = Some("interrupted".into());
            events::usage(&self.session.info);
            if let Err(err) = self.session.save_info() {
                tui::line!("novi: could not save interrupted session: {err}");
            }
        }
    }
}

impl Agent {
    pub fn new(
        mut session: Session,
        config: Config,
        ask: bool,
        terminal: bool,
        max_turns: usize,
        ui: Ui,
        project: &crate::project::Project,
    ) -> Result<Self> {
        session.check_cwd()?;
        session.recover()?;
        if session.info.status.as_deref() == Some("running") {
            session.info.status = Some("interrupted".into());
        }
        let transcript = &session.transcript;
        let seen = session.seen_calls()?;
        let model = Model::new(
            config,
            transcript
                .path()
                .to_str()
                .context("session path isn't UTF-8")?,
            session.info.interactive == Some(true),
        )?;
        let initial_context = if session.info.ssh().is_some() {
            None
        } else if session.info.turns == 0 && transcript.items().is_empty() {
            Some(project.context_block()?)
        } else if !session.info.acp_mcp_names.is_empty() {
            Some(format!(
                "<context>\nMCP connections refreshed. This replaces the earlier list.\n{}\n</context>\n\n",
                project.mcp_note()
            ))
        } else {
            None
        };
        if ui.live && !tui::active() {
            ui.notice(&format!(
                "{} · session {}",
                model.config.model, session.info.id
            ));
        } else if !ui.live {
            tui::line!(
                "model: {} | session: {}",
                crate::style::single(&model.config.model),
                transcript.path().display()
            );
        }
        if session.info.model != model.config.model
            || session
                .info
                .selection
                .as_ref()
                .is_some_and(|s| s.provider != model.config.provider.name())
        {
            session.info.clear_context_usage();
        }
        let resumed = !session.reserved();
        session.initialize()?;
        events::session(&session, &model, resumed)?;
        let mut agent = Self {
            model,
            goal: None,
            initial_context,
            run_remaining: max_turns,
            warned: false,
            title_candidate: session.info.title.is_empty(),
            pending_title: None,
            turn_started: None,
            ui,
            context_estimate: None,
            session,
            ask,
            terminal,
            max_turns,
            start: Instant::now(),
            seen,
            versions: tools::Versions::new(),
            skill_paths: project.skill_paths(),
            turn_skills: Vec::new(),
        };
        tui::session_status(&agent.session.info, &agent.model.config);
        agent.estimate_context(false, false)?;
        Ok(agent)
    }

    pub async fn submit(&mut self, input: TaskInput<'_>) -> Result<()> {
        let steps = self.run_remaining;
        ensure!(steps > 0, Limit::Turns(self.max_turns));
        self.turn_started = Some(Instant::now());
        self.session.info.status = Some("running".into());
        self.session.info.run_id = events::run_id();
        if self.session.info.run_id.is_some() {
            self.session.save_info()?;
            events::stage("starting_hooks")?;
        }
        self.refresh_status();
        self.session
            .notify_start(Some(&self.model.config.hooks))
            .await?;
        let result = tui::during(
            self.ask,
            self.model.config.key.clone(),
            self.model.config.tool_output_max_chars,
            Box::pin(self.turn(input, steps)),
        )
        .await;
        let status = match &result {
            Ok(()) if self.terminal => "replied",
            Ok(()) => "done",
            Err(e) => failure_status(e),
        };
        events::usage(&self.session.info);
        let failed_at = events::phase();
        self.finish_turn(status).await?;
        if result.is_err() {
            events::failure_phase(failed_at);
        }
        result
    }

    pub async fn finish_turn(&mut self, status: &str) -> Result<()> {
        let Some(started) = self.turn_started else {
            return Ok(());
        };
        let ok = matches!(status, "done" | "replied");
        let hooks = &self.model.config.hooks.post_turn;
        if !hooks.is_empty() {
            events::stage("finishing_hooks")?;
            let payload = json!({
                "event":"post_turn", "session":self.session.info.id, "cwd":self.session.info.cwd,
                "ok":ok, "status":status, "elapsed_s":started.elapsed().as_secs_f64()
            });
            crate::extensions::notify(hooks, payload).await;
        }
        if ok && self.session.info.run_id.is_some() {
            events::stage("finishing")?;
        }
        self.session.info.status = Some(if ok { "idle" } else { status }.into());
        self.session.save_info()?;
        self.turn_started = None;
        self.refresh_status();
        Ok(())
    }

    async fn turn(&mut self, input: TaskInput<'_>, steps: usize) -> Result<()> {
        self.start_task(&input)?;
        let started = Instant::now();
        let mut remaining = steps;
        let mut empty = 0;
        let mut requests = Requests::default();
        let mut progress = self
            .model
            .config
            .progress_updates
            .unwrap_or_default()
            .then(|| progress::Progress::new(started));
        // A pause or steering command may arrive during the last tool batch.
        // Commit it before reporting exhaustion, without buying another call.
        while remaining > 0 || self.goal.is_some() {
            events::boundary().await?;
            if self.goal.is_some() {
                Box::pin(self.goal_boundary(&mut remaining)).await?;
                ensure!(remaining > 0, Limit::Turns(self.max_turns));
            }
            self.check_budget()?;
            // Follow-ups belong at a step boundary, never inside a tool batch or forced retry.
            if self.goal.is_none() && remaining < steps && requests.accepts_followups() {
                self.receive_followups()?;
            }
            self.prepare_context().await?;
            let Some(Step {
                mut turn,
                mut output,
                status,
                steered,
                cache,
            }) = Box::pin(requests.next(self, &mut remaining, progress.as_mut())).await?
            else {
                continue;
            };
            events::boundary().await?;
            let done = turn.calls.is_empty() && !turn.incomplete;
            if done && turn.reply.trim().is_empty() {
                if !steered.is_empty() {
                    self.session.append(turn.items)?;
                    self.acknowledge_steering(&steered);
                }
                empty += 1;
                if let Some(goal) = &self.goal {
                    if remaining > 0 {
                        tokio::select! {
                            biased;
                            pending = goal.wait_for_control() => pending?,
                            retry = output::empty_retry(self.ui, empty, empty - 1 + remaining) => retry?,
                        }
                    }
                } else {
                    ensure!(empty < 3, "model returned 3 empty responses");
                    if remaining > 0 {
                        output::empty_retry(self.ui, empty, 2).await?;
                    }
                }
                continue;
            }
            empty = 0;
            if let Some(p) = &mut progress {
                p.observe(&turn.reply);
            }
            if !done || self.goal.is_some() {
                output.intermediate(&turn.reply)?;
            }
            let tools = !turn.calls.is_empty();
            let signal = if tools {
                Box::pin(self.run_tools(&mut turn, cache, &steered, &mut remaining)).await?
            } else {
                None
            };
            if done && self.goal.is_some() {
                turn.items.push(message("developer", goal::CONTINUE));
            }
            if turn.incomplete {
                turn.items.push(message(
                    "developer",
                    "[harness] Response cut off. No tools ran. Continue.",
                ));
            }
            turn.items.push(message("developer", &status));
            self.session.append(turn.items)?;
            if !tools {
                self.acknowledge_steering(&steered);
            }
            self.estimate_context(true, true)?;
            if tools {
                self.session.finish_tools()?;
            }
            if self.goal.is_some() {
                output.finish(self, None, &status, started)?;
                if Box::pin(self.goal_step(signal, done, &mut remaining)).await? {
                    return Ok(());
                }
                continue;
            }
            output.finish(self, done.then_some(turn.reply.as_str()), &status, started)?;
            if done {
                // Follow-ups accepted via --control share the original limit, including compactions.
                if events::shared_budget() {
                    self.run_remaining -= steps - remaining;
                }
                self.session.event(
                    "receipt",
                    &format!("✓ Done in {:.1}s", started.elapsed().as_secs_f64()),
                );
                self.schedule_title(input.text, &turn.reply, remaining);
                return Ok(());
            }
        }
        bail!(Limit::Turns(self.max_turns))
    }
}
