//! A single model attempt. Published output cannot be rolled back on retry.
use super::Agent;
use crate::{
    bash,
    cli::events,
    model::{Delta, Model, Response, Turn},
    style::Ui,
    tui,
    ui::Preview,
};
use anyhow::Result;
use serde_json::json;
use std::{
    io,
    time::{Duration, Instant},
};

pub(super) struct Output {
    preview: Preview,
    deltas: events::Deltas,
    published: bool,
    tty: bool,
}
impl Output {
    pub fn new(ui: Ui, stream: bool) -> Self {
        Self {
            preview: Preview::new(ui, stream),
            deltas: Default::default(),
            published: false,
            tty: ui.tty,
        }
    }
    pub fn push(&mut self, model: &Model, delta: Delta<'_>) -> io::Result<()> {
        if events::active() {
            return self.deltas.push(model, delta);
        }
        match delta {
            Delta::Reasoning(s) => tui::summary(s, false),
            Delta::Text(text) => {
                self.published |= !text.is_empty() && !tui::active() && self.tty;
                self.preview.show(text)?;
            }
        }
        Ok(())
    }
    pub fn published(&self) -> bool {
        self.published || self.deltas.published()
    }
    pub fn close(&mut self) {
        self.preview.close_line();
    }
    pub fn finish_stream(&mut self, agent: &mut Agent, response: &Response) -> io::Result<()> {
        if events::active() {
            self.deltas.finish(&agent.model, response)?;
        }
        for part in tui::take_summaries()
            .into_iter()
            .chain(crate::acp::take_summary())
        {
            let safe = crate::style::clean(&agent.model.redact(bash::redact_output(&part)));
            agent.session.event("summary", &safe);
        }
        Ok(())
    }
    pub fn complete(&self, model: &Model, turn: &Turn) -> io::Result<()> {
        // Goal signals are lifecycle decisions, not skipped workspace tools.
        events::requested(
            turn.calls
                .iter()
                .filter(|&&i| model.goal_anchor.is_none() || turn.items[i]["name"] != "goal")
                .count(),
        );
        let safe = || model.redact(bash::redact_output(&turn.reply));
        if crate::acp::active() {
            crate::acp::complete_text(&safe())?;
        } else if events::active() {
            self.deltas.complete_text(&safe())?;
        }
        Ok(())
    }
    pub fn intermediate(&mut self, reply: &str) -> io::Result<()> {
        if !events::active() {
            self.preview.finish(reply, false)?;
        }
        Ok(())
    }
    pub fn finish(
        &mut self,
        agent: &Agent,
        answer: Option<&str>,
        status: &str,
        started: Instant,
    ) -> io::Result<()> {
        if let Some(reply) = answer {
            if events::active() {
                events::answer(agent.model.redact(bash::redact_output(reply)));
            } else {
                self.preview.finish(reply, true)?;
            }
        }
        if !agent.ui.live {
            tui::line!("{status}");
        } else if answer.is_some() {
            agent.ui.receipt(
                &agent.session.info,
                started.elapsed(),
                agent.session.info.last_context_tokens,
            );
        }
        Ok(())
    }
}

pub(super) async fn empty_retry(ui: Ui, attempt: usize, limit: usize) -> Result<()> {
    let delay = Duration::from_millis(200 << attempt.saturating_sub(2).min(5));
    let wait = delay.as_secs_f64();
    events::emit(
        json!({"type":"retry","reason":"the model sent an empty reply","status":null,"wait_s":wait,"attempt":attempt,"max_retries":limit,"layer":"empty"}),
    )?;
    let note = format!("Empty reply · retry {attempt}/{limit} in {wait}s");
    if tui::active() {
        tui::retry(note);
    } else {
        ui.notice(&note);
    }
    tokio::time::sleep(delay).await;
    Ok(())
}

impl Agent {
    pub(super) fn refresh_usage(&self) {
        tui::session_status(&self.session.info, &self.model.config);
        tui::usage(self.footer());
    }
    pub(super) fn refresh_status(&self) {
        tui::session_status(&self.session.info, &self.model.config);
        tui::refresh_footer();
    }
}
