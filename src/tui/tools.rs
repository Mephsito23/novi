use super::ToolDisplay;
use crate::markdown::{highlight, highlighter};
use crate::style::{
    Tone::{self, Code, Dim, DimBold, Error, Rule, Success},
    Ui, clean, fit, single,
};

pub(super) const EXPAND: &str = "▸ Expand";
pub(super) const COLLAPSE: &str = "▾ Collapse";

// Only the final, generated status line is metadata. Keep timeouts, hook
// errors, interruptions and any similar-looking command output visible.
pub(super) fn split_exit(output: &str) -> (&str, &str) {
    let (body, tail) = output.rsplit_once('\n').unwrap_or(("", output));
    if let Some((_, time)) = tail
        .strip_prefix("[exit ")
        .and_then(|s| s.strip_suffix(']'))
        .and_then(|s| s.rsplit_once(", "))
        && let Some(seconds) = time.strip_suffix('s').and_then(|s| s.parse::<f64>().ok())
        && seconds.is_finite()
    {
        return (body, if seconds >= 1.0 { time } else { "" });
    }
    (output, "")
}

pub(super) fn shared_shell(text: &str) -> (&str, &str) {
    let text = text
        .strip_prefix("I ran this command myself:\n")
        .unwrap_or(text);
    text.split_once('\n').unwrap_or((text, ""))
}

pub(super) fn clock(time: &str) -> String {
    if time.is_empty() {
        String::new()
    } else {
        format!(" · {time}")
    }
}

pub(super) fn command_preview(cmd: &str, width: usize) -> String {
    let mut lines = cmd.trim().lines();
    let mut first = single(lines.next().unwrap_or_default());
    if lines.next().is_some() {
        first.push_str(" …");
    }
    fit(&first, width)
}

// Only interpret +/- inside a unified hunk, not in file headers or ordinary logs.
#[derive(Default)]
pub(super) struct Diff {
    old: usize,
    new: usize,
}
impl Diff {
    pub fn tone(&mut self, line: &str) -> Tone {
        if let Some(header) = line.strip_prefix("@@ -")
            && let Some((ranges, _)) = header.split_once(" @@")
            && let Some((old, new)) = ranges.split_once(" +")
        {
            let count = |range: &str| {
                let (start, n) = range.split_once(',').unwrap_or((range, "1"));
                start.parse::<usize>().ok()?;
                n.parse().ok()
            };
            if let (Some(old), Some(new)) = (count(old), count(new)) {
                *self = Self { old, new };
                return Code;
            }
        }
        match line.as_bytes().first() {
            Some(b'+') if self.new > 0 => {
                self.new -= 1;
                Success
            }
            Some(b'-') if self.old > 0 => {
                self.old -= 1;
                Error
            }
            Some(b' ') if self.old > 0 && self.new > 0 => {
                self.old -= 1;
                self.new -= 1;
                Dim
            }
            Some(b'\\') => Dim,
            _ => {
                *self = Self::default();
                Dim
            }
        }
    }
}

fn numbered(line: &str) -> Option<(usize, &str)> {
    let (number, body) = line.split_once(" | ")?;
    Some((number.parse().ok()?, body))
}

