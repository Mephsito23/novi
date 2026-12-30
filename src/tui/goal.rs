//! Goal progress belongs to the foreground job, not to any one agent session.
use super::with;
use crate::style::{Tone::*, Ui, fit, single, size};
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(crate) struct Progress {
    pub id: String,
    pub stage: &'static str,
    pub task: Option<usize>,
    pub title: String,
    pub done: usize,
    pub total: usize,
    pub session: usize,
    pub limit: usize,
    pub cost: Option<f64>,
}

impl Progress {
    fn label(&self) -> String {
        match self.task {
            Some(id) => format!("{} #{id}", self.stage),
            None => self.stage.to_owned(),
        }
    }

    pub(super) fn hint(&self, width: usize) -> &str {
        if self.task.is_some() && (self.title.contains(['\n', '\t']) || self.title.width() > width)
        {
            "Page Up to view full task"
        } else {
            &self.title
        }
    }

    pub(super) fn bar(&self, ui: Ui, width: usize) -> String {
        let room = width.saturating_sub(3);
        let label = self.label();
        let head = format!("Goal  {label}");
        if head.width() > room {
            return ui.paint(Accent, &fit(&head, width));
        }
        let mut line = format!(
            "   {}  {}",
            ui.paint(Accent, "Goal"),
            ui.paint(Bold, &label)
        );
        let mut left = room - head.width();
        let mut field = |long: String, short: String| {
            for value in [long, short] {
                if !value.is_empty() && value.width() + 3 <= left {
                    line += &ui.paint(Rule, " · ");
                    line += &ui.paint(Dim, &value);
                    left -= value.width() + 3;
                    break;
                }
            }
        };
        if self.total > 0 {
            let n = format!("{}/{}", self.done, self.total);
            field(format!("{n} done"), n);
        }
        if self.limit > 0 {
            let n = format!("{}/{}", self.session, self.limit);
            field(format!("{n} sessions"), format!("S{n}"));
            field(
                self.cost
                    .map_or_else(|| "cost unknown".into(), |c| format!("${c:.4}")),
                String::new(),
            );
            field(self.id.clone(), String::new());
            if left >= 11 {
                line += &" ".repeat(left - 10);
                line += &ui.paint(Success, "● Running");
            }
        }
        line
    }
}

pub(crate) fn begin() {
    with(|v| {
        v.goal = Some(Progress {
            stage: "Starting",
            title: "Starting goal…".into(),
            ..Default::default()
        })
    });
}

pub(crate) fn active() -> bool {
    with(|v| v.goal.is_some()).unwrap_or(false)
}

pub(crate) fn session(progress: Progress) {
    with(|v| {
        let width = size().0;
        let label = progress.label();
        let suffix = format!("  ·  session {}/{}", progress.session, progress.limit);
        let mut header = v.ui.paint(Rule, " ╭─ ") + &v.ui.paint(Accent, &label);
        if 4 + label.width() + suffix.width() <= width {
            header += &v.ui.paint(Dim, &suffix);
        }
        if progress.task.is_some() {
            let guide = v.ui.paint(Rule, " │  ");
            for line in progress.title.lines() {
                header.push('\n');
                header += &guide;
                header += &v.ui.paint(Bold, line);
            }
        }
        v.screen.notice(header);
        v.goal = Some(progress);
    });
}

pub(crate) fn stage(stage: &'static str) {
    with(|v| {
        if let Some(goal) = &mut v.goal {
            goal.stage = stage;
        }
    });
}

pub(crate) fn blocked(id: &str, stats: &str, reason: &str, analysis: bool) {
    with(|v| {
        let room = size().0.saturating_sub(4);
        let ui = v.ui;
        let guide = ui.paint(Rule, " │  ");
        let mut lines = vec![ui.paint(Rule, " ├─ ") + &ui.paint(Warn, "Goal blocked")];
        if let Some(goal) = &v.goal {
            let label = goal.label();
            if label.width() + 15 <= room {
                lines[0] += &ui.paint(Dim, " · ");
                lines[0] += &ui.paint(Bold, &label);
            }
        }
        lines.push(format!("{guide}{}", ui.paint(Dim, stats)));
        lines.push(ui.paint(Rule, " │"));
        lines.extend(
            crate::style::clean(reason)
                .lines()
                .map(|line| format!("{guide}{line}")),
        );
        if analysis {
            let hint =
                "Read-only analysis. Review Bash permissions before using --verify-analysis.";
            lines.push(format!("{guide}{}", ui.paint(Dim, hint)));
        }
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

pub(crate) fn planned(count: usize, summary: &str) {
    let noun = if count == 1 {
        "milestone"
    } else {
        "milestones"
    };
    let label = format!("✓ {count} {noun} planned");
    let room = size().0.saturating_sub(label.width() + 7);
    note(&label, &fit(&single(summary), room), false);
}

pub(crate) fn note(label: &str, detail: &str, warning: bool) {
    with(|v| {
        let label = single(label);
        let detail = crate::style::clean(detail);
        let end =
            v.ui.paint(Rule, " ╰─ ") + &v.ui.paint(if warning { Warn } else { Success }, &label);
        if detail.is_empty() {
            v.screen.notice(end);
        } else if !detail.contains(['\n', '\t']) && label.width() + detail.width() + 7 <= size().0 {
            v.screen
                .notice(end + &v.ui.paint(Dim, &format!(" · {detail}")));
        } else {
            let guide = v.ui.paint(Rule, " │  ");
            let mut lines = detail
                .lines()
                .map(|line| format!("{guide}{line}"))
                .collect::<Vec<_>>();
            lines.push(end);
            v.screen.notice(lines.join("\n"));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::clean;
    #[test]
    fn goal_bar_prioritizes_phase_and_progress_over_metadata() {
        let mut ui = Ui::new(Default::default());
        ui.live = true;
        let goal = Progress {
            id: "rooC7skxTS".into(),
            stage: "Worker",
            task: Some(1),
            title: "核查项目".into(),
            done: 0,
            total: 49,
            session: 2,
            limit: 32,
            cost: Some(0.7377),
        };
        for width in 5..150 {
            let line = clean(&goal.bar(ui, width));
            assert!(line.width() <= width, "{width}: {line}");
            if width >= 18 {
                assert!(line.contains("Worker #1"));
            }
            if width >= 26 {
                assert!(line.contains("0/49"));
            }
        }
        let full = clean(&goal.bar(ui, 100));
        assert!(full.contains("0/49 done · 2/32 sessions · $0.7377 · rooC7skxTS"));
    }
}
