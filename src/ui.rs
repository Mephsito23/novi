//! Display only. Model input, the session journal and piped answers stay plain.
use crate::{
    session::Info,
    style::{Tone::*, Ui, clean, fit, single, size},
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
        let fill = |s: &str| -> String {
            if ratio >= 0.85
                && let Some((i, _)) = s.char_indices().next_back()
            {
                ui.tint(&s[..i], 1.) + &ui.paint(Warn, &s[i..])
            } else if s.is_empty() {
                String::new()
            } else {
                ui.tint(s, 1.)
            }
        };
        if matches!(self, Self::Block) {
            let edge = cells.max(if pct > 0.25 { 0.125 } else { 0. });
            let eighths = (edge * 8.).round_ties_even() as usize;
            let whole = eighths / 8;
            let partial = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"][eighths % 8];
            let filled = format!("{}{partial}", "█".repeat(whole));
            return fill(&filled) + &ui.paint(Rule, &"█".repeat(n - eighths.div_ceil(8)));
        }
        let filled = (cells.round() as usize).max(usize::from(pct >= 0.5));
        fill(&"━".repeat(filled)) + &ui.paint(Rule, &"━".repeat(n - filled))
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

pub(crate) fn tokens(n: u64) -> String {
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

    pub fn context_label(&self) -> String {
        let prefix = if self.estimated { "≈" } else { "" };
        let used = grouped(self.context.unwrap_or_default());
        if let Some(window) = self.window {
            let percent = self.level().unwrap_or_default() * 100.;
            format!(
                "{prefix}{used} / {} tokens · {percent:.1}%",
                grouped(window)
            )
        } else {
            format!("{prefix}{used} tokens")
        }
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
    // Measure before painting: the edit animation must start at the actual meter,
    // including any shortening needed to fit the hint, token count and price.
    pub fn layout(
        &self,
        ui: Ui,
        width: usize,
        busy: bool,
        notice: Option<&str>,
        staging: bool,
    ) -> (String, Option<(usize, usize)>) {
        let room = width.saturating_sub(4);
        let model = single(&self.model);
        let hint = notice.unwrap_or(if busy {
            "enter queues a message"
        } else {
            "? for shortcuts"
        });
        let price = self
            .cost
            .filter(|c| *c > 0.)
            .map(|c| format!("  ${c:.3}"))
            .unwrap_or_default();
        let used = self.context.unwrap_or_default();
        let level = if used == 0 { Some(0.) } else { self.level() };
        let percent = level.map_or_else(
            || "—".to_string(),
            |p| format!("{}%", (p * 100.).round_ties_even() as u64),
        );
        let prefix = if self.estimated { "≈" } else { "" };
        let label = format!("{prefix}{} tokens · {percent}", tokens(used));
        // A temporary message (especially the search count) takes precedence over
        // the rest of the footer. Only drop ordinary hints when space runs out.
        let compact = notice.unwrap_or(if busy { "enter queues" } else { "/help" });
        let bar_width = self.bar.width(width + 1);
        // Prefer the shorter hint if it makes room for "context " and 8 cells.
        let meter_room =
            room.saturating_sub(model.width() + 4 + price.width() + label.width() + 17);
        let preferred = if level.is_some()
            && bar_width > 0
            && compact.width() <= meter_room
            && hint.width() > meter_room
        {
            compact
        } else {
            hint
        };
        for (hint, cost) in [
            (preferred, price.as_str()),
            (compact, price.as_str()),
            (hint, ""),
            ("", price.as_str()),
            ("", ""),
        ] {
            if hint.is_empty() && notice.is_some() {
                break;
            }
            let left = if hint.is_empty() {
                model.clone()
            } else {
                format!("{model}  {hint}")
            };
            let fixed = left.width() + 2 + cost.width() + label.width();
            if fixed > room {
                continue;
            }
            let spare = room - fixed;
            let mut right = String::new();
            let mut origin = None;
            let n = bar_width.min(spare.saturating_sub(9));
            if let Some(ratio) = level.filter(|_| n >= 8) {
                let x = width - 1 - cost.width() - label.width() - 1 - n;
                origin = Some((x, n));
                right += &ui.paint(Dim, "context ");
                if staging {
                    right += &" ".repeat(n + 1 + label.width());
                } else {
                    right += &self.bar.draw(ui, n, ratio);
                    right.push(' ');
                    right += &ui.paint(Dim, &label);
                }
            } else if !staging {
                if spare >= 8 {
                    right += &ui.paint(Dim, "context ");
                }
                right += &ui.paint(Dim, &label);
            }
            right += &ui.paint(Dim, cost);
            let gap = room - left.width() - clean(&right).width();
            return (
                format!("   {}{}{right}", ui.paint(Dim, &left), " ".repeat(gap)),
                origin,
            );
        }
        let short = model
            .rsplit('/')
            .next()
            .filter(|s| s.width() >= 4)
            .unwrap_or(&model);
        if notice.is_none() && !staging && room >= label.width() + 2 {
            let left = fit(short, room - label.width() - 2);
            let gap = room - left.width() - label.width();
            return (
                ui.paint(Dim, &format!("   {left}{}{label}", " ".repeat(gap))),
                None,
            );
        }
        (
            ui.paint(Dim, &format!("   {}", fit(notice.unwrap_or(short), room))),
            None,
        )
    }
}

fn grouped(n: u64) -> String {
    let mut digits = n.to_string();
    let mut i = digits.len();
    while i > 3 {
        i -= 3;
        digits.insert(i, ',');
    }
    digits
}

// Keep each count with its name when a tool ranking spans several rows.
fn status_lines(value: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for part in value.split(" · ") {
        if !line.is_empty() && line.width() + 3 + part.width() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push_str(" · ");
        }
        if part.width() > width {
            lines.extend(crate::tui::wrap(part, width));
        } else {
            line.push_str(part);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

// The busy TUI keeps display fields only, never the config's API key.
#[derive(Clone)]
pub struct Status {
    provider: &'static str,
    window_source: &'static str,
    gateway: String,
    chatgpt: bool,
    pub identity: Option<String>,
    skills: usize,
    commands: usize,
}

impl Status {
    pub fn new(cfg: &crate::config::Config, project: &crate::project::Project) -> Self {
        Self {
            provider: cfg.provider.name(),
            window_source: cfg.window_source,
            gateway: format!(
                "{} · credential {}",
                cfg.endpoint.origin().ascii_serialization(),
                cfg.credential
            ),
            chatgpt: cfg.chatgpt,
            identity: None,
            skills: project.commands.values().filter(|c| c.skill).count(),
            commands: project.commands.len(),
        }
    }

    pub fn show(
        &self,
        ui: Ui,
        footer: &Footer,
        info: Option<&Info>,
        usage: bool,
    ) -> anyhow::Result<()> {
        let width = size().0;
        let indent = if width < 46 { 4 } else { 19 };
        let room = width.saturating_sub(indent).max(1);
        let row = |label: &str, value: String| {
            let heading = label.starts_with('◇');
            let meter = label == "Context" && ui.live;
            let label = if heading {
                format!("  {label}")
            } else {
                format!("    {label}")
            };
            let mut prefix = ui.paint(if heading { Accent } else { Dim }, &label);
            if indent == 4 {
                crate::tui::line!("{prefix}");
                prefix = "    ".into();
            } else {
                prefix.push_str(&" ".repeat(indent.saturating_sub(label.width())));
            }
            let text = single(&value);
            if meter && let Some(level) = footer.level() {
                let cells = room.saturating_sub(text.width() + 2).min(20);
                if cells >= 8 {
                    crate::tui::line!("{prefix}{}  {text}", footer.bar.draw(ui, cells, level));
                    return;
                }
            }
            for (i, line) in status_lines(&text, room).iter().enumerate() {
                if i == 0 {
                    crate::tui::line!("{prefix}{line}");
                } else {
                    crate::tui::line!("{:indent$}{line}", "");
                }
            }
        };
        row("◇ Model", format!("{} · {}", footer.model, self.provider));
        row("Context", footer.context_label());
        row("Window source", self.window_source.into());
        if let Some(info) = info {
            if let (Some(input), Some(cached)) = (info.last_context_tokens, info.last_cached_tokens)
                && input > 0
                && cached <= input
            {
                row(
                    "Request cache",
                    format!(
                        "{:.2}% hit · {} cached · {} new",
                        100. * cached as f64 / input as f64,
                        grouped(cached),
                        grouped(input - cached)
                    ),
                );
            } else if info.calls() > 0 {
                row("Request cache", "not reported".into());
            }
            crate::tui::line!();
            row("◇ Session", info.id.clone());
            row(
                "Activity",
                format!(
                    "{} model calls · {} tool calls · {} context edits",
                    grouped(info.calls()),
                    grouped(info.tool_calls),
                    grouped(info.context_edits)
                ),
            );
            let cost = footer
                .cost
                .map(|n| format!(" · ${n:.4}"))
                .unwrap_or_default();
            row(
                "Tokens",
                format!(
                    "{} in · {} out{cost}",
                    grouped(info.input_tokens),
                    grouped(info.output_tokens)
                ),
            );
            if info.input_tokens > 0 {
                row(
                    "Session cache",
                    format!(
                        "{:.2}% hit · {} cached",
                        100. * info.cached_tokens as f64 / info.input_tokens as f64,
                        grouped(info.cached_tokens)
                    ),
                );
            }
            if usage {
                match info.tool_usage() {
                    Ok([tools, commands]) => {
                        if !tools.is_empty() {
                            row("Branch tools", tools);
                        }
                        if !commands.is_empty() {
                            row("Bash cmds", commands);
                        }
                    }
                    Err(e) => row("Branch tools", format!("unavailable: {e}")),
                }
            } else if info.tool_calls > 0 {
                row("Details", "/usage · tools and Bash commands".into());
            }
        }
        if !usage {
            crate::tui::line!();
            row("◇ Gateway", self.gateway.clone());
            if let Some(identity) = &self.identity {
                row("Signed in", identity.clone());
            }
            row("Accounts", crate::config::account_status()?);
            let servers = crate::config::servers()?.len();
            let plural = if servers == 1 { "" } else { "s" };
            row(
                "Extensions",
                format!(
                    "{} total · {} skills · {servers} MCP server{plural}",
                    self.commands, self.skills
                ),
            );
        }
        if self.chatgpt {
            row("ChatGPT plan", "https://chatgpt.com/settings/usage".into());
        }
        Ok(())
    }
}

impl Ui {
    // The three strokes of assets/novi.svg on a 12 × 6 Braille grid.
    fn logo(self) -> [String; 6] {
        let rows = [
            ("  ", "⣾⣿⣷⡀", "  ⢠⣾⣿⣿"),
            (" ⢠⣿", "⣿⣿⣷⡀", " ⢸⣿⣿⡇"),
            (" ⣸⣿⣿", "⣿⣿⣷⡄", "⣿⣿⣿⠁"),
            (" ⣿⣿⣿", "⠘⢿⣿⣿", "⣿⣿⡟ "),
            ("⢸⣿⣿⡇ ", "⠈⢿⣿⣿", "⣿⠇ "),
            ("⣾⣿⡿⠃  ", "⠈⢿⣿⡿", "  "),
        ];
        let [mint, blue, violet] = if self.light() {
            [[0, 131, 125], [32, 98, 204], [107, 63, 242]]
        } else {
            [[81, 244, 218], [97, 194, 255], [190, 155, 255]]
        };
        std::array::from_fn(|i| {
            let (left, fold, right) = rows[i];
            let t = i as f64 / (rows.len() - 1) as f64;
            self.blend(left, blue, mint, t)
                + &self.blend(fold, mint, violet, t)
                + &self.blend(right, violet, blue, t)
        })
    }

    pub fn banner(self, ask: bool, connection: &str) {
        let (w, h) = size();
        let path = env::current_dir().unwrap_or_default();
        let path = env::var_os("HOME")
            .and_then(|h| path.strip_prefix(h).ok())
            .map(|p| std::path::Path::new("~").join(p))
            .unwrap_or(path);
        // Two columns of margin, twelve for the N and three before the text.
        let beside = w >= 17 + "Tools · ask before running".width();
        let space = w.saturating_sub(if beside { 17 } else { 2 });
        let logo = self.logo();
        if !beside && w >= 14 && h >= 18 {
            for row in &logo {
                crate::tui::line!("  {row}");
            }
        }
        let mut folder = single(&path.to_string_lossy());
        if folder.width() > space
            && let Some(name) = path.file_name()
        {
            folder = format!("…/{}", single(&name.to_string_lossy()));
        }
        let tools = if ask {
            self.paint(Dim, "Tools · ask before running")
        } else {
            self.paint(Warn, "Tools · auto-approved")
        };
        // Use the spacer above the connection for the model and provider if needed.
        let connection = single(connection);
        let (model, details) = if connection.width() > space
            && let Some((i, separator)) = connection.rmatch_indices(" · ").nth(1)
        {
            (&connection[..i], &connection[i + separator.len()..])
        } else {
            ("", connection.as_str())
        };
        let lines = [
            String::new(),
            self.paint(Bold, concat!("novi  v", env!("CARGO_PKG_VERSION"))),
            self.paint(Dim, &fit(&folder, space)),
            self.paint(Dim, &fit(model, space)),
            self.paint(Dim, &fit(details, space)),
            tools,
        ];
        for (mark, text) in logo.iter().zip(lines) {
            if beside {
                crate::tui::line!("  {mark}   {text}");
            } else if !text.is_empty() {
                crate::tui::line!("  {text}");
            }
        }
        if connection.ends_with(" · no key") {
            self.notice("Use /login to set up credentials");
        }
        crate::tui::line!();
    }

    fn notice_text(self, label: &str) -> String {
        if !self.live {
            return clean(label);
        }
        format!(
            " {} {}",
            self.paint(Accent, "◇"),
            self.paint(Dim, &single(label))
        )
    }
    pub fn notice(self, label: &str) {
        crate::tui::line!("{}", self.notice_text(label));
    }

    pub fn resume(self, session: &crate::session::Session, footer: &Footer) {
        crate::tui::prompt(self.notice_text(&session.info.label()), false);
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
            session.info.calls(),
            footer.model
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
                crate::tui::line!("{}", crate::markdown::render(self, &excerpt, size().0));
            } else {
                crate::tui::line!("novi: {excerpt}");
            }
        }
    }

    pub fn slash_command(self, text: &str) {
        let guide = self.paint(Rule, crate::tui::PROMPT_GUIDE);
        let lines = clean(text)
            .lines()
            .map(|line| self.paint(Dim, line))
            .collect::<Vec<_>>();
        crate::tui::prompt(format!("   {}", lines.join(&format!("\n{guide}"))), false);
    }
    pub fn user(self, text: &str) {
        crate::tui::prompt(self.user_text(text), true);
    }
    pub fn user_text(self, text: &str) -> String {
        let text = clean(text);
        let mut lines: Vec<_> = text.lines().collect();
        let gap;
        if lines.len() > 12 {
            gap = format!("… {} more lines", lines.len() - 9);
            lines.splice(6..lines.len() - 3, [gap.as_str()]);
        }
        let guide = self.paint(Accent, crate::tui::PROMPT_GUIDE);
        lines
            .into_iter()
            .map(|line| guide.clone() + &self.paint(Bold, line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(crate) fn tui_receipt(self, note: &str) -> String {
        let note = single(note);
        let body = match note.strip_prefix("✓ ") {
            Some(text) => format!("{} {}", self.paint(Success, "✓"), self.paint(Dim, text)),
            None => self.paint(Dim, &note),
        };
        format!(
            "{}\n{}{body}\n\n",
            self.paint(Rule, " │"),
            self.paint(Rule, " ╰─ ")
        )
    }

    pub fn receipt(self, info: &Info, elapsed: Duration, context: Option<u64>) {
        // Goal Mode reports the controller's verdict, not the end of each model turn.
        if crate::tui::goal::active() {
            return;
        }
        if crate::tui::active() {
            let note = format!("✓ Done in {:.1}s", elapsed.as_secs_f64());
            let _ = crate::tui::write(&self.tui_receipt(&note));
            return;
        }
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

    pub fn command(self, display: &crate::agent::tools::ToolDisplay, timeout: u64) {
        if !display.description.is_empty() {
            crate::tui::line!(
                "{}{}",
                self.paint(Rule, " ├─ "),
                self.paint(Dim, &fit(&display.description, size().0.saturating_sub(5)))
            );
        }
        crate::tui::line!(
            "{}{}{}",
            self.paint(Rule, " ├─ "),
            display.prompt(self),
            fit(&single(&display.command), size().0.saturating_sub(7))
        );
        if timeout != 120 {
            crate::tui::line!("{}", self.paint(Dim, &format!(" │    timeout {timeout}s")));
        }
    }

    pub fn result(self, output: &str, display: Option<&crate::agent::tools::ToolDisplay>) {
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
        let status = single(&display.map_or_else(|| tail.into(), |d| d.status(tail)));
        let tone = if status.starts_with("[exit ") {
            Dim
        } else if ok {
            Success
        } else {
            Error
        };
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

pub struct Preview {
    ui: Ui,
    enabled: bool,
    shown: String,
    md: crate::markdown::Stream,
}
impl Preview {
    pub fn new(ui: Ui, stream: bool) -> Self {
        Self {
            ui,
            enabled: stream && ui.tty,
            shown: String::new(),
            md: Default::default(),
        }
    }
    fn render(&mut self, text: &str, finish: bool) -> String {
        if self.ui.tty {
            self.md.push(self.ui, text, finish)
        } else {
            text.into()
        }
    }
    pub fn show(&mut self, delta: &str) -> io::Result<()> {
        if self.enabled {
            crate::tui::streamed(delta);
            if !crate::tui::active() {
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
            self.md = Default::default();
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
        } else if !self.shown.is_empty() {
            let tail = self.render("", true);
            if !tail.is_empty() || !self.shown.ends_with('\n') {
                let _ = crate::tui::write(&(tail + "\n"));
            }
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
    fn narrow_status_keeps_command_counts_together() {
        let names = "node 201 · head 186 · git 179 · 测试 12";
        let lines = status_lines(names, 19);
        assert_eq!(lines, ["node 201 · head 186", "git 179 · 测试 12"]);
        assert_eq!(
            status_lines("/usage · tools and Bash commands", 26),
            ["/usage", "tools and Bash commands"]
        );
        assert!(
            status_lines("超长命令名称 123", 6)
                .iter()
                .all(|s| s.width() <= 6)
        );
    }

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
        let mut md = crate::markdown::Stream::default();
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
        assert!(rendered.contains(&ui.paint(Accent, "heading")));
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
    fn footer_measures_the_visible_meter_and_reserves_it_during_animation() {
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        let mut f = Footer::idle("demo-model · high");
        f.context = Some(58000);
        f.window = Some(100000);
        f.cost = Some(0.08);
        let (normal, origin) = f.layout(ui, 99, false, None, false);
        let (stage, stage_origin) = f.layout(ui, 99, false, None, true);
        assert_eq!(origin, stage_origin);
        let (x, n) = origin.unwrap();
        let normal = clean(&normal);
        assert!(
            normal.starts_with("   demo-model · high  ? for shortcuts"),
            "{normal:?}"
        );
        assert_eq!(normal.split_once('━').unwrap().0.width(), x);
        assert_eq!(normal.matches('━').count(), n);
        assert!(normal.contains("? for shortcuts") && normal.contains("58.0k tokens · 58%"));
        assert_eq!(clean(&stage).width(), normal.width());
        assert!(!stage.contains('━') && stage.contains("$0.080"));
        let narrow = clean(&f.layout(ui, 59, false, None, false).0);
        assert!(
            narrow.contains("58%") && narrow.contains("$0.080"),
            "{narrow}"
        );
        let search = clean(&f.layout(ui, 99, false, Some("1 of 4 matches"), false).0);
        assert!(
            search.contains("1 of 4 matches")
                && search.contains("demo-model")
                && search.contains("58%")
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
            let text = clean(&footer.layout(ui, width, false, None, false).0);
            assert!(text.width() <= width, "{width}: {text}");
            if width >= 30 {
                assert!(text.contains("10.0k tokens · 50%"), "{width}: {text}");
            }
            if width >= 75 {
                assert!(text.contains("$0.500"));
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
        let first = footer.layout(ui, 100, false, None, false).0;
        footer.context = Some(506);
        let second = footer.layout(ui, 100, false, None, false).0;
        assert_ne!(
            first, second,
            "two different turns produced an identical context meter"
        );
        assert!(
            clean(&first).contains("389 tokens · 0%") && clean(&second).contains("506 tokens · 0%")
        );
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
            let line = f.layout(ui, 79, false, None, false).0;
            assert!(
                clean(&line).contains(&format!("{} tokens · {percent}%", tokens(used))),
                "{line:?}"
            );
            let filled = line
                .split_once(&ui.paint(Rule, &"━".repeat(16 - cells)))
                .map_or(line.as_str(), |(start, _)| start);
            if cells == 16 {
                assert!(line.contains(&ui.paint(Warn, "━")));
            } else {
                assert_eq!(clean(filled).matches('━').count(), cells, "{line:?}");
            }
            assert!(line.contains(&ui.paint(Rule, &"━".repeat(16 - cells))));
        }
    }

    #[test]
    fn footer_keeps_context_visible_without_usage_or_window() {
        let ui = Ui::new(crate::style::Theme::Dark);
        let mut f = Footer::idle("model");
        for (used, window, label) in [
            (None, None, "0 tokens · 0%"),
            (Some(0), Some(922000), "0 tokens · 0%"),
            (None, Some(922000), "0 tokens · 0%"),
            (Some(100), None, "100 tokens · —"),
            (Some(1_200_000), Some(0), "1.2M tokens · —"),
        ] {
            f.context = used;
            f.window = window;
            let line = f.layout(ui, 79, false, None, false).0;
            let text = clean(&line);
            assert!(text.contains("context ") && text.contains(label), "{text}");
            assert_eq!(text.contains('━'), used.unwrap_or_default() == 0);
        }
    }
}