fn render_source(ui: Ui, mut lines: std::str::Lines<'_>, indent: &str, out: &mut String) {
    let mut syntax = None;
    let mut lang = "";
    let mut next = None;
    while let Some(line) = lines.next() {
        *out += indent;
        if let Some((number, body)) = numbered(line) {
            if next != Some(number) {
                syntax = highlighter(ui, lang);
            }
            next = number.checked_add(1);
            *out += &ui.paint(Dim, &line[..line.len() - body.len()]);
            *out += &highlight(ui, &mut syntax, body);
        } else if lines.clone().next().and_then(numbered).is_some() {
            // read appends a line count; search and ast_search print just the path.
            let path = line
                .strip_suffix(" lines)")
                .and_then(|s| s.rsplit_once(" ("))
                .map_or(line, |(path, _)| path);
            lang = std::path::Path::new(path)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            next = None;
            *out += &ui.paint(DimBold, line);
        } else {
            *out += &ui.paint(Dim, line);
        }
    }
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
    // Only live calls opt in. Manual toggles take ownership of the window.
    pub auto_preview: bool,
    pub window: Option<super::screen::ToolWindow>,
    pub end_row: usize,
    // Local shell results own a prompt and output, independent of model calls.
    pub shell: Option<(String, String)>,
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
        if let Some(window) = &mut self.window {
            window.new_output();
        }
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
    pub fn render(&mut self, ui: Ui, width: usize) -> String {
        let expanded = self.expanded || self.window.is_some();
        if let Some((header, body)) = &mut self.shell {
            crate::style::recolor(header, ui.light());
            let mut result = header.clone();
            if expanded {
                let indent = ui.paint(Rule, " │    ");
                let mut details = String::new();
                let mut diff = Diff::default();
                for line in body.lines() {
                    details.push('\n');
                    details += &indent;
                    details += &ui.paint(diff.tone(line), line);
                }
                if let Some(window) = &mut self.window {
                    window.layout(ui, width, &details);
                } else {
                    result += &details;
                }
            }
            return result;
        }
        let first_running = self.running && self.calls.len() == 1;
        let mut counts = [0; 13];
        let (mut added, mut removed) = (0usize, 0usize);
        let mut complete = true;
        let mut has_error = false;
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
            let latest = idx + 1 == self.calls.len();
            let show = expanded && (!self.auto_preview || latest);
            let full = file
                .as_ref()
                .filter(|_| show)
                .and_then(|path| crate::bash::capture(path.parent()?, path.file_name()?.to_str()?))
                .map(|text| clean(&text));
            let output = full.as_ref().unwrap_or(output);
            let running = self.running && latest;
            let interrupted =
                output.starts_with("[interrupted;") || output.starts_with("[stopped;");
            let status = output.lines().next_back().unwrap_or_default();
            let ok = status.starts_with("[exit 0,");
            let ran = display.name == "bash"
                && (status.starts_with("[exit ") || status.starts_with("[killed after "));
            let (body, time) = split_exit(output);
            let lines = body.lines();
            let changed = ok && matches!(display.name, "edit" | "write");
            // Once the group has history, only committed calls belong in the summary.
            if first_running || (!running && (ok || ran)) {
                let (kind, n) = classify(display);
                counts[kind] += n;
            }
            stopped += usize::from(interrupted);
            has_error |= !running && !ok && !interrupted;
            if !show && !changed {
                // Keep the most recent failure visible only in the folded group.
                if !expanded && !running && !ok && (!interrupted || !has_error) {
                    problem = Some(&self.calls[idx]);
                }
                continue;
            }
            if show {
                if !display.description.is_empty() {
                    details += &lead;
                    details += &ui.paint(Dim, &display.description);
                }
                details += &lead;
                details += &display.prompt(ui);
                let mut command = display.command.split('\n');
                details += &ui.paint(Dim, command.next().unwrap_or_default());
                details += &ui.paint(Dim, &clock(time));
                for line in command {
                    details += &indent;
                    details += &ui.paint(Dim, line);
                }
            }
            if ok && matches!(display.name, "read" | "search" | "ast_search") {
                render_source(ui, lines, &indent, &mut details);
            } else {
                let mut diff = Diff::default();
                for line in lines {
                    let tone = if changed || display.name == "bash" {
                        diff.tone(line)
                    } else {
                        Dim
                    };
                    if changed {
                        match tone {
                            Success => added += 1,
                            Error => removed += 1,
                            _ if line.starts_with("…[")
                                || line.ends_with(" [diff omitted for large file]") =>
                            {
                                complete = false
                            }
                            _ => {}
                        }
                    }
                    if show {
                        details += &indent;
                        details += &ui.paint(tone, line);
                    }
                }
            }
        }
        if let Some(call) = problem {
            let room = width.saturating_sub(6);
            details += &lead;
            details += &call.display.prompt(ui);
            let (body, time) = split_exit(&call.output);
            let clock = clock(time);
            let command = command_preview(
                &call.display.command,
                room.saturating_sub(clock.chars().count()),
            );
            details += &ui.paint(Dim, &command);
            details += &ui.paint(Dim, &clock);
            let mut lines = body.lines();
            let timeout = if lines
                .clone()
                .next_back()
                .is_some_and(|s| s.starts_with("[killed after "))
            {
                lines.next_back()
            } else {
                None
            };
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
            if let Some(timeout) = timeout {
                details += &indent;
                details += &ui.paint(Error, &fit(timeout, room));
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
            ("created", "creating", "directory", "directories"),
            ("moved", "moving", "path", "paths"),
            ("deleted", "deleting", "path", "paths"),
        ]) {
            if n == 0 {
                continue;
            }
            let verb = if first_running { present } else { past };
            let lead = if first {
                first = false;
                let mut lead = format!("{verb} ");
                lead[..1].make_ascii_uppercase();
                lead
            } else {
                format!(", {verb} ")
            };
            let noun = if n == 1 { noun } else { plural };
            summary += &ui.paint(Dim, &format!("{lead}{n} {noun}"));
        }
        if first {
            summary += &ui.paint(Dim, "Tool calls");
        }
        if complete && added + removed > 0 {
            summary += &ui.paint(Dim, " · ");
            summary += &ui.paint(Success, &format!("+{added}"));
            summary.push(' ');
            summary += &ui.paint(Error, &format!("-{removed}"));
        }
        if stopped > 0 {
            summary += &ui.paint(Dim, &format!(" · {stopped} stopped"));
        }
        if first_running {
            summary += &ui.paint(Dim, "…");
        }
        if !expanded
            && problem.is_none()
            && let [call] = self.calls.as_slice()
        {
            summary += &ui.paint(Dim, &clock(split_exit(&call.output).1));
        }
        if let Some(window) = &mut self.window {
            window.layout(ui, width, &details);
            summary
        } else {
            summary + &details
        }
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
        "mkdir" => 10,
        "move" => 11,
        "delete" => 12,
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
            ("mkdir", "Creating directory", "Created 1 directory"),
            ("move", "Moving path", "Moved 1 path"),
            ("delete", "Deleting path", "Deleted 1 path"),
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
            assert!(!details.contains("0.1s") && !details.contains("Done ·"));
            assert!(
                !details.contains("$ ")
                    && !details.contains("private-body")
                    && !details.contains("secret-edit")
            );
        }
    }
    #[test]
    fn expanded_code_keeps_numbering_and_highlights_each_file() {
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        for name in ["read", "search", "ast_search"] {
            let mut g = Group::default();
            let suffix = if name == "read" { " (42 lines)" } else { "" };
            let output = format!(
                "dir/a.rs{suffix}\n8 | fn main() {{ /*\ndir/b.py{suffix}\n42 | def test():\n[exit 0, 0.1s]"
            );
            g.push(ToolDisplay { name, ..bash(name) }, &output, None);
            assert!(!g.render(ui, 80).contains("main"));
            g.expanded = true;
            let colored = g.render(ui, 80);
            assert_eq!(clean(&colored), g.render(plain(), 80));
            for (prefix, source, language) in [
                ("8 | ", "fn main() { /*", "rs"),
                ("42 | ", "def test():", "py"),
            ] {
                let fence =
                    crate::markdown::render(ui, &format!("```{language}\n{source}\n```"), 80);
                let body = fence.strip_prefix(&ui.paint(Rule, " ├─ ")).unwrap();
                assert!(body.matches("\x1b[38;2;").count() > 1);
                assert!(
                    colored.contains(&(ui.paint(Dim, prefix) + body)),
                    "{colored:?}"
                );
            }
        }
    }
    #[test]
    fn native_diffs_show_totals_and_color_only_the_changed_lines() {
        let mut ui = plain();
        ui.live = true;
        let mut g = Group::default();
        for name in ["edit", "write"] {
            g.push(
                ToolDisplay { name, ..bash(name) },
                "a.rs · 12 bytes\n@@ -1,2 +1,3 @@\n context\n-old\n+new\n+more\n[exit 0, 0.1s]",
                None,
            );
        }
        assert_eq!(
            g.render(plain(), 80),
            " ├─ Edited 1 file, wrote 1 file · +4 -2"
        );
        g.expanded = true;
        let colored = g.render(ui, 80);
        assert_eq!(clean(&colored), g.render(plain(), 80));
        assert!(colored.contains(&ui.paint(Error, "-old")));
        assert!(colored.contains(&ui.paint(Success, "+new")));
        assert!(colored.contains(&ui.paint(Dim, " context")));
        g.expanded = false;
        g.push(
            ToolDisplay {
                name: "edit",
                ..bash("edit")
            },
            "b.rs · 42 bytes\n@@ -0,0 +1,2 @@\n+one\n…[30 chars truncated]…\n[exit 0, 0s]",
            None,
        );
        assert!(!g.render(plain(), 80).contains(" · +"));
    }
    #[test]
    fn diff_colors_stop_at_hunk_boundaries() {
        let mut diff = Diff::default();
        for line in ["--- a/foo", "+++ b/foo", "- note", "@@ -x +y @@", "+ text"] {
            assert!(matches!(diff.tone(line), Dim));
        }
        assert!(matches!(diff.tone("@@ -1 +2 @@ function"), Code));
        assert!(matches!(diff.tone("---old"), Error));
        assert!(matches!(diff.tone("\\ No newline at end of file"), Dim));
        assert!(matches!(diff.tone("+++new"), Success));
        assert!(matches!(diff.tone("+ log"), Dim));
    }
    #[test]
    fn rejected_bash_is_not_counted_as_a_run() {
        let mut group = Group::default();
        group.push(bash("first"), "[exit 1, 0s]", None);
        group.push(
            bash("second"),
            "tool denied by policy; nothing was run",
            None,
        );
        let summary = group.render(plain(), 80);
        assert!(summary.contains("Ran 1 command"), "{summary}");
        assert!(summary.contains("tool denied by policy"));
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
            !preview.contains("failed")
                && preview.contains("› write demo")
                && preview.contains("permission denied")
                && !preview.contains("0.1s")
        );
        assert!(!preview.contains("Wrote"));
        let mut ui = plain();
        ui.live = true;
        for expanded in [false, true] {
            g.expanded = expanded;
            let colored = g.render(ui, 80);
            assert!(colored.contains(&ui.paint(Dim, "write demo")));
            assert!(colored.contains(&ui.paint(Dim, "permission denied")));
        }
        g.expanded = false;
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
        assert!(line.contains(&light.paint(Dim, "Ran 3 commands")));
    }
    #[test]
    fn running_call_does_not_restyle_or_recount_completed_work() {
        let mut ui = plain();
        ui.live = true;
        let mut g = Group::default();
        for (name, count) in [("read", 7), ("search", 6), ("bash", 1)] {
            g.push(
                ToolDisplay {
                    name,
                    count,
                    ..bash("task")
                },
                "[exit 0, 0s]",
                None,
            );
        }
        let summary = g.render(ui, 80);
        assert_eq!(
            clean(&summary),
            " ├─ Read 7 files, searched for 6 patterns, ran 1 command"
        );
        g.push(bash("next"), "", None);
        g.running = true;
        assert_eq!(g.render(ui, 80), summary);
        g.push(bash("next"), "[exit 0, 0s]", None);
        assert_eq!(g.render(ui, 80), summary.replace("1 command", "2 commands"));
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
            " ├─ Ran 1 command\n │  $ python3 - <<'PY' … · 6.8s\n │    one\n │      two …"
        );
        group.expanded = true;
        let expanded = group.render(plain(), 80);
        assert!(expanded.contains(" │    print(123)\n │    PY"));
        assert!(expanded.contains(" │        one\n │          two\n │        three"));
    }
    #[test]
    fn only_durations_of_at_least_one_second_appear_beside_commands() {
        let mut ui = plain();
        ui.live = true;
        for (millis, suffix) in [(900, ""), (999, ""), (1000, " · 1.0s"), (7400, " · 7.4s")] {
            let mut group = Group::default();
            let status = crate::bash::exit_status(101, std::time::Duration::from_millis(millis));
            group.push(bash("cargo test"), &format!("failure\n{status}"), None);
            for expanded in [false, true] {
                group.expanded = expanded;
                let output = group.render(ui, 80);
                assert_eq!(
                    clean(&output),
                    format!(" ├─ Ran 1 command\n │  $ cargo test{suffix}\n │    failure")
                );
                assert!(output.contains(&ui.paint(Dim, suffix)));
            }
        }
        let mut group = Group::default();
        group.push(bash("check"), "[exit 0, 1.2s]", None);
        group.expanded = true;
        assert_eq!(
            group.render(plain(), 80),
            " ├─ Ran 1 command\n │  $ check · 1.2s"
        );
    }
    #[test]
    fn exit_metadata_does_not_hide_errors_or_literal_output() {
        let mut group = Group::default();
        group.push(bash("job"), "[exit 1, 2.0s]\n[exit 0, 1.2s]", None);
        assert_eq!(group.render(plain(), 80), " ├─ Ran 1 command · 1.2s");
        group.expanded = true;
        assert!(
            group
                .render(plain(), 80)
                .ends_with("$ job · 1.2s\n │    [exit 1, 2.0s]")
        );
        for output in [
            "one\ntwo\nthree\n[killed after 5s timeout; effects unknown]",
            "pre_bash rejected; command not run",
        ] {
            let note = output.lines().next_back().unwrap();
            group.push(bash("job"), output, None);
            for expanded in [false, true] {
                group.expanded = expanded;
                assert!(group.render(plain(), 80).contains(note));
            }
        }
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
        assert!(!preview.contains("failed") && preview.contains("$ second"));
        assert!(
            !preview.contains("first") && !preview.contains("hidden"),
            "{preview}"
        );
        assert!(preview.contains("line one\n │    line two …") && !preview.contains("[exit "));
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
        assert!(!s.contains("1 failed") && s.contains("oops") && !s.contains("body"));
        g.expanded = true;
        assert_eq!(g.render(plain(), 80).matches("body").count(), 3);
    }
}
