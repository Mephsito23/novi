use crate::style::{clean, single};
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
    pub fn render(&self, expanded: bool) -> String {
        let mut counts = [0; 4];
        let mut failed = 0;
        let mut stopped = 0;
        let mut details = String::new();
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
            if self.running && idx + 1 == self.calls.len() {
                if expanded {
                    details += &format!("\n │  $ {}", cmd.replace('\n', "\n │    "));
                }
                continue;
            }
            let interrupted =
                output.starts_with("[interrupted;") || output.starts_with("[stopped;");
            if interrupted {
                stopped += 1;
            }
            let ok = output
                .lines()
                .last()
                .is_some_and(|s| s.starts_with("[exit 0,"));
            failed += usize::from(!ok && !interrupted);
            if expanded || !ok && failed <= 3 {
                if !description.is_empty() {
                    details += &format!("\n │  {description}");
                }
                details += &format!("\n │  $ {}", cmd.replace('\n', "\n │    "));
                let skip = if expanded {
                    0
                } else {
                    output.lines().count().saturating_sub(9)
                };
                if skip > 0 {
                    details += &format!("\n │    … {skip} earlier lines");
                }
                for line in output.lines().skip(skip) {
                    details += "\n │    ";
                    details += line;
                }
            }
        }
        let mut parts = vec![];
        for (n, (past, present, noun, plural)) in counts.into_iter().zip([
            ("read", "reading", "file", "files"),
            ("searched for", "searching for", "pattern", "patterns"),
            ("listed", "listing", "directory", "directories"),
            ("ran", "running", "command", "commands"),
        ]) {
            if n > 0 {
                let verb = if self.running { present } else { past };
                parts.push(format!("{verb} {n} {}", if n == 1 { noun } else { plural }));
            }
        }
        let mut summary = parts.join(", ");
        if let Some(first) = summary.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        if stopped > 0 {
            summary += &format!(" · {stopped} stopped");
        }
        if self.running {
            summary.push('…');
        }
        if failed > 0 {
            summary += &format!(" · {failed} failed");
        }
        if !expanded && failed > 3 {
            details += &format!("\n │    … and {} more failed", failed - 3);
        }
        format!(" ├─ {summary}{details}")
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
    #[test]
    fn running_is_replaced_by_stopped_in_the_same_group() {
        let mut g = Group::default();
        g.push("echo x", "", "", None);
        g.running = true;
        let folded = g.render(false);
        assert!(
            !folded.contains("echo x"),
            "activity already shows the command: {folded}"
        );
        assert!(folded.contains("Running 1 command…"));
        assert_eq!(g.render(true).matches("$ echo x").count(), 1);
        g.push("echo x", "[interrupted; result unknown]", "", None);
        let s = g.render(true);
        assert!(
            s.contains("1 stopped") && !s.contains("failed") && s.matches("$ echo x").count() == 1
        );
    }
    #[test]
    fn group() {
        let mut g = Group::default();
        for c in ["cat a b", "rg pattern", "ls"] {
            g.push(c, "body\n[exit 0, 0.1s]", "", None);
        }
        g.push("false", "oops\n[exit 1, 0.0s]", "", None);
        let s = g.render(false);
        assert!(s.contains("Read 2 files, searched for 1 pattern, listed 1 directory"));
        assert!(s.contains("1 failed") && s.contains("oops") && !s.contains("body"));
        assert_eq!(g.render(true).matches("body").count(), 3);
    }
}
