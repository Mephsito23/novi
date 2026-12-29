pub(crate) mod progress;
pub(crate) mod tools;
use crate::{
    bash,
    cli::events,
    compaction,
    config::{Config, model_label},
    model::{ApiError, Model, Rejection},
    session::Session,
    style::Ui,
    transcript::message,
    ui::{Footer, Preview},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

// Convert at the provider/JSON boundary. Never accumulate binary fractions.
const SCALE: f64 = 1_000_000_000.;
fn nanos(usd: f64) -> Option<u64> {
    let n = (usd * SCALE).round();
    (usd >= 0. && n < u64::MAX as f64).then(|| (n as u64).max(u64::from(usd > 0.)))
}
fn dollars(n: u64) -> f64 {
    n as f64 / SCALE
}
#[derive(Debug)]
pub enum Limit {
    InvalidBudget,
    UnknownCost,
    Cost(u64),
    Turns(usize),
}
impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidBudget => f.write_str(
                "invalid max-cost-usd: expected a positive amount of at least 0.000000001 USD",
            ),
            Self::UnknownCost => {
                f.write_str("Cannot enforce max_cost_usd: past spending is unknown")
            }
            Self::Cost(cap) => write!(f, "max_cost_usd={} reached", dollars(*cap)),
            Self::Turns(cap) => write!(f, "max_turns={cap} reached"),
        }
    }
}
impl std::error::Error for Limit {}
#[derive(Clone)]
pub struct RunCost {
    spent: Option<u64>,
    cap: Option<u64>,
}
impl Default for RunCost {
    fn default() -> Self {
        Self {
            spent: Some(0),
            cap: None,
        }
    }
}
impl RunCost {
    pub fn new(limit: Option<f64>) -> Result<Self> {
        let cap = limit
            .map(|v| {
                nanos(v)
                    .filter(|_| v >= 1. / SCALE)
                    .context(Limit::InvalidBudget)
            })
            .transpose()?;
        Ok(Self {
            cap,
            ..Default::default()
        })
    }
    pub fn usd(&self) -> Option<f64> {
        self.spent.map(dollars)
    }
}
impl crate::session::Info {
    pub fn check_cost(&self, session_limit: Option<f64>) -> Result<()> {
        let session_cap = session_limit
            .map(|v| nanos(v).context(Limit::InvalidBudget))
            .transpose()?;
        for (cost, limit) in [
            (self.cost_usd.and_then(nanos), session_cap),
            (self.run_cost.spent, self.run_cost.cap),
        ] {
            if let Some(cap) = limit {
                let spent = cost.context(Limit::UnknownCost)?;
                ensure!(spent < cap, Limit::Cost(cap));
            }
        }
        Ok(())
    }
    pub fn can_refresh(&self, session_limit: Option<f64>, estimate: f64) -> bool {
        let Some(extra) = nanos(estimate) else {
            return false;
        };
        let fits = |cost: Option<u64>, cap: u64| {
            cost.and_then(|v| v.checked_add(extra))
                .is_some_and(|n| n <= cap)
        };
        session_limit
            .is_none_or(|v| nanos(v).is_some_and(|cap| fits(self.cost_usd.and_then(nanos), cap)))
            && self
                .run_cost
                .cap
                .is_none_or(|cap| fits(self.run_cost.spent, cap))
    }
}
pub fn failure_status(err: &anyhow::Error) -> &'static str {
    if let Some(limit) = err.downcast_ref::<Limit>() {
        return match limit {
            Limit::Turns(_) => "stopped_max_turns",
            Limit::UnknownCost | Limit::Cost(_) => "stopped_max_cost",
            Limit::InvalidBudget => "error",
        };
    }
    match err.downcast_ref::<ApiError>().map(|e| e.kind) {
        Some(Rejection::UsageLimit) => "stopped_usage_limit",
        Some(Rejection::ContextFull) => "context_full",
        Some(_) => "error",
        _ => "error",
    }
}

#[derive(Default)]
struct Repairs {
    tools: bool,
    reasoning: bool,
    images: bool,
}

