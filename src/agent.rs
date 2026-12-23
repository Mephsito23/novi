use crate::{
    bash, compaction,
    config::{Config, model_label},
    model::{ApiError, Model},
    session::Session,
    style::Ui,
    transcript::message,
    ui::{Footer, Preview},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

pub struct Agent {
    pub model: Model,
    warned: bool,
    title_candidate: bool,
    pending_title: Option<(String, String)>,
    started_hooks: bool,
    pub ui: Ui,
    context_estimate: Option<u64>,
    pub session: Session,
    yes: bool,
    terminal: bool,
    max_turns: usize,
    start: Instant,
    seen: HashSet<String>,
}

impl Agent {
    pub fn new(
        mut session: Session,
        config: Config,
        yes: bool,
        terminal: bool,
        max_turns: usize,
        ui: Ui,
        context: &str,
    ) -> Result<Self> {
        session.check_cwd()?;
        session.recover()?;
        let transcript = &session.transcript;
        let seen = session.seen_calls()?;
        let mut model = Model::new(
            config,
            transcript
                .path()
                .to_str()
                .context("session path isn't UTF-8")?,
        )?;
        model.instructions += &model.redact(context.into());
        if ui.live {
            ui.notice(&format!(
                "{} · session {}",
                model.config.model, session.info.id
            ));
        } else {
            crate::tui::line!(
                "model: {} | session: {}",
                crate::style::single(&model.config.model),
                transcript.path().display()
            );
        }
        if session.info.model != model.config.model {
            session.info.last_context_tokens = None;
        }
        let mut agent = Self {
            model,
            warned: false,
            title_candidate: session.info.title.is_empty(),
            pending_title: None,
            started_hooks: false,
            ui,
            context_estimate: None,
            session,
            yes,
            terminal,
            max_turns,
            start: Instant::now(),
            seen,
        };
        crate::tui::session_status(&agent.session.info, &agent.model.config);
        agent.estimate_context(false);
        Ok(agent)
    }

    pub async fn title_while_idle(&mut self) {
        let Some((asked, said)) = self.pending_title.take() else {
            return;
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            self.model.title(&asked, &said),
        )
        .await;
        if let Ok(Ok((name, usage))) = result {
            self.account(&usage);
            if let Err(err) = self.session.rename(&name) {
                self.ui.notice(&format!("Title not saved: {err}"));
            } else {
                self.ui
                    .notice(&format!("Session title: {}", self.session.info.title));
            }
            crate::tui::usage(self.footer());
        }
    }
    pub fn switch_model(&mut self, cfg: Config) {
        if self.session.info.model != cfg.model || self.model.config.provider != cfg.provider {
            self.session.info.last_context_tokens = None;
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
    pub async fn shell(&mut self, cmd: &str) -> Result<()> {
        let out = self
            .ui
            .activity("Running Bash")
            .wait(bash::execute(
                cmd,
                Some(&self.session.transcript.dir),
                120,
                self.model.config.key.as_deref(),
            ))
            .await?;
        let cmd = self.model.redact(cmd.to_owned());
        let out = self.model.redact(out);
        if crate::tui::active() {
            crate::tui::line!("{}", crate::style::clean(&bash::for_model(out.clone())));
        } else if self.ui.live {
            self.ui.result(&out);
        } else {
            crate::tui::line!("{}", crate::style::clean(&bash::for_model(out.clone())));
        }
        self.session.start(
            &format!(
                "I ran this command myself:\n$ {cmd}\n{}",
                bash::for_model(out)
            ),
            &self.model,
            &Default::default(),
        )?;
        self.ui
            .notice("The model will see the output with your next message");
        Ok(())
    }
    pub fn estimate_context(&mut self, by_model: bool) {
        let Some((old, new)) = self.session.transcript.take_edit() else {
            return;
        };
        self.session.info.context_edits = self.session.info.context_edits.saturating_add(1);
        let label = if by_model {
            "Model edited context"
        } else {
            "You edited context"
        };
        let doing = if by_model {
            "The model is editing its own context"
        } else {
            "Loading your edited context"
        };
        let mut note = label.to_owned();
        if old.images != new.images {
            note += &format!(" · images {} → {}", old.images, new.images);
        }
        if let (Some(before), Some(window)) = (
            self.context_estimate
                .or(self.session.info.last_context_tokens)
                .filter(|&n| n > 0),
            self.model.config.context_window,
        ) {
            let estimate = old.estimate(before, &new);
            note += &format!(
                " · {before} → ≈{estimate} tokens ({:+} · {:+.1}%)",
                estimate as i128 - before as i128,
                100. * (estimate as f64 / before as f64 - 1.)
            );
            self.context_estimate = Some(estimate);
            crate::tui::usage(self.footer());
            crate::tui::context_change(before, estimate, window, doing, note.clone());
        }
        if self.ui.live {
            self.ui.notice(&note);
        }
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
        if !self.started_hooks {
            self.started_hooks = true;
            let payload = json!({
                "event": "on_session_start", "session": self.session.info.id,
                "cwd": std::env::current_dir()?
            });
            crate::extensions::notify(&self.model.config.hooks.on_session_start, payload).await;
        }
        crate::cli::emit(
            json!({"type":"start","session":self.session.info.id,"model":self.model.config.model}),
        )?;
        let result = crate::tui::during(
            self.yes,
            self.model.config.key.clone(),
            Box::pin(self.turn(task, draft)),
        )
        .await;
        crate::extensions::notify(
            &self.model.config.hooks.post_turn,
            json!({"event":"post_turn","session":self.session.info.id,"ok":result.is_ok()}),
        )
        .await;
        result
    }
    async fn turn(&mut self, task: &str, draft: &crate::tui::Draft) -> Result<()> {
        self.session
            .start(&self.model.redact(task.to_owned()), &self.model, draft)?;
        let started = Instant::now();
        let mut empty = 0;
        let mut remaining = self.max_turns;
        let mut forced = None;
        let mut retries = 0;
        let mut removed_images = false;
        let limit = self.model.config.image_limit;
        while remaining > 0 {
            // The next model step, never an unfinished tool batch, receives follow-ups.
            if forced.is_none() && remaining < self.max_turns {
                for line in crate::tui::queued() {
                    self.ui.user(&line.text);
                    for label in line.labels() {
                        self.ui.notice(&label);
                    }
                    let expanded = line.expanded();
                    let task = crate::cli::literal_task(expanded.trim());
                    self.session
                        .start(&self.model.redact(task.to_owned()), &self.model, &line)?;
                }
            }
            self.session.transcript.attach_local_images(limit).await?;
            self.estimate_context(true);
            let budget_before_compaction = remaining;
            let compacted = match forced.take() {
                Some(items) => Some(items),
                None => self.compact(false, &mut remaining).await?,
            };
            let summary_requested = remaining < budget_before_compaction;
            self.model.config.authorize().await?;
            let mut preview = Preview::new(self.ui, self.model.config.stream);
            self.session.info.turns = self.session.info.turns.saturating_add(1);
            remaining -= 1;
            let input = compacted
                .as_deref()
                .unwrap_or_else(|| self.session.transcript.items());
            let activity = self.ui.activity("Thinking");
            let request = self.model.call(input, |delta| {
                activity.stop();
                if crate::cli::events() {
                    crate::cli::emit(
                        json!({"type":"text","delta":self.model.redact(delta.to_owned())}),
                    )?;
                } else {
                    preview.show(delta)?;
                }
                Ok(())
            });
            let response = match activity.wait(request).await {
                Ok(response) => response,
                Err(e) => {
                    preview.close_line();
                    if compacted.is_some() {
                        return Err(
                            e.context("compacted request failed; original context retained")
                        );
                    }
                    // Retry only pre-connect failures or explicit HTTP rejections. Never replay a broken stream.
                    let transient = e.downcast_ref::<ApiError>().is_some_and(|api| {
                        !api.overflow && matches!(api.status, Some(429 | 502 | 503 | 504))
                    }) || e
                        .downcast_ref::<reqwest::Error>()
                        .is_some_and(|err| err.is_connect() && !err.is_timeout());
                    if transient && retries < 2 && remaining > 0 {
                        if retries == 0 && self.ui.live {
                            let reason = if let Some(api) = e.downcast_ref::<ApiError>() {
                                api.to_string()
                            } else {
                                format!(
                                    "Connection failed · check that {} is running",
                                    self.model.config.endpoint.origin().ascii_serialization()
                                )
                            };
                            self.ui.notice(&crate::bash::redact_output(&reason));
                        }
                        let wait = 1 << retries;
                        retries += 1;
                        for left in (1..=wait).rev() {
                            self.ui
                                .notice(&format!("Network error · retry {retries}/2 in {left}s"));
                            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        }
                        continue;
                    }
                    let Some(api) = e.downcast_ref::<ApiError>() else {
                        return Err(e);
                    };
                    if api.overflow {
                        // Never pay twice for a summary of the same input.
                        if !summary_requested {
                            forced = self.compact(true, &mut remaining).await?;
                            if forced.is_some() {
                                continue;
                            }
                        }
                        return Err(e.context("context too large; unable to compact further"));
                    }
                    if matches!(api.status, Some(400 | 422)) && self.session.transcript.revert()? {
                        self.context_estimate = None;
                        crate::tui::usage(self.footer());
                        crate::tui::line!(
                            "novi: rejected transcript edit; restored previous context"
                        );
                        continue;
                    }
                    if api.image_rejected
                        && !removed_images
                        && self.session.transcript.strip_rejected_images()?
                    {
                        removed_images = true;
                        self.ui.notice("Service rejected image input · omitted images from context · snapshots kept");
                        if remaining > 0 {
                            continue;
                        }
                    }
                    return Err(e);
                }
            };
            crate::tui::committed();
            retries = 0;
            let used = input_tokens(&response.usage);
            crate::cli::emit(
                json!({"type":"usage","input_tokens":used,"output_tokens":response.usage["output_tokens"].as_u64()}),
            )?;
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
            self.session.info.compaction_usage = self.model.config.compaction.enabled.then(|| {
                compaction::Usage::new(
                    &self.model.config.model,
                    &self.model.instructions,
                    input,
                    used,
                )
            });
            self.session.info.last_context_tokens = Some(used);
            self.context_estimate = None;
            let steered = response.steered;
            for usage in &response.prior_usage {
                self.account(usage);
            }
            let status = self.account(&response.usage);
            crate::tui::session_status(&self.session.info, &self.model.config);
            crate::tui::usage(self.footer());
            self.session.save_info()?;
            let mut turn = response.digest(&mut self.seen)?;
            if let Some(items) = compacted {
                let before = compaction::context_tokens(
                    &self.model.config.model,
                    &self.model.instructions,
                    self.session.transcript.items(),
                    None,
                );
                self.session.transcript.accept_compaction(items)?;
                if used > 0
                    && let Some(w) = self.model.config.context_window
                {
                    crate::tui::context_change(
                        before,
                        used,
                        w,
                        "Compacting context",
                        format!("Context compacted · ≈{before} → {used} tokens"),
                    );
                }
            } else {
                self.session.transcript.accepted();
            }
            let done = turn.calls.is_empty() && !turn.incomplete;
            if done && turn.reply.trim().is_empty() {
                if steered > 0 {
                    self.session.append(turn.items)?;
                    crate::tui::consume_steered(steered);
                }
                empty += 1;
                ensure!(empty < 3, "model returned 3 empty responses");
                continue;
            }
            empty = 0;
            if !done {
                preview.finish(&turn.reply, false)?;
            }
            let tools = !turn.calls.is_empty();
            if tools {
                self.session.checkpoint(&turn.items)?;
                crate::tui::consume_steered(steered);
            }
            for index in turn.calls {
                let call = &turn.items[index];
                crate::cli::emit(
                    json!({"type":"tool_request","call_id":call["call_id"],"name":call["name"]}),
                )?;
                self.session.info.tool_calls = self.session.info.tool_calls.saturating_add(1);
                let output = bash::invoke(
                    call,
                    &self.session.transcript.dir,
                    self.yes,
                    self.terminal,
                    self.ui,
                    &self.model.config,
                )
                .await?;
                let output = self.model.redact(output);
                if crate::tui::active() {
                    let args = serde_json::from_str::<Value>(
                        call["arguments"].as_str().unwrap_or_default(),
                    )
                    .unwrap_or_default();
                    crate::tui::tool(
                        &self.model.redact(
                            args["command"]
                                .as_str()
                                .unwrap_or("[invalid tool]")
                                .to_owned(),
                        ),
                        &output,
                        &self
                            .model
                            .redact(args["description"].as_str().unwrap_or_default().to_owned()),
                    );
                } else {
                    self.ui.result(&output);
                }
                let output = bash::for_model(output);
                if crate::cli::events() {
                    crate::cli::emit(
                        json!({"type":"tool_result","call_id":call["call_id"],"output":output}),
                    )?;
                }
                turn.items.push(json!({
                    "type": "function_call_output",
                    "call_id": call["call_id"],
                    "output": output
                }));
                self.session.checkpoint(&turn.items)?;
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
                crate::tui::consume_steered(steered);
            }
            self.estimate_context(true);
            if tools {
                self.session.finish_tools()?;
            }
            if done {
                if crate::cli::events() {
                    crate::cli::emit(
                        json!({"type":"result","status":"ok","summary":self.model.redact(turn.reply.clone())}),
                    )?;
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
                if let Err(err) = self.session.receipt(&format!(
                    "✓ Done in {:.1}s",
                    started.elapsed().as_secs_f64()
                )) {
                    self.ui
                        .notice(&format!("Could not record turn duration: {err}"));
                }
                if self.model.config.auto_titles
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
        bail!("max_turns={} reached", self.max_turns)
    }

    async fn compact(&mut self, force: bool, remaining: &mut usize) -> Result<Option<Vec<Value>>> {
        let cfg = &self.model.config;
        let policy = &cfg.compaction;
        if !force && policy.limit.is_none() {
            return Ok(None);
        }
        let items = self.session.transcript.items();
        let before = compaction::context_tokens(
            &cfg.model,
            &self.model.instructions,
            items,
            self.session
                .info
                .compaction_usage
                .as_ref()
                .filter(|_| policy.enabled),
        );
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
        self.ui.notice(&format!(
            "novi: compacting context ({reason}, ~{before} tokens)"
        ));
        let mut parts = Vec::new();
        for prompt in plan.prompts {
            let cap = prompt.cap(self.model.config.context_window);
            *remaining -= 1;
            self.model.config.authorize().await?;
            let result = self
                .ui
                .activity("Compacting context")
                .wait(self.model.summarize(prompt.input, cap))
                .await;
            if let Ok(response) = &result {
                self.account(&response.usage);
                self.session.save_info()?;
            }
            self.session.transcript.check_unchanged()?;
            let summary = result.and_then(|response| response.digest(&mut HashSet::new()));
            let turn = match summary {
                Ok(turn) => turn,
                Err(error) => {
                    crate::tui::line!(
                        "novi: compaction failed, kept original context ({})",
                        crate::style::clean(&self.model.redact(error.to_string()))
                    );
                    return Ok(None);
                }
            };
            if turn.incomplete || !turn.calls.is_empty() || turn.reply.trim().is_empty() {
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
        self.ui.notice(&format!(
            "novi: compacted context to ~{after} tokens; original archived at {}",
            archive.display()
        ));
        Ok(Some(replacement))
    }

    fn account(&mut self, usage: &Value) -> String {
        let info = &mut self.session.info;
        let context = input_tokens(usage);
        info.input_tokens = info.input_tokens.saturating_add(context);
        info.cached_tokens = info.cached_tokens.saturating_add(
            usage["input_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or_default(),
        );
        info.output_tokens = info
            .output_tokens
            .saturating_add(usage["output_tokens"].as_u64().unwrap_or_default());
        info.cost_usd = info
            .cost_usd
            .zip(
                usage["cost_usd"]
                    .as_f64()
                    .or_else(|| self.model.config.metadata.cost(usage)),
            )
            .map(|(a, b)| a + b);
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
