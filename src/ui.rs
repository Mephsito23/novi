//! Display only. Model input, the session journal and piped answers stay plain.
use crate::{
    session::Info,
    style::{Filter, Tone::*, Ui, clean, fit, single, size},
};
use std::{
    cell::Cell,
    env,
    io::{self, Write},
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContextBar {
    Line,
    #[default]
    Wide,
    Block,
}

impl ContextBar {
    pub(crate) fn width(self, columns: usize) -> usize {
        let wide = matches!(self, Self::Wide);
        match (columns, wide) {
            (0..72, _) => 0,
            (72..90, true) => 16,
            (90..100, true) => 24,
            (100..140, true) => 40,
            (_, true) => 48,
            (72..90, false) => 12,
            (90..100, false) => 16,
            (100..140, false) => 24,
            (_, false) => 32,
        }
    }
    pub(crate) fn draw(self, ui: Ui, n: usize, ratio: f64) -> String {
        if n == 0 {
            return String::new();
        }
        // FreeHand meter.bar uses unrounded percentage for the fill. The
        // whole-cell line and eighth-cell block have different minimums.
        let pct = ratio.clamp(0., 1.) * 100.;
        let cells = pct / 100. * n as f64;
        let gradient = |s: &str| -> String {
            let count = s.chars().count();
            s.chars()
                .enumerate()
                .map(|(i, c)| {
                    let t = (i + 1) as f64 / count as f64;
                    if ratio >= 0.85 && i + 1 == count {
                        ui.paint(Warn, &c.to_string())
                    } else {
                        ui.tint(&c.to_string(), 0.28 + 0.72 * t)
                    }
                })
                .collect()
        };
        if matches!(self, Self::Block) {
            let edge = cells.max(if pct > 0.25 { 0.125 } else { 0. });
            let eighths = (edge * 8.).round_ties_even() as usize;
            let whole = eighths / 8;
            let partial = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"][eighths % 8];
            let filled = format!("{}{partial}", "█".repeat(whole));
            return gradient(&filled) + &ui.paint(Rule, &"█".repeat(n - eighths.div_ceil(8)));
        }
        let filled = (cells.round() as usize).max(usize::from(pct >= 0.5));
        gradient(&"━".repeat(filled)) + &ui.paint(Rule, &"━".repeat(n - filled))
    }
}

#[derive(Clone)]
pub struct Footer {
    pub model: String,
    pub context: Option<u64>,
    pub window: Option<u64>,
    pub estimated: bool,
    pub bar: ContextBar,
    pub cost: Option<f64>,
}

fn tokens(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1000000 => format!("{:.1}k", n as f64 / 1000.),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

impl Footer {
    // Same as FreeHand's context_share: the latest main request already
    // includes cached input. No percentage without both positive values.
    fn level(&self) -> Option<f64> {
        let window = self.window.filter(|&n| n > 0)?;
        let used = self.context.filter(|&n| n > 0 || self.estimated)?;
        Some((used as f64 / window as f64).min(1.0))
    }

    pub fn idle(model: &str) -> Self {
        Self {
            model: model.into(),
            context: None,
            estimated: false,
            bar: ContextBar::default(),
            window: None,
            cost: None,
        }
    }
    pub fn render(&self, ui: Ui, width: usize, busy: bool) -> String {
        let model = single(&self.model);
        let room = width.saturating_sub(4);
        let hint = if busy {
            "   enter queues a message"
        } else {
            "   ? for shortcuts"
        };
        let mut right = String::new();
        let mut cost = self
            .cost
            .filter(|c| *c > 0.)
            .map(|c| format!("   ${c:.3}"))
            .unwrap_or_default();
        let budget = room.saturating_sub(model.width() + 2);
        if let (Some(used), Some(ratio)) = (self.context, self.level()) {
            let count = format!("{}{used}", if self.estimated { "≈" } else { "" });
            let percent = format!("{}%", (ratio * 100.).round_ties_even() as u64);
            let label = format!("{count} · {percent}");
            let space = budget.saturating_sub(label.width() + 9);
            if cost.width() + 8 > space {
                cost.clear();
            }
            let n = self
                .bar
                .width(width + 1)
                .min(space.saturating_sub(cost.width()));
            if n >= 8 {
                right = format!(
                    "{}{} {}",
                    ui.paint(Dim, "context "),
                    self.bar.draw(ui, n, ratio),
                    ui.paint(Dim, &label)
                );
            } else {
                let compact = format!("{count} ctx · {percent}");
                right = ui.paint(
                    Dim,
                    if compact.width() <= budget {
                        &compact
                    } else if label.width() <= budget {
                        &label
                    } else {
                        &percent
                    },
                );
            }
        }
        let mut right_width = clean(&right).width();
        if right_width + 8 > room {
            right.clear();
            right_width = 0;
        }
        if right_width + cost.width() <= budget {
            right_width += cost.width();
            right.push_str(&ui.paint(Dim, &cost));
        }
        let left_room = room.saturating_sub(right_width + 2);
        let short = model.rsplit('/').next().unwrap_or(&model);
        let mut left = fit(
            if model.width() > left_room && short.width() >= 4 {
                short
            } else {
                &model
            },
            left_room,
        );
        for hint in [hint, if busy { "   enter queues" } else { "   /help" }] {
            if left.width() + hint.width() <= left_room {
                left.push_str(hint);
                break;
            }
        }
        let space = room.saturating_sub(left.width() + right_width);
        format!("  {}{}{right}", ui.paint(Dim, &left), " ".repeat(space))
    }
}

impl Ui {
    pub fn status(self, footer: &Footer, info: &Info, provider: &str) {
        let row = |label: &str, value: String| {
            crate::tui::line!(
                "  {}  {}",
                self.paint(Dim, &format!("{label:<12}")),
                single(&value)
            )
        };
        row("Model", format!("{} · {provider}", footer.model));
        let used = info.last_context_tokens.unwrap_or_default();
        let mut context = format!("{used} tokens");
        if let Some(window) = footer.window {
            context.push_str(&format!(
                " of {window} ({:.0}%)",
                100. * used as f64 / window as f64
            ));
        }
        row("Context", context);
        row(
            "This session",
            format!(
                "{} model calls · {} tool calls · {} context edits",
                info.calls(), info.tool_calls, info.context_edits
            ),
        );
        row("Session ID", info.id.clone());
        if info.input_tokens > 0 {
            row(
                "Cache",
                format!(
                    "{:.1}% cached",
                    100. * info.cached_tokens as f64 / info.input_tokens as f64
                ),
            );
        }
        let cost = footer
            .cost
            .map(|n| format!(" · ${n:.4}"))
            .unwrap_or_default();
        row(
            "Tokens",
            format!(
                "in {} ({} cached) · out {}{cost}",
                info.input_tokens, info.cached_tokens, info.output_tokens
            ),
        );
    }

    pub fn banner(self, yes: bool) {
        let w = size().0;
        let path = env::current_dir().unwrap_or_default();
        let path = env::var_os("HOME")
            .and_then(|h| path.strip_prefix(h).ok())
            .map(|p| std::path::Path::new("~").join(p))
            .unwrap_or(path);
        let folder = single(&path.to_string_lossy());
        let logo = if w >= 48 {
            ["██▄   ██", "██ ▀▄ ██", "██   ▀██"]
        } else {
            [""; 3]
        };
        let space = w.saturating_sub(logo[0].width() + 5);
        let label = if yes {
            "Bash · auto-approved"
        } else {
            "Bash · ask before running"
        };
        let title = format!("novi  v{}", env!("CARGO_PKG_VERSION"));
        crate::tui::line!();
        for (i, (text, tone)) in [
            (&*title, Bold),
            (&*folder, Dim),
            (label, if yes { Warn } else { Dim }),
        ]
        .into_iter()
        .enumerate()
        {
            let mark = self.paint([Shell, Accent, Code][i], logo[i]);
            let value = if i == 1 && text.width() > space {
                format!(
                    "…/{}",
                    path.file_name()
                        .map(|n| single(&n.to_string_lossy()))
                        .unwrap_or_default()
                )
            } else {
                text.to_owned()
            };
            crate::tui::line!("  {mark}   {}", self.paint(tone, &fit(&value, space)));
        }
        crate::tui::line!();
    }

    pub fn notice(self, label: &str) {
        if self.live {
            crate::tui::line!(
                " {} {}",
                self.paint(Accent, "◇"),
                self.paint(Dim, &single(label))
            );
        } else {
            crate::tui::line!("{}", clean(label));
        }
    }

    pub fn resume(self, session: &crate::session::Session, footer: &Footer) {
        self.notice(&session.info.label());
        let context = footer
            .level()
            .map(|ratio| {
                format!(
                    " · {}{:.0}% context",
                    if footer.estimated { "≈" } else { "" },
                    ratio * 100.
                )
            })
            .unwrap_or_default();
        let cost = footer
            .cost
            .map(|usd| format!(" · ${usd:.4}"))
            .unwrap_or_default();
        let summary = format!(
            "Resumed · {} model calls · {}{context}{cost}",
            session.info.calls(), footer.model
        );
        if crate::tui::active() {
            let result = crate::tui::replay(session);
            if let Err(err) = result {
                self.notice(&format!("history: {err}"));
            }
            self.notice(&summary);
            return;
        }
        self.notice(&summary);
        if let Some(last) = session
            .transcript
            .items()
            .iter()
            .rev()
            .find(|it| it["role"] == "assistant")
        {
            let text = clean(&crate::session::content_text(&last["content"]));
            let mut excerpt: String = text.chars().take(500).collect();
            if text.len() > excerpt.len() {
                excerpt.push('…');
            }
            if self.live {
                let mut md = Markdown::new();
                crate::tui::line!("{}", md.push(self, &excerpt, true));
            } else {
                crate::tui::line!("novi: {excerpt}");
            }
        }
    }

    pub fn user(self, text: &str) {
        crate::tui::line!("{}", self.user_text(text));
    }
    pub fn user_text(self, text: &str) -> String {
        let text = clean(text);
        let mut lines: Vec<_> = text.lines().collect();
        let gap;
        if lines.len() > 12 {
            gap = format!("… {} more lines", lines.len() - 9);
            lines.splice(6..lines.len() - 3, [gap.as_str()]);
        }
        lines
            .into_iter()
            .enumerate()
            .map(|(i, line)| {
                let mark = if i == 0 {
                    self.paint(Accent, " › ")
                } else {
                    self.paint(Rule, " │ ")
                };
                format!("{mark}{}", self.paint(crate::style::Tone::User, line))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn receipt(self, info: &Info, elapsed: Duration, context: Option<u64>) {
        let width = size().0;
        let mut text = format!("Done in {:.1}s", elapsed.as_secs_f64());
        for s in [
            format!(
                " · {} in · {} out",
                tokens(info.input_tokens),
                tokens(info.output_tokens)
            ),
            format!(" · {} cached", tokens(info.cached_tokens)),
        ] {
            if text.width() + s.width() + 7 <= width {
                text.push_str(&s);
            }
        }
        if let Some(n) = context {
            let ctx = format!(" · {} ctx", tokens(n));
            if text.width() + ctx.width() + 7 <= width {
                text.push_str(&ctx);
            }
        }
        if let Some(cost) = info.cost_usd
            && cost > 0.0
        {
            let price = format!(" · ${cost:.3}");
            if text.width() + price.width() + 7 <= width {
                text.push_str(&price);
            }
        }
        crate::tui::line!(
            "{}{} {}\n",
            self.paint(Rule, " ╰─ "),
            self.paint(Success, "✓"),
            self.paint(Dim, &text)
        );
    }

    pub fn command(self, command: &str, desc: Option<&str>, timeout: u64, confirm: bool) {
        if let Some(s) = desc {
            crate::tui::line!(
                "{}{}",
                self.paint(Rule, " ├─ "),
                self.paint(Dim, &fit(&single(s), size().0.saturating_sub(5)))
            );
        }
        let lead = self.paint(Shell, "$ ");
        if confirm {
            // Do not crop, interpret or hide any part of the command at the permission boundary.
            crate::tui::line!("{}{}{:?}", self.paint(Rule, " │  "), lead, command);
        } else {
            crate::tui::line!(
                "{}{}{}",
                self.paint(Rule, " ├─ "),
                lead,
                fit(&single(command), size().0.saturating_sub(7))
            );
        }
        if timeout != 120 {
            crate::tui::line!("{}", self.paint(Dim, &format!(" │    timeout {timeout}s")));
        }
    }

    pub fn result(self, output: &str) {
        if !self.live {
            return;
        }

        let (body, tail) = output.rsplit_once('\n').unwrap_or(("", output));
        let ok = tail.starts_with("[exit 0,");
        let width = size().0.saturating_sub(7);
        let text = clean(body);
        let lines: Vec<_> = text.lines().collect();
        let skip = lines.len().saturating_sub(if ok { 3 } else { 5 });
        if skip > 0 {
            let suffix = if skip == 1 { "line" } else { "lines" };
            crate::tui::line!(
                "{}",
                self.paint(Dim, &format!(" │    … {skip} earlier {suffix}"))
            );
        }
        for line in &lines[skip..] {
            let tone = if line.starts_with('+') {
                Success
            } else if line.starts_with('-') {
                Error
            } else {
                Dim
            };
            crate::tui::line!(
                "{}{}",
                self.paint(Rule, " │    "),
                self.paint(tone, &fit(&line.replace('\t', "    "), width))
            );
        }
        let tone = if ok { Success } else { Error };
        let status = single(tail);
        crate::tui::line!(
            "{}{}",
            self.paint(Rule, " │  ╰ "),
            self.paint(tone, &fit(status.trim_matches(['[', ']']), width))
        );
    }

    pub fn activity(self, label: &'static str) -> Activity {
        Activity {
            ui: self,
            label,
            active: Cell::new(self.live),
            drawn: Cell::new(false),
        }
    }
}

pub struct Activity {
    ui: Ui,
    label: &'static str,
    active: Cell<bool>,
    drawn: Cell<bool>,
}
impl Activity {
    pub fn stop(&self) {
        self.active.set(false);
        if self.drawn.replace(false) {
            let _ = write!(io::stderr(), "\r\x1b[K");
        }
    }
    pub async fn wait<T>(&self, future: impl Future<Output = T>) -> T {
        if crate::tui::phase(self.label) {
            return future.await;
        }
        if !self.active.get() {
            return future.await;
        }
        tokio::pin!(future);
        let start = Instant::now();
        let frames = ['◜', '◠', '◝', '◞', '◡', '◟'];
        let mut i = 0;
        loop {
            tokio::select! {
                result = &mut future => {
                    self.stop();
                    return result;
                }
                _ = tokio::time::sleep(Duration::from_millis(125)), if self.active.get() => {
                    if !self.active.get() {continue;}
                    let label = format!("{}…  {}  ·  Ctrl+C to stop", self.label, duration(start.elapsed()));
                    let label = fit(&label, size().0.saturating_sub(3));
                    let frame = frames[i % frames.len()].to_string();
                    eprint!("\r {} {}\x1b[K", self.ui.paint(Accent, &frame), self.ui.paint(Dim, &label));
                    self.drawn.set(true);
                    i += 1;
                }
            }
        }
    }
}
impl Drop for Activity {
    fn drop(&mut self) {
        self.stop();
    }
}

// Keep only ambiguous Markdown delimiters between deltas, not the whole line.
#[derive(Default)]
pub(crate) struct Markdown {
    filter: Filter,
    pending: String,
    start: bool,
    lead: bool,
    fenced: bool,
    heading: bool,
    bold: bool,
    code: bool,
}
impl Markdown {
    pub(crate) fn new() -> Self {
        Self {
            start: true,
            ..Self::default()
        }
    }
    pub(crate) fn push(&mut self, ui: Ui, delta: &str, finish: bool) -> String {
        self.pending.push_str(&self.filter.feed(delta));
        let mut s = self.pending.as_str();
        let mut out = String::new();
        while !s.is_empty() {
            if self.start {
                let first = s.as_bytes()[0];
                let count = s.bytes().take_while(|&b| b == first).count();
                if !finish && count == s.len() && matches!(first, b'#' | b'`' | b'~') && count <= 6
                {
                    break;
                }
                if count >= 3 && matches!(first, b'`' | b'~') {
                    self.fenced = !self.fenced;
                    s = &s[count..];
                    self.start = false;
                    out.push_str(&ui.paint(Rule, " │  ── "));
                    self.lead = true;
                    continue;
                }
                self.heading =
                    !self.fenced && first == b'#' && count <= 6 && s[count..].starts_with(' ');
                if self.heading {
                    s = &s[count + 1..];
                }
                out.push_str(&ui.paint(Rule, if self.lead { " │  " } else { " ├─ " }));
                self.lead = true;
                self.start = false;
                continue;
            }
            if s.starts_with('\n') {
                out.push('\n');
                self.start = true;
                self.code = false;
                self.bold = false;
                s = &s[1..];
                continue;
            }
            if !self.fenced {
                if s.starts_with('`') {
                    self.code = !self.code;
                    s = &s[1..];
                    continue;
                }
                if !self.code && s == "*" && !finish {
                    break;
                }
                if !self.code && s.starts_with("**") {
                    self.bold = !self.bold;
                    s = &s[2..];
                    continue;
                }
            }
            let n = s
                .char_indices()
                .skip(1)
                .find(|(_, c)| *c == '\n' || !self.fenced && matches!(c, '`' | '*'))
                .map_or(s.len(), |(i, _)| i);
            let part = &s[..n];
            let tone = if self.fenced || self.code {
                Some(Code)
            } else if self.heading {
                Some(Accent)
            } else if self.bold {
                Some(Bold)
            } else {
                None
            };
            if let Some(tone) = tone {
                out.push_str(&ui.paint(tone, part));
            } else {
                out.push_str(part);
            }
            s = &s[n..];
        }
        self.pending.drain(..self.pending.len() - s.len());
        out
    }
}

pub struct Preview {
    ui: Ui,
    enabled: bool,
    shown: String,
    md: Markdown,
}
impl Preview {
    pub fn new(ui: Ui, stream: bool) -> Self {
        Self {
            ui,
            enabled: stream && ui.tty,
            shown: String::new(),
            md: Markdown::new(),
        }
    }
    fn render(&mut self, text: &str, finish: bool) -> String {
        if self.ui.live {
            self.md.push(self.ui, text, finish)
        } else if self.ui.tty {
            self.md.filter.feed(text)
        } else {
            text.into()
        }
    }
    pub fn show(&mut self, delta: &str) -> io::Result<()> {
        if self.enabled {
            crate::tui::streamed(delta);
            if crate::tui::active() {
                crate::tui::preview(delta);
            } else {
                crate::tui::write(&self.render(delta, false))?;
            }
            self.shown.push_str(delta);
        }
        Ok(())
    }
    pub fn finish(&mut self, reply: &str, done: bool) -> io::Result<()> {
        use std::io::IsTerminal;
        let same_display = !done || crate::platform::same_display();
        // Never stream speculative text into a pipe receiving the final answer.
        if !same_display && !crate::tui::active() {
            self.close_line();
            return if io::stdout().is_terminal() {
                writeln!(io::stdout(), "{}", clean(reply))
            } else {
                writeln!(io::stdout(), "{reply}")
            };
        }
        let rest = if let Some(tail) = reply.strip_prefix(&self.shown) {
            tail
        } else {
            self.close_line();
            self.md = Markdown::new();
            reply
        };
        self.shown.clear();
        if reply.is_empty() {
            return Ok(());
        }
        if crate::tui::active() {
            crate::tui::end_preview(false);
            crate::tui::reply(reply);
            if done && !same_display {
                writeln!(io::stdout(), "{reply}")?;
            }
            Ok(())
        } else if done {
            writeln!(io::stdout(), "{}", self.render(rest, true))
        } else {
            writeln!(io::stderr(), "{}", self.render(rest, true))
        }
    }
    pub fn close_line(&mut self) {
        if crate::tui::active() {
            crate::tui::end_preview(true);
        } else if !self.shown.is_empty() && !self.shown.ends_with('\n') {
            let _ = crate::tui::write("\n");
        }
        self.shown.clear();
    }
}
impl Drop for Preview {
    fn drop(&mut self) {
        self.close_line();
    }
}

pub fn duration(elapsed: Duration) -> String {
    let s = elapsed.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folded_user_keeps_the_question() {
        let ui = Ui::new(crate::style::Theme::Light);
        let body = ui.user_text(&format!("{}question", "row\n".repeat(16)));
        assert_eq!(body.lines().count(), 10);
        assert!(clean(&body).contains("… 8 more lines"));
        assert!(clean(&body).ends_with("question"));
    }
    #[test]
    fn streamed_markdown_keeps_code_and_ignores_terminal_commands() {
        let mut ui = Ui::new(crate::style::Theme::Light);
        ui.live = true;
        let mut md = Markdown {
            start: true,
            ..Default::default()
        };
        let mut rendered = String::new();
        for part in [
            "##",
            " heading\n*",
            "*word*",
            "* `inline`\n``",
            "`rust\n**literal**\n```",
            "\n\x1b]52;c;AAAA",
            "\x07finish",
        ] {
            rendered.push_str(&md.push(ui, part, false));
        }
        rendered.push_str(&md.push(ui, "", true));
        assert!(rendered.contains("\x1b[1;38;5;62mheading"));
        assert!(!rendered.contains("AAAA"));
        let text = clean(&rendered);
        assert!(
            text.contains("word inline")
                && text.contains("**literal**")
                && text.ends_with("finish"),
            "{text}"
        );
    }

    #[test]
    fn footer_gives_up_hints_before_overflowing_narrow_terminals() {
        let ui = Ui::new(crate::style::Theme::Dark);
        let footer = Footer {
            model: "测试/model · high".into(),
            context: Some(10000),
            estimated: false,
            bar: ContextBar::default(),
            window: Some(20000),
            cost: Some(0.5),
        };
        for width in 5..120 {
            let text = clean(&footer.render(ui, width, false));
            assert!(text.width() <= width, "{width}: {text}");
            if width >= 75 {
                assert!(text.contains("50%") && text.contains("$0.500"));
            }
        }
    }

    #[test]
    fn small_context_changes_are_visible_on_a_large_window() {
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        let mut footer = Footer::idle("codex/gpt-6.3-astra");
        footer.window = Some(922_000);
        footer.context = Some(389);
        let first = footer.render(ui, 100, false);
        footer.context = Some(506);
        let second = footer.render(ui, 100, false);
        assert_ne!(
            first, second,
            "two different turns produced an identical context meter"
        );
        assert!(clean(&first).contains("389") && clean(&second).contains("506"));
        assert!(clean(&first).contains("389 · 0%") && clean(&second).contains("506 · 0%"));
        assert!(!first.contains(&ui.paint(Accent, "━")));
    }
    #[test]
    fn context_bar_styles_clamp_the_fill_and_respect_width() {
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        assert_eq!(ContextBar::Wide.width(110), 40);
        assert_eq!(ContextBar::Line.width(110), 24);
        for bar in [ContextBar::Line, ContextBar::Wide, ContextBar::Block] {
            for ratio in [0., 0.00001, 0.25, 0.99, 1., 1.25] {
                let line = bar.draw(ui, 16, ratio);
                assert_eq!(clean(&line).width(), 16);
            }
        }
        assert_eq!(clean(&ContextBar::Line.draw(ui, 12, 0.25)), "━".repeat(12));
    }
    // FreeHand ui.context_share and meter.footer, 16-column wide bar.
    #[test]
    fn reference_context_percentages_and_cells() {
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        let mut f = Footer::idle("model");
        for (used, window, percent, cells) in [
            (4385, 922000, 0, 0),
            (4610, 922000, 0, 1),
            (115250, 922000, 12, 2),
            (131300, 922000, 14, 2),
            (10001, 10000, 100, 16),
        ] {
            f.context = Some(used);
            f.window = Some(window);
            let line = f.render(ui, 79, false);
            assert!(
                clean(&line).contains(&format!("{used} · {percent}%")),
                "{line:?}"
            );
            assert_eq!(
                line.matches("\x1b[38;2;").count()
                    + usize::from(line.contains(&ui.paint(Warn, "━"))),
                cells,
                "{line:?}"
            );
            assert!(line.contains(&ui.paint(Rule, &"━".repeat(16 - cells))));
        }
        for (used, window) in [
            (Some(0), Some(922000)),
            (None, Some(922000)),
            (Some(100), None),
        ] {
            f.context = used;
            f.window = window;
            let line = f.render(ui, 79, false);
            assert!(!line.contains('%') && !line.contains('━'));
        }
    }
}
