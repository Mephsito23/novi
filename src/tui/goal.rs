//! The pinned row describes a single continuous goal, not the surrounding chat.
use super::with;
use crate::style::{Tone::*, Ui, fit, single, size};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

pub(crate) struct Progress {
    id: String,
    stage: &'static str,
    title: String,
    pub requests: u64,
    limit: usize,
    pub cost: Option<f64>,
    elapsed: Duration,
    started: Instant,
}
impl Progress {
    pub(super) fn submit(&self, text: &str) -> anyhow::Result<()> {
        use crate::agent::goal::{Command, deliver};
        let cmd = match text.trim() {
            "/goal pause" => Command::new("pause", None, None)?,
            "/goal review" => Command::new("review", None, None)?,
            line if line.starts_with(['/', '!']) => {
                anyhow::bail!("Use /goal pause, /goal review or plain text to steer")
            }
            line => Command::new("steer", None, Some(line.to_owned()))?,
        };
        deliver(&self.id, cmd)?;
        Ok(())
    }
    pub(super) fn hint(&self, _width: usize) -> &str {
        &self.title
    }
    pub(super) fn bar(&self, ui: Ui, width: usize) -> String {
        if self.limit == 0 {
            return ui.paint(Accent, &fit("   Goal  Starting", width));
        }
        let cost = self
            .cost
            .map_or_else(|| "cost unknown".into(), |c| format!("${c:.4}"));
        let line = format!(
            "   Goal  {} · {}/{} requests · {} · {cost} · {}",
            self.stage,
            self.requests,
            self.limit,
            crate::ui::duration(self.elapsed + self.started.elapsed()),
            self.id
        );
        ui.paint(Accent, &fit(&line, width))
    }
}
pub(crate) fn starting() {
    begin(&crate::agent::goal::State {
        goal: "Starting goal…".into(),
        ..Default::default()
    });
}
pub(crate) fn begin(state: &crate::agent::goal::State) {
    with(|v| {
        v.goal = Some(Progress {
            id: state.id.clone(),
            stage: "Running",
            title: single(&state.goal),
            requests: state.requests as u64,
            limit: state.max_turns,
            cost: state.cost_usd,
            elapsed: state.elapsed,
            started: Instant::now(),
        })
    });
}
pub(crate) fn active() -> bool {
    with(|v| v.goal.is_some()).unwrap_or(false)
}
pub(crate) fn stage(stage: &'static str) {
    with(|v| {
        if let Some(goal) = &mut v.goal {
            goal.stage = stage;
        }
    });
}

pub(crate) fn blocked(id: &str, stats: &str, reason: &str) {
    with(|v| {
        let room = size().0.saturating_sub(4);
        let ui = v.ui;
        let guide = ui.paint(Rule, " │  ");
        let mut lines = vec![
            ui.paint(Rule, " ├─ ") + &ui.paint(Warn, "Goal blocked"),
            format!("{guide}{}", ui.paint(Dim, stats)),
        ];
        lines.extend(
            crate::style::clean(reason)
                .lines()
                .map(|line| format!("{guide}{line}")),
        );
        let status = format!("/goal status {id}");
        let resume = format!("/goal resume {id}");
        let end = ui.paint(Rule, " ╰─ ");
        if status.width() + resume.width() + 3 <= room {
            lines.push(
                end + &ui.paint(Code, &status) + &ui.paint(Dim, " · ") + &ui.paint(Code, &resume),
            );
        } else {
            lines.push(guide + &ui.paint(Code, &status));
            lines.push(end + &ui.paint(Code, &resume));
        }
        v.screen.notice(lines.join("\n"));
    });
}
