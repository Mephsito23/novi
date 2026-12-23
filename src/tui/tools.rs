use crate::style::{clean, single};
#[derive(Default)]
pub(super) struct Group {
    pub at: usize,
    calls: Vec<(String, String, String)>,
}
impl Group {
    pub fn push(&mut self, command: &str, output: &str, description: &str) {
        self.calls
            .push((clean(command), clean(output), single(description)));
    }
    pub fn render(&self, expanded: bool) -> String {
        let mut counts = [0; 4];
        let mut failed = 0;
        let mut details = String::new();
        for (cmd, output, description) in &self.calls {
            let (kind, n) = classify(cmd);
            counts[kind] += n;
            let ok = output
                .lines()
                .last()
                .is_some_and(|s| s.starts_with("[exit 0,"));
            failed += usize::from(!ok);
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
        for (n, (verb, noun, plural)) in counts.into_iter().zip([
            ("read", "file", "files"),
            ("searched for", "pattern", "patterns"),
            ("listed", "directory", "directories"),
            ("ran", "command", "commands"),
        ]) {
            if n > 0 {
                parts.push(format!("{verb} {n} {}", if n == 1 { noun } else { plural }));
            }
        }
        let mut summary = parts.join(", ");
        if let Some(first) = summary.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        if let [(.., desc)] = self.calls.as_slice()
            && !desc.is_empty()
            && !expanded
            && failed == 0
        {
            summary += &format!(" · {desc}");
        }
        if failed > 0 {
            summary += &format!(" · {failed} failed");
        }
        if !expanded && failed > 3 {
            details += &format!("\n │    … and {} more failed", failed - 3);
        }
        format!(" ├─ {summary} · Ctrl+O{details}")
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
    fn group() {
        let mut g = Group::default();
        for c in ["cat a b", "rg pattern", "ls"] {
            g.push(c, "body\n[exit 0, 0.1s]", "");
        }
        g.push("false", "oops\n[exit 1, 0.0s]", "");
        let s = g.render(false);
        assert!(s.contains("Read 2 files, searched for 1 pattern, listed 1 directory"));
        assert!(s.contains("1 failed") && s.contains("oops") && !s.contains("body"));
        assert_eq!(g.render(true).matches("body").count(), 3);
    }
}
