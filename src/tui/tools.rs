use super::ToolDisplay;
use crate::style::{
    Tone::{Dim, DimBold, Error, Rule},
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
    display: ToolDisplay,
    output: String,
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
    pub fn running_tool(&self) -> Option<&ToolDisplay> {
        self.calls
            .last()
            .filter(|_| self.running)
            .map(|call| &call.display)
    }

    pub fn push(&mut self, display: ToolDisplay, output: &str, file: Option<std::path::PathBuf>) {
        if self.running {
            self.calls.pop();
            self.running = false;
        }
        self.calls.push(Call {
            display,
            output: clean(output),
            file,
        });
    }
    pub fn render(&self, ui: Ui, width: usize) -> String {
        let expanded = self.expanded;
        let mut counts = [0; 10];
        let mut failed = 0;
        let mut stopped = 0;
        let mut details = String::new();
        let mut problem = None;
        let lead = format!("\n{}", ui.paint(Rule, " │  "));
        let indent = format!("\n{}", ui.paint(Rule, " │    "));
        for (
            idx,
            Call {
                display,
                output,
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
            let running = self.running && idx + 1 == self.calls.len();
            let interrupted =
                output.starts_with("[interrupted;") || output.starts_with("[stopped;");
            let ok = output
                .lines()
                .next_back()
                .is_some_and(|s| s.starts_with("[exit 0,"));
            if running || ok || display.name == "bash" {
                let (kind, n) = classify(display);
                counts[kind] += n;
            }
            stopped += usize::from(interrupted);
            failed += usize::from(!running && !ok && !interrupted);
            if !expanded {
                // Keep the most recent failure visible even if later calls succeeded.
                if !running && !ok && (!interrupted || failed == 0) {
                    problem = Some(&self.calls[idx]);
                }
                continue;
            }
            if !display.description.is_empty() {
                details += &lead;
                details += &ui.paint(Dim, &display.description);
            }
            details += &lead;
            details += &display.prompt(ui);
            details += &display.command.replace('\n', &indent);
            let mut lines = output.lines().peekable();
            while let Some(line) = lines.next() {
                let tone = if lines.peek().is_none() && !ok && !interrupted {
                    Error
                } else {
                    Dim
                };
                details += &indent;
                if lines.peek().is_none() {
                    details += &ui.paint(tone, &display.status(line));
                } else {
                    details += &ui.paint(tone, line);
                }
            }
        }
        if let Some(call) = problem {
            let room = width.saturating_sub(6);
            details += &lead;
            details += &call.display.prompt(ui);
            details += &command_preview(&call.display.command, room);
            let mut lines = call.output.lines();
            let status = lines.next_back();
            let mut preview: Vec<_> = lines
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
            for line in &mut preview {
                line.drain(..line.floor_char_boundary(margin));
            }
            if lines.next().is_some()
                && let Some(last) = preview.last_mut()
            {
                last.push_str(" …");
            }
            for line in preview {
                details += &indent;
                details += &ui.paint(Dim, &fit(&line, room));
            }
            if let Some(status) = status {
                let status = call.display.status(status);
                details += &indent;
                details += &ui.paint(if failed == 0 { Dim } else { Error }, &fit(&status, room));
            }
        }
        let mut summary = ui.paint(Rule, " ├─ ");
        let mut first = true;
        for (n, (past, present, noun, plural)) in counts.into_iter().zip([
            ("read", "reading", "file", "files"),
            ("searched for", "searching for", "pattern", "patterns"),
            ("listed", "listing", "directory", "directories"),
            (
                "searched for",
                "searching for",
                "path pattern",
                "path patterns",
            ),
            (
                "searched for",
                "searching for",
                "AST pattern",
                "AST patterns",
            ),
            ("outlined", "outlining", "file", "files"),
            ("edited", "editing", "file", "files"),
            ("wrote", "writing", "file", "files"),
            ("viewed", "viewing", "image", "images"),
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
        if first {
            summary += &ui.paint(Dim, "Tool calls");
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
fn classify(display: &ToolDisplay) -> (usize, usize) {
    let native = match display.name {
        "read" => 0,
        "search" => 1,
        "glob" => 3,
        "ast_search" => 4,
        "symbols" => 5,
        "edit" => 6,
        "write" => 7,
        "view_image" => 8,
        _ => 9,
    };
    if display.name != "bash" {
        return (native, display.count);
    }
    let cmd = &display.command;
    if cmd.contains([';', '|', '&', '>', '<', '`', '$']) {
        return (9, 1);
    }
    let words = shlex::split(cmd).unwrap_or_default();
    let Some((program, args)) = words.split_first() else {
        return (9, 1);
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
        _ => (9, 1),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn bash(cmd: &str) -> ToolDisplay {
        ToolDisplay {
            name: "bash",
            command: cmd.into(),
            description: String::new(),
            count: 1,
        }
    }
    fn plain() -> Ui {
        let mut ui = Ui::new(Default::default());
        ui.live = false;
        ui
    }
    #[test]
    fn native_activity_and_details_use_real_tool_names() {
        use serde_json::json;
        for (name, activity, summary) in [
            ("read", "Reading file", "Read 1 file"),
            ("write", "Writing file", "Wrote 1 file"),
            ("edit", "Editing file", "Edited 1 file"),
            ("search", "Searching text", "Searched for 1 pattern"),
            (
                "ast_search",
                "Searching syntax trees",
                "Searched for 1 AST pattern",
            ),
            ("glob", "Finding files", "Searched for 1 path pattern"),
            ("symbols", "Outlining code", "Outlined 1 file"),
            ("view_image", "Viewing image", "Viewed 1 image"),
        ] {
            let args = json!({"path":"demo.rs","content":"private-body","new":"secret-edit"});
            let display =
                ToolDisplay::new(&json!({"name":name,"arguments":args.to_string()}), None);
            let mut g = Group::default();
            g.push(display.clone(), "", None);
            g.running = true;
            assert_eq!(g.running_tool().unwrap().activity(), activity);
            g.push(display, "example\n[exit 0, 0.1s]", None);
            assert_eq!(g.render(plain(), 80), format!(" ├─ {summary}"));
            g.expanded = true;
            let details = g.render(plain(), 80);
            assert!(
                details.contains(&format!("› {name} \"demo.rs\"")),
                "{details}"
            );
            assert!(details.contains("Done · 0.1s"));
            assert!(
                !details.contains("$ ")
                    && !details.contains("private-body")
                    && !details.contains("secret-edit")
            );
        }
    }
    #[test]
    fn failed_native_write_never_claims_it_wrote_a_file() {
        let mut g = Group::default();
        let display = ToolDisplay {
            name: "write",
            command: "write demo".into(),
            ..bash("")
        };
        g.push(display, "permission denied\n[exit 1, 0.1s]", None);
        let preview = g.render(plain(), 80);
        assert!(
            preview.contains("1 failed")
                && preview.contains("› write demo")
                && preview.contains("Failed · 0.1s")
        );
        assert!(!preview.contains("Wrote"));
        g.push(bash("read name"), "[exit 0, 0s]", None);
        assert!(g.render(plain(), 80).contains("Ran 1 command"));
    }
    #[test]
    fn completed_summary_follows_theme_changes() {
        use crate::style::{Theme, recolor};
        let mut group = Group::default();
        for _ in 0..3 {
            group.push(bash("echo ok"), "[exit 0, 0.1s]", None);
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
        g.push(bash("echo x"), "", None);
        g.running = true;
        let folded = g.render(plain(), 80);
        assert!(
            !folded.contains("echo x"),
            "activity already shows the command: {folded}"
        );
        assert!(folded.contains("Running 1 command…"));
        g.expanded = true;
        assert_eq!(g.render(plain(), 80).matches("$ echo x").count(), 1);
        g.push(bash("echo x"), "[interrupted; result unknown]", None);
        let s = g.render(plain(), 80);
        assert!(
            s.contains("1 stopped") && !s.contains("failed") && s.matches("$ echo x").count() == 1
        );
    }
    #[test]
    fn successful_group_keeps_raw_output_behind_the_summary() {
        let mut group = Group::default();
        group.push(bash("one"), "---\nname: ponytail\n---\n[exit 0, 0s]", None);
        group.push(bash("two"), "second\n[exit 0, 0s]", None);
        assert_eq!(group.render(plain(), 80), " ├─ Ran 2 commands");
        group.expanded = true;
        let full = group.render(plain(), 80);
        assert!(full.contains("---\n │    name: ponytail\n │    ---"));
        assert!(full.contains("$ two\n │    second"));
    }
    #[test]
    fn folded_multiline_failure_keeps_the_script_out_of_the_command_row() {
        let mut group = Group::default();
        group.push(
            bash("python3 - <<'PY'\nprint(123)\nPY"),
            "    one\n      two\n    three\n[exit 101, 6.8s]",
            None,
        );
        assert_eq!(
            group.render(plain(), 80),
            " ├─ Ran 1 command · 1 failed\n │  $ python3 - <<'PY' …\n │    one\n │      two …\n │    [exit 101, 6.8s]"
        );
        group.expanded = true;
        let expanded = group.render(plain(), 80);
        assert!(expanded.contains(" │    print(123)\n │    PY"));
        assert!(expanded.contains(" │        one\n │          two\n │        three"));
    }
    #[test]
    fn compact_preview_prioritizes_the_latest_failure() {
        let mut group = Group::default();
        group.push(bash("first"), "old\n[exit 1, 0s]", None);
        group.push(
            bash("second"),
            "line one\nline two\nhidden\n[exit 2, 0s]",
            None,
        );
        group.push(bash("third"), "ok\n[exit 0, 0s]", None);
        let preview = group.render(plain(), 80);
        assert!(preview.contains("2 failed") && preview.contains("$ second"));
        assert!(
            !preview.contains("first") && !preview.contains("hidden"),
            "{preview}"
        );
        assert!(preview.contains("line one\n │    line two …") && preview.contains("[exit 2,"));
        group.expanded = true;
        let full = group.render(plain(), 80);
        assert!(full.contains("first") && full.contains("hidden") && full.contains("$ third"));
    }
    #[test]
    fn group() {
        let mut g = Group::default();
        for c in ["cat a b", "rg pattern", "ls"] {
            g.push(bash(c), "body\n[exit 0, 0.1s]", None);
        }
        g.push(bash("false"), "oops\n[exit 1, 0.0s]", None);
        let s = g.render(plain(), 80);
        assert!(s.contains("Read 2 files, searched for 1 pattern, listed 1 directory"));
        assert!(s.contains("1 failed") && s.contains("oops") && !s.contains("body"));
        g.expanded = true;
        assert_eq!(g.render(plain(), 80).matches("body").count(), 3);
    }
}