impl Repairs {
    // Each category gets at most one repair per user turn. The caller retries
    // only when something actually changed and a request is still available.
    fn apply(
        &mut self,
        api: &ApiError,
        history: &mut crate::transcript::Transcript,
        ongoing: &mut std::collections::BTreeMap<String, Value>,
    ) -> Result<Option<(&'static str, String)>> {
        let (event, note) = if api.rejects_edit() && history.revert()? {
            (
                "context_edit",
                "Service rejected context edit · restored previous context".to_owned(),
            )
        } else {
            match api.kind {
                Rejection::ToolPairs if !self.tools => {
                    let Some((added, removed)) = history.repair_tool_pairs()? else {
                        return Ok(None);
                    };
                    self.tools = true;
                    (
                        "tool_result_repair",
                        format!(
                            "Repaired tool history · {added} missing results marked unknown · {removed} orphan results omitted · no commands rerun"
                        ),
                    )
                }
                Rejection::Reasoning if !self.reasoning => {
                    let stripped = history.strip_rejected_reasoning()?;
                    if !stripped && ongoing.is_empty() {
                        return Ok(None);
                    }
                    ongoing.clear();
                    self.reasoning = true;
                    (
                        "reasoning_strip",
                        "Omitted rejected reasoning · kept messages and tool results".to_owned(),
                    )
                }
                Rejection::Image if !self.images && history.strip_rejected_images()? => {
                    self.images = true;
                    ("image_strip", "Service rejected image input · omitted images from context · snapshots kept".to_owned())
                }
                _ => return Ok(None),
            }
        };
        Ok(Some((event, note)))
    }
}

struct Compacted {
    before: u64,
    items: Vec<Value>,
}

pub struct Agent {
    pub model: Model,
    initial_context: Option<String>,
    warned: bool,
    title_candidate: bool,
    pending_title: Option<(String, String)>,
    turn_started: Option<Instant>,
    pub ui: Ui,
    context_estimate: Option<u64>,
    pub session: Session,
    yes: bool,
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
                crate::tui::line!("novi: could not save interrupted session: {err}");
            }
        }
    }
}

