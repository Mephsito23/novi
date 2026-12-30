//! Measure the active transcript. A summary is tentative until its first request succeeds.
use super::Agent;
use crate::{
    cli::events,
    compaction,
    config::model_label,
    model::{ApiError, Rejection},
    tui,
    ui::Footer,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::HashSet;

pub(super) struct Compacted {
    before: u64,
    pub items: Vec<Value>,
}

impl Agent {
    pub(super) async fn prepare_context(&mut self) -> Result<()> {
        let limit = self.model.config.image_limit;
        if let Some(note) = self.session.transcript.attach_local_images(limit).await? {
            self.session.event("view_image", &note);
            tui::line!(" ├─ {note}");
        }
        self.estimate_context(false, true)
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
        let inspect_images = events::active() || tui::active();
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
        tui::usage(self.footer());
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
                displayed = tui::context_change(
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

    fn context_key(&self) -> std::borrow::Cow<'_, str> {
        match &self.model.goal_anchor {
            Some(anchor) => format!(
                "{}\n{}\n{}",
                self.model.instructions,
                super::goal::spec(),
                anchor
            )
            .into(),
            None => self.model.instructions.as_str().into(),
        }
    }

    pub(super) fn record_context(
        &mut self,
        used: u64,
        usage: &Value,
        replacement: Option<&[Value]>,
    ) {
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
                &self.context_key(),
                replacement.unwrap_or_else(|| self.session.transcript.items()),
                used,
            )
        });
        self.session.info.last_context_tokens = Some(used);
        self.session.info.last_cached_tokens = usage["input_tokens_details"]["cached_tokens"]
            .as_u64()
            .filter(|&cached| cached <= used);
        self.context_estimate = None;
    }

    pub(super) fn accept_context(&mut self, compacted: Option<Compacted>, used: u64) -> Result<()> {
        let Some(Compacted { before, items }) = compacted else {
            self.session.transcript.accepted();
            return Ok(());
        };
        let after = if used > 0 {
            used.to_string()
        } else {
            format!(
                "≈{}",
                compaction::context_tokens(
                    &self.model.config.model,
                    &self.context_key(),
                    &items,
                    None
                )
            )
        };
        self.session.transcript.accept_compaction(items)?;
        events::compaction_end(None)?;
        let note = format!("Context compacted · ≈{before} → {after} tokens · original archived");
        self.session.event("compaction", &note);
        if tui::active() {
            self.ui.notice(&note);
        }
        Ok(())
    }

    fn context_tokens(&self) -> u64 {
        compaction::context_tokens(
            &self.model.config.model,
            &self.context_key(),
            self.session.transcript.items(),
            self.session.info.compaction_usage.as_ref(),
        )
    }

    pub(super) async fn compact(
        &mut self,
        force: bool,
        remaining: &mut usize,
    ) -> Result<Option<Compacted>> {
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
            tui::line!("novi: skipping compaction; insufficient request or context budget");
            return Ok(None);
        }
        let reason = if force {
            "overflow"
        } else if policy.enabled {
            "threshold"
        } else {
            "window edge"
        };
        let interactive = tui::active();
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
            if let Some(goal) = &self.goal
                && goal.pending()?
            {
                events::compaction_end(Some("goal control pending"))?;
                return Ok(None);
            }
            self.check_budget()?;
            let cap = prompt.cap(self.model.config.context_window);
            *remaining -= 1;
            if self.goal.is_some() {
                self.session.info.turns = self.session.info.turns.saturating_add(1);
            }
            self.model.config.authorize().await?;
            let extra = (*remaining).saturating_sub(prompts.len() + 1);
            let mut retries_left = extra;
            let request = self.session.info.request_with_retries(
                &self.session.transcript.dir,
                self.goal.as_deref(),
                &mut retries_left,
                async |budget| self.model.summarize(prompt.input, cap, budget).await,
            );
            let result = self
                .ui
                .activity(if interactive {
                    "Thinking"
                } else {
                    "Compacting context"
                })
                .wait(request)
                .await;
            *remaining -= extra - retries_left;
            if result
                .as_ref()
                .is_err_and(|e| e.is::<crate::model::RetryDeferred>())
            {
                events::compaction_end(Some("goal control pending"))?;
                return Ok(None);
            }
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
                    tui::line!(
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
                tui::line!("novi: invalid summary; kept original context");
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
            tui::line!("novi: summary would not reduce the context; kept original context");
            return Ok(None);
        };
        let archive = self.session.transcript.archive()?;
        let after = compaction::context_tokens(
            &self.model.config.model,
            &self.context_key(),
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
}
