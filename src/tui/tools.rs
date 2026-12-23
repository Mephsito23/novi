use crate::style::{
    Tone::{Dim, DimBold, Error, Rule, Shell},
    Ui, clean, fit, single,
};

pub(super) const EXPAND: &str = "▸ Expand";
pub(super) const COLLAPSE: &str = "▾ Collapse";

pub(super) fn command_preview(cmd: &str, width: usize) -> String {
    let mut lines = cmd.trim().lines();
    let mut first = single(lines.next().unwrap_or_default());
    if lines.next().is_some() {
        first.push_str(" …");
    }
    fit(&first, width)
}

struct Call {
    cmd: String,
    output: String,
    description: String,
    file: Option<std::path::PathBuf>,
}
#[derive(Default)]
pub(super) struct Group {
    pub at: usize,
    pub running: bool,
    pub expanded: bool,
    pub end_row: usize,
    calls: Vec<Call>,
}
impl Group {
    pub fn push(
        &mut self,
        command: &str,
        output: &str,
        description: &str,
        file: Option<std::path::PathBuf>,
    ) {
        if self.running {
            self.calls.pop();
            self.running = false;
        }
        self.calls.push(Call {
            cmd: clean(command),
            output: clean(output),
            description: single(description),
            file,
        });
    }
    pub fn render(&self, ui: Ui, width: usize) -> String {
        let expanded = self.expanded;
        let mut counts = [0; 4];
        let mut failed = 0;
        let mut stopped = 0;
        let mut details = String::new();
        let mut problem = None;
        let lead = format!("\n{}", ui.paint(Rule, " │  "));
        let indent = format!("\n{}", ui.paint(Rule, " │    "));
        let prompt = ui.paint(Shell, "$ ");
        for (
            idx,
            Call {
                cmd,
                output,
                description,
                file,
            },
        ) in self.calls.iter().enumerate()
        {
            let full = file
                .as_ref()
                .filter(|_| expanded)
                .and_then(|path| crate::bash::capture(path.parent()?, path.file_name()?.to_str()?))
                .map(|text| clean(&text));
            let output = full.as_ref().unwrap_or(output);
            let (kind, n) = classify(cmd);
            counts[kind] += n;
            let running = self.running && idx + 1 == self.calls.len();
            let interrupted =
                output.starts_with("[interrupted;") || output.starts_with("[stopped;");
            let ok = output
                .lines()
                .next_back()
                .is_some_and(|s| s.starts_with("[exit 0,"));
            stopped += usize::from(interrupted);
            failed += usize::from(!running && !ok && !interrupted);
            if !expanded {
                // Keep the most recent failure visible even if later calls succeeded.
                if !running && !ok && (!interrupted || failed == 0) {
                    problem = Some(&self.calls[idx]);
                }
                continue;
            }
            if !description.is_empty() {
                details += &lead;
                details += &ui.paint(Dim, description);
            }
            details += &lead;
            details += &prompt;
            details += &cmd.replace('\n', &indent);
            let mut lines = output.lines().peekable();
            while let Some(line) = lines.next() {
                let tone = if lines.peek().is_none() && !ok && !interrupted {
                    Error
                } else {
                    Dim
                };
                details += &indent;
                details += &ui.paint(tone, line);
            }
        }
        if !expanded && (!self.running || problem.is_some()) {
            let (calls, prefix, room) = if let Some(call) = problem {
                let room = width.saturating_sub(6);
                details += &lead;
                details += &prompt;
                details += &command_preview(&call.cmd, room);
                (std::slice::from_ref(call), &indent, room)
            } else {
                (self.calls.as_slice(), &lead, width.saturating_sub(4))
            };
            // The last line is the exit status, not part of the group's two-line preview.
            let mut lines = calls.iter().flat_map(|call| {
                let mut lines = call.output.lines();
                lines.next_back();
                lines
            });
            let preview: Vec<_> = lines
                .by_ref()
                .take(2)
                .map(|s| s.replace('\t', "    "))
                .collect();
            // Strip shared padding only in the preview. Preserve relative indentation.
            let margin = preview
                .iter()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.len() - s.trim_start_matches(' ').len())
                .min()
                .unwrap_or(0);
            for line in preview {
                details += prefix;
                details += &ui.paint(Dim, &fit(line.get(margin..).unwrap_or_default(), room));
            }
            if lines.next().is_some() {
                details += prefix;
                details += &ui.paint(Dim, "…");
            }
            if let Some(status) = problem.and_then(|call| call.output.lines().next_back()) {
                details += &indent;
                details += &ui.paint(if failed == 0 { Dim } else { Error }, &fit(status, room));
            }
        }
        let mut summary = ui.paint(Rule, " ├─ ");
        let mut first = true;
        for (n, (past, present, noun, plural)) in counts.into_iter().zip([
            ("read", "reading", "file", "files"),
            ("searched for", "searching for", "pattern", "patterns"),
            ("listed", "listing", "directory", "directories"),
            ("ran", "running", "command", "commands"),
        ]) {
            if n == 0 {
                continue;
            }
            let verb = if self.running { present } else { past };
            let lead = if first {
                first = false;
                let mut lead = format!("{verb} ");
                lead[..1].make_ascii_uppercase();
                lead
            } else {
                format!(", {verb} ")
            };
            let noun = if n == 1 { noun } else { plural };
            if self.running {
                summary += &format!("{lead}{n} {noun}");
            } else {
                summary += &ui.paint(Dim, &lead);
                summary += &ui.paint(DimBold, &n.to_string());
                summary += &ui.paint(Dim, &format!(" {noun}"));
            }
        }
        if stopped > 0 {
            summary += &ui.paint(Dim, &format!(" · {stopped} stopped"));
        }
        if self.running {
            summary.push('…');
        }
        if failed > 0 {
            summary += &ui.paint(Error, &format!(" · {failed} failed"));
        }
        summary + &details
    }
}
// Presentation only: never infer permission or the actual targets from this classification.
fn classify(cmd: &str) -> (usize, usize) {
    if cmd.contains([';', '|', '&', '>', '<', '`', '$']) {
        return (3, 1);
    }
    let words = shlex::split(cmd).unwrap_or_default();
    let Some((program, args)) = words.split_first() else {
        return (3, 1);
    };
    match program.rsplit('/').next().unwrap_or_default() {
        "cat" | "bat" => (
            0,
            args.iter().filter(|w| !w.starts_with('-')).count().max(1),
        ),
        "head" | "tail" | "less" | "wc" | "nl" => (0, 1),
        "sed" if args.iter().any(|w| w == "-n") => (0, 1),
        "rg" if args.iter().any(|w| w == "--files") => (2, 1),
        "grep" | "rg" | "ag" | "ack" => (1, 1),
        "git" if args.first().is_some_and(|w| w == "grep") => (1, 1),
        "ls" | "tree" | "find" | "fd" => (2, 1),
        _ => (3, 1),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn plain() -> Ui {
        let mut ui = Ui::new(Default::default());
        ui.live = false;
        ui
    }
    #[test]
    fn completed_summary_follows_theme_changes() {
        use crate::style::{Theme, recolor};
        let mut group = Group::default();
        for _ in 0..3 {
            group.push("echo ok", "[exit 0, 0.1s]", "", None);
        }
        let mut dark = Ui::new(Theme::Dark);
        let mut light = Ui::new(Theme::Light);
        dark.live = true;
        light.live = true;
        let mut line = group.render(dark, 80);
        assert_eq!(clean(&line), " ├─ Ran 3 commands");
        recolor(&mut line, true);
        assert_eq!(line, group.render(light, 80));
        assert!(line.contains(&light.paint(DimBold, "3")));
    }
    #[test]
    fn running_is_replaced_by_stopped_in_the_same_group() {
        let mut g = Group::default();
        g.push("echo x", "", "", None);
        g.running = true;
        let folded = g.render(plain(), 80);
        assert!(
            !folded.contains("echo x"),
            "activity already shows the command: {folded}"
        );
        assert!(folded.contains("Running 1 command…"));
        g.expanded = true;
        assert_eq!(g.render(plain(), 80).matches("$ echo x").count(), 1);
        g.push("echo x", "[interrupted; result unknown]", "", None);
        let s = g.render(plain(), 80);
        assert!(
            s.contains("1 stopped") && !s.contains("failed") && s.matches("$ echo x").count() == 1
        );
    }
    #[test]
    fn compact_preview_has_one_two_line_budget_for_the_group() {
        let mut group = Group::default();
        group.push("one", "first\n[exit 0, 0s]", "", None);
        group.push("two", "second\n[exit 0, 0s]", "", None);
        let short = group.render(plain(), 80);
        assert_eq!(short, " ├─ Ran 2 commands\n │  first\n │  second");
        group.push("three", "third\nfourth\n[exit 0, 0s]", "", None);
        assert_eq!(
            group.render(plain(), 80),
            " ├─ Ran 3 commands\n │  first\n │  second\n │  …"
        );
        group.expanded = true;
        assert!(group.render(plain(), 80).contains("third\n │    fourth"));
    }
    #[test]
    fn folded_multiline_failure_keeps_the_script_out_of_the_command_row() {
        let mut group = Group::default();
        group.push(
            "python3 - <<'PY'\nprint(123)\nPY",
            "    one\n      two\n    three\n[exit 101, 6.8s]",
            "",
            None,
        );
        assert_eq!(
            group.render(plain(), 80),
            " ├─ Ran 1 command · 1 failed\n │  $ python3 - <<'PY' …\n │    one\n │      two\n │    …\n │    [exit 101, 6.8s]"
        );
        group.expanded = true;
        let expanded = group.render(plain(), 80);
        assert!(expanded.contains(" │    print(123)\n │    PY"));
        assert!(expanded.contains(" │        one\n │          two\n │        three"));
    }
    #[test]
    fn compact_preview_prioritizes_the_latest_failure() {
        let mut group = Group::default();
        group.push("first", "old\n[exit 1, 0s]", "", None);
        group.push(
            "second",
            "line one\nline two\nhidden\n[exit 2, 0s]",
            "",
            None,
        );
        group.push("third", "ok\n[exit 0, 0s]", "", None);
        let preview = group.render(plain(), 80);
        assert!(preview.contains("2 failed") && preview.contains("$ second"));
        assert!(
            !preview.contains("first") && !preview.contains("hidden"),
            "{preview}"
        );
        assert!(
            preview.contains("line one\n │    line two\n │    …") && preview.contains("[exit 2,")
        );
        group.expanded = true;
        let full = group.render(plain(), 80);
        assert!(full.contains("first") && full.contains("hidden") && full.contains("$ third"));
    }
    #[test]
    fn group() {
        let mut g = Group::default();
        for c in ["cat a b", "rg pattern", "ls"] {
            g.push(c, "body\n[exit 0, 0.1s]", "", None);
        }
        g.push("false", "oops\n[exit 1, 0.0s]", "", None);
        let s = g.render(plain(), 80);
        assert!(s.contains("Read 2 files, searched for 1 pattern, listed 1 directory"));
        assert!(s.contains("1 failed") && s.contains("oops") && !s.contains("body"));
        g.expanded = true;
        assert_eq!(g.render(plain(), 80).matches("body").count(), 3);
    }
}
