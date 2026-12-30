//! The request boundary owns transport retries and acceptance of a model response.
use super::{
    Agent, budget::input_tokens, context::Compacted, output::Output, progress::Progress,
    recovery::Repairs,
};
use crate::{
    bash,
    cli::events,
    config::Provider,
    model::{self, Delta, Response, Turn, cache::Cache},
    transcript::message,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Instant};

#[derive(Default)]
pub(super) struct Requests {
    ongoing: BTreeMap<String, Value>,
    repaired: Repairs,
    forced: Option<Compacted>,
}

pub(super) struct Step {
    pub turn: Turn,
    pub output: Output,
    pub status: String,
    pub steered: Vec<usize>,
    pub cache: Option<Cache>,
}

impl Requests {
    // A forced replacement already contains the input for this attempt.
    pub fn accepts_followups(&self) -> bool {
        self.forced.is_none()
    }

    pub async fn next(
        &mut self,
        agent: &mut Agent,
        remaining: &mut usize,
        progress: Option<&mut Progress>,
    ) -> Result<Option<Step>> {
        let before = *remaining;
        let mut compacted = match self.forced.take() {
            Some(items) => Some(items),
            None => agent.compact(false, remaining).await?,
        };
        // Anthropic signs thinking against the pre-compaction prefix.
        if compacted.is_some() && agent.model.config.provider == Provider::Anthropic {
            self.ongoing.clear();
        }
        let summary_requested = *remaining < before;
        agent.check_budget()?;
        if let Some(note) = progress.and_then(|p| p.note(Instant::now())) {
            let item = message("developer", note);
            if let Some(summary) = &mut compacted {
                summary.items.push(item);
            } else {
                agent.session.append(vec![item])?;
            }
        }
        if let Some(goal) = &agent.goal
            && goal.pending()?
        {
            if compacted.is_some() {
                events::compaction_end(Some("control received; original context retained"))?;
            }
            return Ok(None);
        }
        let replacement = compacted.as_ref().map(|summary| summary.items.as_slice());
        let (mut response, mut output) = match agent
            .request_step(replacement, &mut self.ongoing, remaining)
            .await
        {
            Ok(step) => step,
            Err(e) if e.is::<model::RetryDeferred>() => {
                if compacted.is_some() {
                    events::compaction_end(Some("control received; original context retained"))?;
                }
                return Ok(None);
            }
            Err(e) => {
                self.forced = self
                    .repaired
                    .recover(
                        agent,
                        e,
                        compacted.is_some(),
                        summary_requested,
                        remaining,
                        &mut self.ongoing,
                    )
                    .await?;
                return Ok(None);
            }
        };
        crate::tui::committed();
        let used = input_tokens(&response.usage);
        let generated = response.usage["output_tokens"].as_u64();
        agent.record_context(used, &response.usage, replacement);
        // digest also needs these indices to recognize in-stream user messages.
        let steered = response.steered.clone();
        for usage in &response.prior_usage {
            agent.account(usage);
        }
        let status = agent.account(&response.usage);
        agent.refresh_usage();
        agent.session.save_info()?;
        output.finish_stream(agent, &response)?;
        let cache = response.cache.take();
        let turn = match response.digest(&mut agent.seen) {
            Ok(turn) => turn,
            Err(err) if agent.goal.is_some() && !err.is::<model::Refusal>() => {
                // Reject the whole malformed batch before any call can run.
                events::step_usage(used, generated)?;
                agent.accept_context(compacted, used)?;
                let reason = agent.model.redact(bash::redact_output(&err.to_string()));
                let note = format!(
                    "[harness] Invalid response ({reason}). No tools ran from this response. Continue with fresh call IDs."
                );
                agent.session.append(vec![message("developer", &note)])?;
                crate::tui::notice(&note, crate::style::Tone::Warn);
                return Ok(None);
            }
            Err(err) if events::active() => {
                events::step_usage(used, generated)?;
                if err.is::<model::Refusal>() {
                    return Err(err);
                }
                bail!(agent.model.redact(bash::redact_output(&err.to_string())));
            }
            Err(err) => return Err(err),
        };
        output.complete(&agent.model, &turn)?;
        events::step_usage(used, generated)?;
        agent.accept_context(compacted, used)?;
        Ok(Some(Step {
            turn,
            output,
            status,
            steered,
            cache,
        }))
    }
}

impl Agent {
    async fn request_step(
        &mut self,
        compacted: Option<&[Value]>,
        ongoing: &mut BTreeMap<String, Value>,
        remaining: &mut usize,
    ) -> Result<(Response, Output)> {
        self.model.config.authorize().await?;
        if let Some(goal) = &self.goal
            && goal.admit()?.is_none()
        {
            bail!(model::RetryDeferred);
        }
        self.session.info.turns = self.session.info.turns.saturating_add(1);
        crate::tui::session_status(&self.session.info, &self.model.config);
        *remaining -= 1;
        events::usage(&self.session.info);
        events::emit(json!({"type":"model_call","turn":self.session.info.turns}))?;
        let input = compacted.unwrap_or_else(|| self.session.transcript.items());
        let mut retries = model::Retries::default();
        loop {
            let mut output = Output::new(self.ui, self.model.config.stream);
            let activity = self.ui.activity("Thinking");
            let before_send = *remaining;
            let request = self.session.info.request_with_retries(
                &self.session.transcript.dir,
                self.goal.as_deref(),
                remaining,
                async |budget| {
                    self.model
                        .call(input, ongoing, budget, |model, delta| {
                            if matches!(delta, Delta::Text(_)) {
                                activity.stop();
                            }
                            Ok(output.push(model, delta)?)
                        })
                        .await
                },
            );
            let result = activity.wait(request).await;
            if self.goal.is_none() {
                self.session.info.turns = self
                    .session
                    .info
                    .turns
                    .saturating_add((before_send - *remaining) as u64);
            }
            let err = match result {
                Ok(response) => return Ok((response, output)),
                Err(err) => err,
            };
            if err.is::<model::stream::Interrupted>() {
                self.refresh_usage();
                if self.cost_limited() {
                    output.close();
                    return Err(err.context(
                        "Stream interrupted · cost unknown, cannot enforce max_cost_usd",
                    ));
                }
                if output.published() {
                    output.close();
                    return Err(
                        err.context("Stream interrupted after text was emitted · not replayed")
                    );
                }
            }
            if compacted.is_some() || *remaining == 0 || err.is::<model::RetryDeferred>() {
                output.close();
                return Err(err);
            }
            let backoff = retries.backoff(&err, &self.model, self.ui);
            let retry = if let Some(goal) = &self.goal {
                tokio::select! {
                    biased;
                    ready = backoff => ready?,
                    pending = goal.wait_for_control() => {
                        pending?;
                        output.close();
                        bail!(model::RetryDeferred);
                    }
                }
            } else {
                backoff.await?
            };
            if !retry {
                output.close();
                return Err(err);
            }
            if let Some(goal) = &self.goal
                && goal.admit()?.is_none()
            {
                output.close();
                bail!(model::RetryDeferred);
            }
            *remaining -= 1;
            self.session.info.turns = self.session.info.turns.saturating_add(1);
        }
    }
}