impl Agent {
    pub fn new(
        mut session: Session,
        config: Config,
        yes: bool,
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
        if ui.live && !crate::tui::active() {
            ui.notice(&format!(
                "{} · session {}",
                model.config.model, session.info.id
            ));
        } else if !ui.live {
            crate::tui::line!(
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
            initial_context,
            run_remaining: max_turns,
            warned: false,
            title_candidate: session.info.title.is_empty(),
            pending_title: None,
            turn_started: None,
            ui,
            context_estimate: None,
            session,
            yes,
            terminal,
            max_turns,
            start: Instant::now(),
            seen,
            versions: tools::Versions::new(),
            skill_paths: project.skill_paths(),
            turn_skills: Vec::new(),
        };
        crate::tui::session_status(&agent.session.info, &agent.model.config);
        agent.estimate_context(false, false)?;
        Ok(agent)
    }

    fn check_budget(&self) -> Result<()> {
        self.session.info.check_cost(self.model.config.max_cost_usd)
    }
    pub async fn title_while_idle(&mut self) {
        let Some((asked, said)) = self.pending_title.take() else {
            return;
        };
        let request = self.model.title(&asked, &said);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            self.session
                .info
                .during_request(&self.session.transcript.dir, request),
        )
        .await;
        if let Ok(Ok(response)) = result {
            self.account(&response.usage);
            if let Ok(turn) = response.digest(&mut HashSet::new())
                && turn.calls.is_empty()
                && !turn.incomplete
                && !turn.reply.trim().is_empty()
            {
                let name = self.model.redact(turn.reply);
                match self.session.rename(&name) {
                    Ok(()) => {
                        self.ui
                            .notice(&format!("Session title: {}", self.session.info.title));
                        crate::tui::usage(self.footer());
                        return;
                    }
                    Err(err) => self.ui.notice(&format!("Title not saved: {err}")),
                }
            }
        }
        if let Err(err) = self.session.save_info() {
            self.ui.notice(&format!("Title usage not saved: {err}"));
        }
        crate::tui::usage(self.footer());
    }
    pub fn switch_model(&mut self, mut cfg: Config) {
        cfg.progress_updates = self.model.config.progress_updates;
        if self.session.info.model != cfg.model || self.model.config.provider != cfg.provider {
            self.session.info.clear_context_usage();
            self.context_estimate = None;
            self.warned = false;
        }
        self.model.config = cfg;
    }
    pub fn keep_interrupted(&mut self) -> Result<()> {
        let partial = crate::tui::interrupted();
        if partial.trim().is_empty() {
            return Ok(());
        }
        let partial = self.model.redact(partial);
        self.session.append(vec![json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":format!("{partial}\n[interrupted]")} ]})])
    }
    pub fn workspace_changed(&mut self) {
        self.versions.clear();
        self.initial_context = None;
    }

    pub async fn shell(&mut self, cmd: &str) -> Result<()> {
        let out = self
            .ui
            .activity("Running Bash")
            .wait(bash::execute(
                cmd,
                Some(&self.session.transcript.dir),
                120,
                self.model.config.key.as_deref(),
                self.session.info.ssh(),
            ))
            .await?;
        let cmd = self.model.redact(cmd.to_owned());
        let out = self.model.redact(out);
        let file = bash::archive(&self.session.transcript.dir, &out);
        if self.ui.live && !crate::tui::active() {
            self.ui.result(&out, None);
        } else {
            crate::tui::shell_output(out.clone());
        }
        self.session.start(
            &format!(
                "I ran this command myself:\n$ {cmd}\n{}",
                bash::truncate_middle(
                    out,
                    self.model.config.tool_output_max_chars,
                    file.as_deref()
                )
            ),
            &self.model,
            &crate::tui::Draft::shared(String::new()),
            None,
            || Ok(()),
        )?;
        self.ui
            .notice("The model will see the output with your next message");
        Ok(())
    }
    pub fn estimate_context(&mut self, by_model: bool, record: bool) -> Result<()> {
        let Some((old, new)) = self.session.transcript.take_edit() else {
            return Ok(());
        };

        let label = if by_model {
            "Model edited context"
        } else {
            "You edited context"
        };
        let mut note = format!("{label} · {} → {} items", old.items, new.items);
        if old.images != new.images {
            note += &format!(" · images {} → {}", old.images, new.images);
        }
        let before = self
            .context_estimate
            .or(self.session.info.last_context_tokens)
            .filter(|&n| n > 0);
        let estimate = self.context_tokens();
        let inspect_images = events::active() || crate::tui::active();
        let viewed = if by_model && new.images > 0 && inspect_images {
            self.session.transcript.viewed_images(old.items, new.items)
        } else {
            None
        };
        if events::active() {
            events::emit(
                json!({"type":"context_edit","when":if by_model {"mid-turn"}else{"between turns"},
                "before":old.items,"after":new.items,"bytes_before":old.bytes,"bytes_after":new.bytes,
                "tokens_before":before,"tokens_after_est":estimate,
                "images_before":old.images,"images_after":new.images,"viewed":viewed}),
            )?;
        }
        self.context_estimate = Some(estimate);
        crate::tui::usage(self.footer());
        let mut displayed = false;
        if let Some(before) = before {
            note += &format!(
                " · {before} → ≈{estimate} tokens ({:+} · {:+.1}%)",
                estimate as i128 - before as i128,
                100. * (estimate as f64 / before as f64 - 1.)
            );
            if viewed.is_none()
                && let Some(window) = self.model.config.context_window
            {
                displayed = crate::tui::context_change(
                    before,
                    estimate,
                    window,
                    by_model,
                    new.images as i64 - old.images as i64,
                );
            }
        }
        if record && let Err(err) = self.session.record_edit(&note) {
            self.ui.notice(&format!("Could not save edit count: {err}"));
        }
        if self.ui.live && !displayed {
            self.ui.notice(&note);
        }
        Ok(())
    }

    pub fn footer(&self) -> Footer {
        let cfg = &self.model.config;
        Footer {
            model: model_label(&cfg.model, cfg.reasoning_effort.as_deref()),
            context: self
                .context_estimate
                .or(self.session.info.last_context_tokens),
            estimated: self.context_estimate.is_some(),
            bar: cfg.context_bar,
            window: cfg.context_window,
            cost: self.session.info.cost_usd,
        }
    }

    pub async fn submit(&mut self, task: &str, draft: &crate::tui::Draft) -> Result<()> {
        self.turn_started = Some(Instant::now());
        self.session.info.status = Some("running".into());
        self.session.info.run_id = events::run_id();
        if self.session.info.run_id.is_some() {
            self.session.save_info()?;
            events::stage("starting_hooks")?;
        }
        crate::tui::session_status(&self.session.info, &self.model.config);
        crate::tui::refresh_footer();
        self.session
            .notify_start(Some(&self.model.config.hooks))
            .await?;
        let result = crate::tui::during(
            self.yes,
            self.model.config.key.clone(),
            self.model.config.tool_output_max_chars,
            Box::pin(self.turn(task, draft)),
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
        if !self.model.config.hooks.post_turn.is_empty() {
            events::stage("finishing_hooks")?;
        }
        let payload = json!({
            "event":"post_turn", "session":self.session.info.id, "cwd":self.session.info.cwd,
            "ok":ok, "status":status, "elapsed_s":started.elapsed().as_secs_f64()
        });
        crate::extensions::notify(&self.model.config.hooks.post_turn, payload).await;
        if ok && self.session.info.run_id.is_some() {
            events::stage("finishing")?;
        }
        self.session.info.status = Some(if ok { "idle" } else { status }.into());
        self.session.save_info()?;
        self.turn_started = None;
        crate::tui::session_status(&self.session.info, &self.model.config);
        crate::tui::refresh_footer();
        Ok(())
    }
    async fn request_step(
        &mut self,
        compacted: Option<&[Value]>,
        ongoing: &mut std::collections::BTreeMap<String, Value>,
        remaining: &mut usize,
    ) -> Result<(crate::model::Response, Preview, events::Deltas)> {
        self.model.config.authorize().await?;
        self.session.info.turns = self.session.info.turns.saturating_add(1);
        crate::tui::session_status(&self.session.info, &self.model.config);
        *remaining -= 1;
        events::usage(&self.session.info);
        events::emit(json!({"type":"model_call","turn":self.session.info.turns}))?;
        let input = compacted.unwrap_or_else(|| self.session.transcript.items());
        let mut retries = crate::model::Retries::default();
        loop {
            let mut preview = Preview::new(self.ui, self.model.config.stream);
            let mut published = false;
            let activity = self.ui.activity("Thinking");
            let mut deltas = events::Deltas::default();
            let before_send = *remaining;
            let request = self.model.call(input, ongoing, remaining, |model, delta| {
                if matches!(delta, crate::model::Delta::Text(_)) {
                    activity.stop();
                }
                if events::active() {
                    deltas.push(model, delta)?;
                } else {
                    match delta {
                        crate::model::Delta::Reasoning(s) => crate::tui::summary(s, false),
                        crate::model::Delta::Text(text) => {
                            published |= !text.is_empty() && !crate::tui::active() && self.ui.tty;
                            preview.show(text)?;
                        }
                    }
                }
                Ok(())
            });
            let result = activity
                .wait(
                    self.session
                        .info
                        .during_request(&self.session.transcript.dir, request),
                )
                .await;
            self.session.info.turns = self
                .session
                .info
                .turns
                .saturating_add((before_send - *remaining) as u64);
            let err = match result {
                Ok(response) => return Ok((response, preview, deltas)),
                Err(err) => err,
            };
            if err.is::<crate::model::stream::Interrupted>() {
                crate::tui::session_status(&self.session.info, &self.model.config);
                crate::tui::usage(self.footer());
                if self.model.config.max_cost_usd.is_some()
                    || self.session.info.run_cost.cap.is_some()
                {
                    preview.close_line();
                    return Err(err.context(
                        "Stream interrupted · cost unknown, cannot enforce max_cost_usd",
                    ));
                }
                if published || deltas.published() {
                    preview.close_line();
                    return Err(
                        err.context("Stream interrupted after text was emitted · not replayed")
                    );
                }
            }
            if compacted.is_some()
                || *remaining == 0
                || !retries.backoff(&err, &self.model, self.ui).await?
            {
                preview.close_line();
                return Err(err);
            }
            *remaining -= 1;
            self.session.info.turns = self.session.info.turns.saturating_add(1);
        }
    }

    async fn turn(&mut self, task: &str, draft: &crate::tui::Draft) -> Result<()> {
        self.check_budget()?;
        ensure!(self.run_remaining > 0, Limit::Turns(self.max_turns));
        self.turn_skills.clone_from(&draft.skill_refs);
        let workspace = self.session.info.remote.as_ref().map(|remote| {
            let environment = if remote.active {
                let mode = if remote.portable {
                    " Portable mode: use read, edit, write, mkdir, move (requires exclusive rename), delete, search (Python regex), glob, view_image and bash directly. Search and glob do not honor .gitignore. No ast_search, symbols or n-prefixed Bash helpers."
                } else { "" };
                format!("Remote SSH workspace: {:?}. Project tools and Bash run there. Use project-relative paths, not ssh. Read referenced local SKILL.md files by their exact absolute paths in separate read calls. The session transcript, local MCP services and local skills are not available in remote Bash.{mode}", remote.label())
            } else {
                format!("SSH disconnected. All tools now run locally in {:?}.", self.session.info.cwd.as_deref().unwrap_or_else(|| std::path::Path::new(".")))
            };
            format!("<context>\n<environment>\n{environment} This replaces earlier workspace information.\n</environment>\n</context>\n\n")
        });
        self.session.start(
            &self.model.redact(task.to_owned()),
            &self.model,
            draft,
            self.initial_context.as_deref().or(workspace.as_deref()),
            || {
                if draft.queued {
                    events::applied(true)
                } else {
                    Ok(())
                }
            },
        )?;
        self.initial_context = None;
        crate::tui::usage(self.footer());
        let started = Instant::now();
        let mut empty = 0;
        let mut ongoing = std::collections::BTreeMap::new();
        let mut remaining = self.run_remaining;
        let initial_remaining = remaining;
        let mut forced = None;
        let mut progress = self
            .model
            .config
            .progress_updates
            .unwrap_or_default()
            .then(|| progress::Progress::new(started));
        let mut repaired = Repairs::default();
        let limit = self.model.config.image_limit;
        while remaining > 0 {
            events::boundary().await?;
            self.check_budget()?;
            // The next model step, never an unfinished tool batch, receives follow-ups.
            if forced.is_none() && remaining < initial_remaining {
                for item in crate::tui::queued() {
                    self.ui.user(item.display());
                    let mut line = item.draft;
                    line.queued = true;
                    self.turn_skills.extend_from_slice(&line.skill_refs);
                    for label in line.labels() {
                        self.ui.notice(&label);
                    }
                    self.session.start(
                        &self.model.redact(item.message),
                        &self.model,
                        &line,
                        None,
                        || events::applied(false),
                    )?;
                }
            }
            if let Some(note) = self.session.transcript.attach_local_images(limit).await? {
                self.session.event("view_image", &note);
                crate::tui::line!(" ├─ {note}");
            }
            self.estimate_context(false, true)?;
            let budget_before_compaction = remaining;
            let mut compacted = match forced.take() {
                Some(items) => Some(items),
                None => self.compact(false, &mut remaining).await?,
            };
            // Anthropic signs thinking against the pre-compaction prefix.
            if compacted.is_some()
                && self.model.config.provider == crate::config::Provider::Anthropic
            {
                ongoing.clear();
            }
            let summary_requested = remaining < budget_before_compaction;
            self.check_budget()?;
            if let Some(note) = progress.as_mut().and_then(|p| p.note(Instant::now())) {
                let item = message("developer", note);
                if let Some(summary) = &mut compacted {
                    summary.items.push(item);
                } else {
                    self.session.append(vec![item])?;
                }
            }
            // Keep the transport and tool futures off the CLI's nested async stack.
            let replacement = compacted.as_ref().map(|summary| summary.items.as_slice());
            let (mut response, mut preview, mut deltas) = match Box::pin(self.request_step(
                replacement,
                &mut ongoing,
                &mut remaining,
            ))
            .await
            {
                Ok(step) => step,
                Err(e) => {
                    if compacted.is_some() {
                        self.session.event(
                            "compaction_failed",
                            "Compacted request failed · original context retained",
                        );
                        let note =
                            if matches!(failure_status(&e), "context_full" | "stopped_usage_limit")
                            {
                                format!("compacted request failed; original context retained · {e}")
                            } else {
                                "compacted request failed; original context retained".into()
                            };
                        return Err(e.context(note));
                    }
                    let Some(api) = e.downcast_ref::<ApiError>() else {
                        return Err(e);
                    };
                    if api.kind == Rejection::ContextFull {
                        // Never pay twice for a summary or replay after a partial stream.
                        if !summary_requested && api.status.is_some() {
                            forced = self.compact(true, &mut remaining).await?;
                            if forced.is_some() {
                                continue;
                            }
                        }
                        return Err(e);
                    }
                    if remaining == 0 {
                        return Err(e);
                    }
                    let Some((event, note)) =
                        repaired.apply(api, &mut self.session.transcript, &mut ongoing)?
                    else {
                        return Err(e);
                    };
                    crate::tui::discard_attempt();
                    self.context_estimate = None;
                    crate::tui::usage(self.footer());
                    self.session.event(event, &note);
                    self.ui.notice(&note);
                    continue;
                }
            };
            crate::tui::committed();
            let used = input_tokens(&response.usage);
            let generated = response.usage["output_tokens"].as_u64();
            let high = self
                .model
                .config
                .context_window
                .is_some_and(|w| used as f64 / w as f64 >= 0.85);
            if high && !self.warned {
                self.ui
                    .notice("Context ≥85% · /context to edit or /new to start fresh");
            }
            self.warned = high;
            // The window-edge fallback needs the same measured prefix as a custom threshold.
            self.session.info.compaction_usage = (used > 0).then(|| {
                compaction::Usage::new(
                    &self.model.config.model,
                    &self.model.instructions,
                    replacement.unwrap_or_else(|| self.session.transcript.items()),
                    used,
                )
            });
            self.session.info.last_context_tokens = Some(used);
            self.session.info.last_cached_tokens =
                response.usage["input_tokens_details"]["cached_tokens"]
                    .as_u64()
                    .filter(|&cached| cached <= used);
            self.context_estimate = None;
            let steered = response.steered.clone();
            for usage in &response.prior_usage {
                self.account(usage);
            }
            let status = self.account(&response.usage);
            crate::tui::session_status(&self.session.info, &self.model.config);
            crate::tui::usage(self.footer());
            self.session.save_info()?;
            if events::active() {
                deltas.finish(&self.model, &response)?;
            }
            for part in crate::tui::take_summaries()
                .into_iter()
                .chain(crate::acp::take_summary())
            {
                let safe = crate::style::clean(&self.model.redact(bash::redact_output(&part)));
                self.session.event("summary", &safe);
            }
            let cache = response.cache.take();
            let mut turn = match response.digest(&mut self.seen) {
                Ok(turn) => turn,
                Err(err) if events::active() => {
                    events::step_usage(used, generated)?;
                    if err.is::<crate::model::Refusal>() {
                        return Err(err);
                    }
                    bail!(self.model.redact(bash::redact_output(&err.to_string())));
                }
                Err(err) => return Err(err),
            };
            events::requested(turn.calls.len());
            if crate::acp::active() {
                crate::acp::complete_text(&self.model.redact(bash::redact_output(&turn.reply)))?;
            } else if events::active() {
                deltas.complete_text(&self.model.redact(bash::redact_output(&turn.reply)))?;
            }
            events::step_usage(used, generated)?;
            if let Some(Compacted { before, items }) = compacted {
                let after = if used > 0 {
                    used.to_string()
                } else {
                    format!(
                        "≈{}",
                        compaction::context_tokens(
                            &self.model.config.model,
                            &self.model.instructions,
                            &items,
                            None
                        )
                    )
                };
                self.session.transcript.accept_compaction(items)?;
                events::compaction_end(None)?;
                let note =
                    format!("Context compacted · ≈{before} → {after} tokens · original archived");
                self.session.event("compaction", &note);
                if crate::tui::active() {
                    self.ui.notice(&note);
                }
            } else {
                self.session.transcript.accepted();
            }
            events::boundary().await?;
            let done = turn.calls.is_empty() && !turn.incomplete;
            if done && turn.reply.trim().is_empty() {
                if !steered.is_empty() {
                    self.session.append(turn.items)?;
                    crate::tui::consume_steered(&steered, &mut self.turn_skills);
                }
                empty += 1;
                ensure!(empty < 3, "model returned 3 empty responses");
                if remaining > 0 {
                    events::emit(
                        json!({"type":"retry","reason":"the model sent an empty reply","status":null,"wait_s":0.2,"attempt":empty,"max_retries":2,"layer":"empty"}),
                    )?;
                    let note = format!("Empty reply · retry {empty}/2 in 0.2s");
                    if crate::tui::active() {
                        crate::tui::retry(note);
                    } else {
                        self.ui.notice(&note);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
                continue;
            }
            empty = 0;
            if let Some(p) = &mut progress {
                p.observe(&turn.reply);
            }
            if !done && !events::active() {
                preview.finish(&turn.reply, false)?;
            }
            let tools = !turn.calls.is_empty();
            if tools {
                Box::pin(self.run_tools(&mut turn, cache, &steered, &mut remaining)).await?;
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
                crate::tui::consume_steered(&steered, &mut self.turn_skills);
            }
            self.estimate_context(true, true)?;
            if tools {
                self.session.finish_tools()?;
            }
            if done {
                if events::active() {
                    events::answer(self.model.redact(bash::redact_output(&turn.reply)));
                } else {
                    preview.finish(&turn.reply, true)?;
                }
            }
            if self.ui.live {
                if done {
                    self.ui.receipt(
                        &self.session.info,
                        started.elapsed(),
                        self.session.info.last_context_tokens,
                    );
                }
            } else {
                crate::tui::line!("{status}");
            }
            if done {
                // Follow-ups accepted via --control share the original limit, including compactions.
                if events::active() && !crate::acp::active() {
                    self.run_remaining = remaining;
                }
                self.session.event(
                    "receipt",
                    &format!("✓ Done in {:.1}s", started.elapsed().as_secs_f64()),
                );
                if self.model.config.auto_titles
                    && self.check_budget().is_ok()
                    && crate::tui::active()
                    && remaining > 0
                    && self.title_candidate
                {
                    self.title_candidate = false;
                    self.pending_title = Some((
                        task.chars().take(512).collect(),
                        turn.reply.chars().take(512).collect(),
                    ));
                }
                return Ok(());
            }
        }
        bail!(Limit::Turns(self.max_turns))
    }

    fn context_tokens(&self) -> u64 {
        compaction::context_tokens(
            &self.model.config.model,
            &self.model.instructions,
            self.session.transcript.items(),
            self.session.info.compaction_usage.as_ref(),
        )
    }

    async fn compact(&mut self, force: bool, remaining: &mut usize) -> Result<Option<Compacted>> {
        let cfg = &self.model.config;
        let policy = &cfg.compaction;
        if !force && policy.limit.is_none() {
            return Ok(None);
        }
        let items = self.session.transcript.items();
        let before = self.context_tokens();
        if !force && policy.limit.is_some_and(|limit| before <= limit) {
            return Ok(None);
        }
        let Some(plan) = compaction::prepare(items, policy.keep) else {
            return Ok(None);
        };
        // Reserve one request for the actual task. Do not buy half a split summary.
        if plan.prompts.len() >= *remaining
            || plan.prompts.iter().any(|p| p.cap(cfg.context_window) < 256)
        {
            crate::tui::line!("novi: skipping compaction; insufficient request or context budget");
            return Ok(None);
        }
        let reason = if force {
            "overflow"
        } else if policy.enabled {
            "threshold"
        } else {
            "window edge"
        };
        // In the TUI only an edit, not an automatic summary, stages the meter.
        let interactive = crate::tui::active();
        if !interactive {
            self.ui.notice(&format!(
                "novi: compacting context ({reason}, ~{before} tokens)"
            ));
        }
        events::compaction_start(
            before,
            if !force && !policy.enabled {
                "fallback"
            } else {
                reason
            },
        )?;
        let mut parts = Vec::new();
        let mut prompts = plan.prompts.into_iter();
        while let Some(prompt) = prompts.next() {
            self.check_budget()?;
            let cap = prompt.cap(self.model.config.context_window);
            *remaining -= 1;
            self.model.config.authorize().await?;
            let extra = (*remaining).saturating_sub(prompts.len() + 1);
            let mut retries_left = extra;
            let request = self.model.summarize(prompt.input, cap, &mut retries_left);
            let result = self
                .ui
                .activity(if interactive {
                    "Thinking"
                } else {
                    "Compacting context"
                })
                .wait(
                    self.session
                        .info
                        .during_request(&self.session.transcript.dir, request),
                )
                .await;
            *remaining -= extra - retries_left;
            if let Ok(response) = &result {
                self.account(&response.usage);
                self.session.save_info()?;
            }
            self.session.transcript.check_unchanged()?;
            let summary = result.and_then(|response| response.digest(&mut HashSet::new()));
            let turn = match summary {
                Ok(turn) => turn,
                Err(error) => {
                    self.session.event(
                        "compaction_failed",
                        "Context compaction failed · summary request failed · original retained",
                    );
                    events::compaction_end(Some("summary request failed · original retained"))?;
                    if error
                        .downcast_ref::<ApiError>()
                        .is_some_and(|api| api.kind == Rejection::UsageLimit)
                    {
                        return Err(error);
                    }
                    crate::tui::line!(
                        "novi: compaction failed, kept original context ({})",
                        crate::style::clean(&self.model.redact(error.to_string()))
                    );
                    return Ok(None);
                }
            };
            if turn.incomplete || !turn.calls.is_empty() || turn.reply.trim().is_empty() {
                self.session.event(
                    "compaction_failed",
                    "Context compaction failed · invalid summary · original retained",
                );
                events::compaction_end(Some("invalid summary"))?;
                crate::tui::line!("novi: invalid summary; kept original context");
                return Ok(None);
            }
            let label = if prompt.split {
                "## Current Task (Early Messages)\n"
            } else {
                ""
            };
            parts.push(format!("{label}{}", turn.reply.trim()));
        }
        let Some(replacement) =
            compaction::replace(self.session.transcript.items(), plan.cut, parts)
        else {
            self.session.event(
                "compaction_failed",
                "Context compaction skipped · summary did not shorten context",
            );
            events::compaction_end(Some("the summary would not reduce the context"))?;
            crate::tui::line!("novi: summary would not reduce the context; kept original context");
            return Ok(None);
        };
        let archive = self.session.transcript.archive()?;
        let after = compaction::context_tokens(
            &self.model.config.model,
            &self.model.instructions,
            &replacement,
            None,
        );
        if !interactive {
            self.ui.notice(&format!(
                "novi: prepared compacted context (~{after} tokens); original archived at {}",
                archive.display()
            ));
        }
        events::prepared(
            after,
            self.session.transcript.items().len(),
            replacement.len(),
            &archive,
            !self.model.config.compaction.enabled,
        )?;
        Ok(Some(Compacted {
            before,
            items: replacement,
        }))
    }

    fn account(&mut self, usage: &Value) -> String {
        let info = &mut self.session.info;
        let context = input_tokens(usage);
        info.account(usage, &self.model.config);
        let cost = info
            .cost_usd
            .map(|c| format!(" | ${c:.4}"))
            .unwrap_or_default();
        let window = self
            .model
            .config
            .context_window
            .map(|n| format!(" / {n}"))
            .unwrap_or_default();
        format!(
            "[harness] turn {} | context {context}{window} tokens | total in {} (cached {}) out {}{cost} | {:.1} min elapsed",
            info.turns,
            info.input_tokens,
            info.cached_tokens,
            info.output_tokens,
            self.start.elapsed().as_secs_f64() / 60.
        )
    }
}

fn input_tokens(usage: &Value) -> u64 {
    let input = &usage["input_tokens"];
    input
        .as_u64()
        .or_else(|| input.as_str()?.trim().parse().ok())
        .unwrap_or_default()
}

impl crate::session::Info {
    // Persist the unknown total before the first poll. A hard stop skips Drop.
    pub(crate) async fn during_request<T>(
        &mut self,
        dir: &std::path::Path,
        request: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let before = self.cost_usd.take();
        if before.is_some()
            && let Err(err) = self.save(dir)
        {
            self.cost_usd = before;
            return Err(err.context("could not save pending request cost"));
        }
        let run_before = self.run_cost.spent.take();
        let result = request.await;
        // Only a failure before generation can restore the old total. Late stream
        // errors have no status, and a malformed success may already be billable.
        if result.as_ref().is_err_and(|e| {
            if let Some(api) = e.downcast_ref::<ApiError>() {
                return api.status.is_none();
            }
            !e.downcast_ref::<reqwest::Error>()
                .is_some_and(|err| err.is_connect() || err.is_builder() || err.is_status())
        }) {
            events::usage(self);
        } else {
            self.cost_usd = before;
            self.run_cost.spent = run_before;
            // The caller accounts for successful responses before saving.
            if result.is_err() && before.is_some() {
                self.save(dir)?;
            }
        }
        result
    }

    pub(crate) fn account(&mut self, usage: &Value, cfg: &Config) {
        let calls = self.model_calls.get_or_insert(0);
        *calls = calls.saturating_add(1);
        let context = input_tokens(usage);
        if let Err(e) = self.record_usage(
            &cfg.model,
            context,
            usage["input_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or_default(),
            usage["output_tokens"].as_u64().unwrap_or_default(),
        ) {
            crate::tui::line!("novi: could not save usage breakdown: {e}");
        }
        self.input_tokens = self.input_tokens.saturating_add(context);
        self.cached_tokens = self.cached_tokens.saturating_add(
            usage["input_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or_default(),
        );
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(
            usage["input_tokens_details"]["cache_write_tokens"]
                .as_u64()
                .unwrap_or_default(),
        );
        self.output_tokens = self
            .output_tokens
            .saturating_add(usage["output_tokens"].as_u64().unwrap_or_default());
        let charge = usage["cost_usd"]
            .as_f64()
            .filter(|v| *v >= 0.)
            .or_else(|| cfg.metadata.cost(usage))
            .and_then(nanos);
        let add = |total: u64| total.checked_add(charge?);
        self.cost_usd = self.cost_usd.and_then(nanos).and_then(add).map(dollars);
        self.run_cost.spent = self.run_cost.spent.and_then(add);
        events::usage(self);
    }
}
