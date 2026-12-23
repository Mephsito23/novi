//! Full-screen scrollback above a fixed prompt. Reflow on resize, and only
//! replace changed rows on each frame. Never replay cursor controls from data.
use super::ToolDisplay;
use crate::style::{
    Tone::{Code, Rule, Shell},
    Ui, clean, fit,
};
use crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture},
    queue, terminal,
};
use std::{
    collections::VecDeque,
    io::{self, Write},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const EXIT_LINES: usize = 5000;
// The live scrollback is independent of the much smaller shell handoff.
const LIMIT: usize = 100_000;

// Only carry renderer SGR and validated web links across soft wraps.
pub(crate) fn wrap(line: &str, width: usize) -> Vec<String> {
    wrap_with_indent(line, width, "", 0)
}

// The draft and scrollback should keep the same punctuation pairs together.
pub(super) fn wrap_before(
    g: &str,
    next: Option<&str>,
    col: usize,
    width: usize,
    pad: usize,
) -> bool {
    let w = g.width();
    col + w > width
        || col > pad
            && next.is_some_and(|next| {
                crate::markdown::avoid_break(g, next)
                    && col + w + next.width() > width
                    && w + next.width() <= width.saturating_sub(pad)
            })
}

fn wrap_with_indent(line: &str, width: usize, indent: &str, pad: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut style = "";
    let mut link = "";
    let mut col = 0;
    let mut rest = line;
    while !rest.is_empty() {
        if let Some(osc) = rest.strip_prefix("\x1b]8;;")
            && let Some((url, tail)) = osc.split_once("\x1b\\")
        {
            if url.is_empty() || crate::markdown::web_url(url) {
                let seq = &rest[..rest.len() - tail.len()];
                link = if url.is_empty() { "" } else { seq };
                row += seq;
            }
            rest = tail;
            continue;
        }
        if let Some(esc) = rest.strip_prefix("\x1b[")
            && let Some((codes, tail)) = esc.split_once('m')
            && codes.bytes().all(|b| b == b';' || b.is_ascii_digit())
        {
            let seq = &rest[..rest.len() - tail.len()];
            style = if codes == "0" { "" } else { seq };
            row.push_str(seq);
            rest = tail;
            continue;
        }
        let n = if rest.starts_with('\x1b') {
            1
        } else {
            rest.find('\x1b').unwrap_or(rest.len())
        };
        let mut glyphs = rest[..n].graphemes(true).peekable();
        while let Some(g) = glyphs.next() {
            let g = if g == "\t" { "    " } else { g };
            if g.chars().any(char::is_control) {
                continue;
            }
            if wrap_before(g, glyphs.peek().copied(), col, width, pad) {
                if !style.is_empty() {
                    row.push_str("\x1b[0m");
                }
                if !link.is_empty() {
                    row += "\x1b]8;;\x1b\\";
                }
                rows.push(row);
                row = indent.to_owned() + link + style;
                col = pad;
            }
            row.push_str(g);
            col += g.width();
        }
        rest = &rest[n..];
    }
    if !link.is_empty() {
        row += "\x1b]8;;\x1b\\";
    }
    rows.push(row);
    rows
}

// Keep soft wraps out of the log so copying and searching see the original text.
enum Message {
    Prompt,
    Reply(String),
}
#[derive(Clone, Copy)]
enum LineKind {
    Plain,
    Prompt(Ui),
    Reply(Ui),
    Tool(Ui),
}
impl LineKind {
    fn entry(ui: Ui, tool: bool, message: Option<&Message>) -> Self {
        match message {
            Some(Message::Prompt) => Self::Prompt(ui),
            Some(Message::Reply(_)) => Self::Reply(ui),
            None if tool => Self::Tool(ui),
            None => Self::Plain,
        }
    }
    fn line(self, text: &str) -> LogLine<'_> {
        LogLine { text, kind: self }
    }
    fn lines(self, entry: &str) -> impl DoubleEndedIterator<Item = LogLine<'_>> {
        entry.split('\n').map(move |text| self.line(text))
    }
}
#[derive(Clone, Copy)]
struct LogLine<'a> {
    text: &'a str,
    kind: LineKind,
}
impl LogLine<'_> {
    fn layout(self, width: usize) -> (Vec<String>, &'static str) {
        let (ui, guide) = match self.kind {
            LineKind::Plain => return (wrap(self.text, width), ""),
            LineKind::Prompt(ui) => (ui, super::PROMPT_GUIDE),
            LineKind::Reply(ui) if width < 6 => (ui, " │ "),
            LineKind::Tool(ui) if width < 8 => (ui, " │ "),
            LineKind::Tool(ui)
                if self.text.starts_with(&ui.paint(Rule, " │    "))
                    || self
                        .text
                        .strip_prefix(&ui.paint(Rule, " │  "))
                        .is_some_and(|body| {
                            body.starts_with(&ui.paint(Shell, "$ "))
                                || body.starts_with(&ui.paint(Code, "› "))
                        }) =>
            {
                (ui, " │    ")
            }
            LineKind::Reply(ui) | LineKind::Tool(ui) => (ui, " │  "),
        };
        let indent = ui.paint(Rule, guide);
        let expanded;
        let text = if width < 10 && self.text.contains('\t') {
            expanded = self.text.replace('\t', "    ");
            &expanded
        } else {
            self.text
        };
        (wrap_with_indent(text, width, &indent, guide.width()), guide)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Button {
    Group(usize),
    Latest,
}

pub(super) struct Screen {
    log: VecDeque<String>,
    partial: String,
    rows: VecDeque<String>,
    width: usize,
    tool_width: usize,
    offset: usize,
    last: Vec<String>,
    held: Option<Vec<String>>,
    cursor: Option<(usize, usize)>,
    groups: VecDeque<super::tools::Group>,
    buttons: Vec<(usize, std::ops::Range<usize>, Button)>,
    pressed: Option<Button>,
    pub live_tool: String,
    pub preview: String,
    pub summary_preview: String,
    preview_body: String,
    rendered_preview: Vec<String>,
    preview_len: usize,
    messages: std::collections::BTreeMap<usize, Message>,
    ui: crate::style::Ui,
    light: bool,
    pub(super) expanded: bool,
    pub(super) earlier: Vec<super::replay::Step>,
    pub(super) dirty: bool,
    pub find: Option<String>,
    pub mouse: bool,
    pub suspended: bool,
    anchor_hit: Option<(usize, usize)>,
    seek: bool,
    hit: usize,
    matches: usize,
    pub navigating: bool,
    pub selection: super::select::Selection,
    visible: usize,
    extra: Vec<String>,
    extra_joins: Vec<Option<usize>>,
    // Top visual row of the viewport; offset is its distance from the live end.
    first: usize,
}
impl Screen {
    pub fn open(ui: crate::style::Ui) -> io::Result<Self> {
        let mut screen = Self {
            log: VecDeque::new(),
            partial: String::new(),
            rows: VecDeque::new(),
            width: 0,
            tool_width: crate::style::size().0,
            offset: 0,
            last: Vec::new(),
            held: None,
            cursor: None,
            groups: VecDeque::new(),
            buttons: Vec::new(),
            pressed: None,
            live_tool: String::new(),
            preview: String::new(),
            summary_preview: String::new(),
            preview_body: String::new(),
            rendered_preview: vec![],
            preview_len: 0,
            messages: Default::default(),
            ui,
            light: ui.light(),
            expanded: false,
            earlier: vec![],
            dirty: true,
            find: None,
            mouse: true,
            suspended: true,
            anchor_hit: None,
            seek: false,
            hit: 0,
            matches: 0,
            navigating: false,
            selection: Default::default(),
            visible: 0,
            extra: vec![],
            extra_joins: vec![],
            first: 0,
        };
        screen.enter()?;
        Ok(screen)
    }
    fn kind(&self, index: usize) -> LineKind {
        let tool = self.groups.binary_search_by_key(&index, |g| g.at).is_ok();
        LineKind::entry(self.ui, tool, self.messages.get(&index))
    }
    fn entry(&self, index: usize) -> impl DoubleEndedIterator<Item = LogLine<'_>> {
        self.kind(index).lines(&self.log[index])
    }
    fn log_lines(&self) -> impl DoubleEndedIterator<Item = LogLine<'_>> {
        (0..self.log.len()).flat_map(|i| self.entry(i))
    }
    // Only freeze visible rows. The bounded scrollback keeps receiving the
    // original events, so releasing never replays a tool or drops new lines.
    pub fn hold(&mut self, enabled: bool) {
        if enabled && self.held.is_none() {
            // A command can finish between paints. Snapshot the committed log, not
            // the last frame (which may still show a running command or a preview).
            let width = crate::style::size().0.max(5);
            let mut rows: Vec<_> = self
                .log_lines()
                .rev()
                .flat_map(|line| line.layout(width).0.into_iter().rev())
                .skip(self.offset)
                .take(self.visible)
                .collect();
            rows.reverse();
            self.held = Some(rows);
        } else if !enabled && self.held.take().is_some() {
            self.dirty = true;
        }
    }
    pub fn redraw(&mut self) {
        self.last.clear();
        self.cursor = None;
        self.dirty = true;
    }
    pub fn enter(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()?;
        self.suspended = false;
        self.last.clear();
        self.cursor = None;
        self.dirty = true;
        let mut out = io::stderr().lock();
        write!(out, "\x1b[?1049h\x1b[?1004h\x1b[?2004h\x1b[?7l\x1b[2J")?;
        if self.mouse {
            queue!(out, EnableMouseCapture)?;
        }
        out.flush()
    }
    pub fn leave(&mut self) -> io::Result<()> {
        if self.suspended {
            return Ok(());
        }
        let mut out = io::stderr().lock();
        let result = queue!(out, DisableMouseCapture)
            .and_then(|_| {
                write!(
                    out,
                    "\x1b[0m\x1b[?7h\x1b[?2004l\x1b[?1004l\x1b[?1049l\x1b[?7h\x1b[?25h"
                )
            })
            .and_then(|_| out.flush());
        terminal::disable_raw_mode()?;
        // macOS sets PENDIN when canonical mode returns. Let the tty process
        // pending input without consuming any of the shell's bytes.
        #[cfg(target_os = "macos")]
        let _ = rustix::io::ioctl_fionread(io::stdin());
        self.suspended = true;
        result
    }
    pub fn append(&mut self, s: &str) {
        for piece in s.split_inclusive('\n') {
            if let Some(line) = piece.strip_suffix('\n') {
                self.partial.push_str(line);
                let line = std::mem::take(&mut self.partial);
                self.push(line, None);
            } else {
                self.partial.push_str(piece);
            }
        }
        self.trim_log();
    }
    fn push(&mut self, text: String, message: Option<Message>) {
        if self.width > 0 {
            let kind = LineKind::entry(self.ui, false, message.as_ref());
            for line in kind.lines(&text) {
                self.rows.extend(line.layout(self.width).0);
            }
        }
        if let Some(message) = message {
            self.messages.insert(self.log.len(), message);
        }
        self.log.push_back(text);
    }
    fn trim_log(&mut self) {
        let dropped = self.log.len().saturating_sub(LIMIT);
        if dropped > 0 {
            self.buttons.clear();
            self.pressed = None;
            self.log.drain(..dropped);
            self.groups.retain(|g| g.at >= dropped);
            for g in &mut self.groups {
                g.at -= dropped;
            }
            self.messages = self
                .messages
                .split_off(&dropped)
                .into_iter()
                .map(|(i, s)| (i - dropped, s))
                .collect();
        }
        self.trim_rows();
        self.dirty = true;
    }
    fn trim_rows(&mut self) {
        let dropped = self.rows.len().saturating_sub(LIMIT);
        if dropped > 0 {
            self.rows.drain(..dropped);
            self.first = self.first.saturating_sub(dropped);
            for g in &mut self.groups {
                g.end_row = g.end_row.saturating_sub(dropped);
            }
        }
    }
    pub fn theme(&mut self, ui: crate::style::Ui) {
        self.ui = ui;
        if self.light != ui.light() {
            self.light = ui.light();
            for line in &mut self.log {
                crate::style::recolor(line, self.light);
            }
            // Syntax colors come from the active highlighter theme, not Ui::paint.
            for g in self.groups.iter().filter(|g| g.expanded) {
                self.log[g.at] = g.render(ui, self.tool_width);
            }
            crate::style::recolor(&mut self.partial, self.light);
            self.width = 0;
            self.redraw();
        }
    }
    pub fn prompt(&mut self, rendered: String) {
        if !self.partial.is_empty() {
            self.append("\n");
        }
        // Mid-turn input can follow a tool, reply or another prompt without a receipt.
        if let Some(last) = self.log.len().checked_sub(1)
            && !matches!(self.kind(last), LineKind::Plain)
        {
            self.push(self.ui.paint(Rule, " │"), None);
        }
        self.push(rendered, Some(Message::Prompt));
        self.trim_log();
    }
    pub fn prompt_time(&mut self, time: &str) {
        if let Some((&at, _)) = self
            .messages
            .iter()
            .rev()
            .find(|(_, m)| matches!(m, Message::Prompt))
        {
            self.log[at] += &self
                .ui
                .paint(crate::style::Tone::Dim, &super::tools::clock(time));
            self.width = 0;
            self.dirty = true;
        }
    }
    pub fn reply(&mut self, raw: String) {
        if raw.is_empty() {
            return;
        }
        self.append(&format!(
            "{}\n",
            self.ui.paint(crate::style::Tone::Rule, " │")
        ));
        let rendered = crate::markdown::render(
            self.ui,
            &raw,
            if self.width == 0 {
                crate::style::size().0
            } else {
                self.width
            },
        );
        self.push(rendered, Some(Message::Reply(raw)));
        self.trim_log();
    }
    fn preview_lines<'a>(
        &'a self,
        separator: &'a str,
    ) -> impl DoubleEndedIterator<Item = LogLine<'a>> {
        self.summary_preview
            .lines()
            .chain((!self.preview_body.is_empty()).then_some(separator))
            .map(|text| LineKind::Plain.line(text))
            .chain(
                self.preview_body
                    .lines()
                    .map(|text| LineKind::Reply(self.ui).line(text)),
            )
    }
    pub fn finish_preview(&mut self, keep: bool) {
        let text = std::mem::take(&mut self.preview);
        self.summary_preview.clear();
        self.preview_body.clear();
        self.rendered_preview.clear();
        self.preview_len = 0;
        if keep {
            self.reply(text);
        }
        self.dirty = true;
    }
    pub fn clear(&mut self) {
        self.hold(false);
        self.bottom();
        self.earlier.clear();
        self.messages.clear();
        self.finish_preview(false);
        self.log.clear();
        self.partial.clear();
        self.groups.clear();
        self.buttons.clear();
        self.pressed = None;
        self.rows.clear();
        self.selection = Default::default();
        self.live_tool.clear();
        self.expanded = false;
        self.find_text(None);
        self.redraw();
    }
    pub fn live_tail(&self, limit: usize) -> &str {
        if limit == 0 {
            return "";
        }
        let text = self.live_tool.trim_end_matches('\n');
        let start = text
            .rmatch_indices('\n')
            .nth(limit.min(2) - 1)
            .map_or(0, |(i, _)| i + 1);
        &text[start.max(text.ceil_char_boundary(text.len().saturating_sub(40000)))..]
    }
    pub fn live_expanded(&self) -> bool {
        self.groups
            .back()
            .filter(|g| g.running)
            .map_or(self.expanded, |g| g.expanded)
    }
    pub fn running_tool(&self) -> Option<&ToolDisplay> {
        self.groups.back()?.running_tool()
    }
    pub fn start_tool(&mut self, display: &ToolDisplay) {
        self.tool(display.clone(), "", None);
        if let Some(g) = self.groups.back_mut() {
            g.running = true;
            self.log[g.at] = g.render(self.ui, self.tool_width);
        }
    }
    pub fn tool(&mut self, display: ToolDisplay, output: &str, file: Option<std::path::PathBuf>) {
        self.live_tool.clear();
        if self
            .groups
            .back()
            .is_none_or(|g| !g.running && g.at + 1 != self.log.len())
        {
            self.append(&format!(
                "{}\n\n",
                self.ui.paint(crate::style::Tone::Rule, " │")
            ));
            let mut group = super::tools::Group::default();
            group.at = self.log.len() - 1;
            group.expanded = self.expanded;
            self.groups.push_back(group);
        }
        if let Some(g) = self.groups.back_mut() {
            g.push(display, output, file);
            self.log[g.at] = g.render(self.ui, self.tool_width);
        }
        self.width = 0;
        self.dirty = true;
    }
    pub fn mouse(&mut self, enabled: bool) -> io::Result<()> {
        let mut out = io::stderr().lock();
        if enabled {
            queue!(out, EnableMouseCapture)?;
        } else {
            queue!(out, DisableMouseCapture)?;
        }
        self.mouse = enabled;
        self.pressed = None;
        self.width = 0;
        self.dirty = true;
        out.flush()
    }
    pub fn find_step(&mut self, older: bool) {
        self.navigating = true;
        self.hit = if older {
            self.hit.saturating_add(1)
        } else {
            if self.hit == 0 {
                self.matches.saturating_sub(1)
            } else {
                self.hit - 1
            }
        };
        self.dirty = true;
    }
    pub fn query_changed(&mut self) {
        self.seek = true;
        self.hit = 0;
        self.navigating = false;
        self.dirty = true;
    }
    pub fn find_text(&mut self, query: Option<String>) {
        self.navigating = false;
        self.anchor_hit = None;
        self.find = query;
        self.query_changed();
    }
    pub fn select(&mut self, m: crossterm::event::MouseEvent) -> Option<String> {
        use crossterm::event::{MouseButton::Left, MouseEventKind as Kind};
        self.dirty = true;
        let hit = self
            .buttons
            .iter()
            .find(|(y, cols, _)| *y == m.row as usize && cols.contains(&(m.column as usize)))
            .map(|b| b.2);
        match m.kind {
            Kind::Down(Left) if hit.is_some() => {
                self.pressed = hit;
                self.selection = Default::default();
                return None;
            }
            Kind::Up(Left) if self.pressed.is_some() => {
                if self.pressed.take() != hit || self.width == 0 {
                    return None;
                }
                if hit == Some(Button::Latest) {
                    self.bottom();
                } else if let Some(Button::Group(at)) = hit
                    && let Some(g) = self.groups.iter_mut().find(|g| g.at == at && !g.running)
                {
                    g.expanded = !g.expanded;
                    self.log[g.at] = g.render(self.ui, self.tool_width);
                    self.width = 0;
                }
                return None;
            }
            Kind::Down(Left) | Kind::Drag(Left) => self.pressed = None,
            _ => {}
        }
        let height = self.visible;
        let count = self.rows.len() + self.rendered_preview.len() + self.extra.len();
        if height == 0 || count == 0 {
            return None;
        }
        let y = m.row as usize;
        if !self.selection.dragging() && y >= height {
            return None;
        }
        if self.selection.dragging() && m.kind == Kind::Drag(Left) {
            if y == 0 && self.first > 0 {
                self.scroll(1);
            } else if y >= height - 1 && self.offset > 0 {
                self.scroll(-1);
            }
        }
        let row = self.first + y.min(height - 1);
        if row >= count && !self.selection.dragging() {
            return None;
        }
        let row = row.min(count - 1);
        let all = || {
            self.rows
                .iter()
                .chain(&self.rendered_preview)
                .chain(&self.extra)
        };
        let (a, b) = self.selection.mouse(m, row, all().nth(row)?)?;
        if b.0 >= count || self.width == 0 {
            return None;
        }
        let lines: Vec<_> = all().skip(a.0).take(b.0 - a.0 + 1).cloned().collect();
        // Only reconstruct wrap boundaries for the selected portion, not every frame.
        let mut joins = vec![None; lines.len()];
        let extra_start = count - self.extra_joins.len();
        for i in extra_start.max(a.0)..=b.0 {
            joins[i - a.0] = self.extra_joins[i - extra_start];
        }
        let mut record = |mut end: usize, entry: &str, kind: LineKind, raw: Option<&String>| {
            let mut padding = std::collections::BTreeMap::new();
            if entry.contains('\n')
                && let Some(raw) = raw
            {
                crate::markdown::layout(self.ui, raw, self.width, |line, pad| {
                    padding.insert(line, pad);
                });
            }
            let mut number = entry.split('\n').count();
            for line in kind.lines(entry).rev() {
                if end <= a.0 {
                    break;
                }
                number -= 1;
                let (rows, guide) = line.layout(self.width);
                let start = end.saturating_sub(rows.len());
                for i in (start + 1).max(a.0)..end.min(b.0 + 1) {
                    joins[i - a.0] = Some(guide.width());
                }
                if (a.0..=b.0).contains(&start) {
                    joins[start - a.0] = padding.get(&number).copied();
                }
                end = start;
            }
            end
        };
        if b.0 >= self.rows.len() && a.0 < extra_start && !self.preview_body.is_empty() {
            record(
                extra_start,
                &self.preview_body,
                LineKind::Reply(self.ui),
                Some(&self.preview),
            );
        }
        let mut end = self.rows.len();
        for (index, entry) in self.log.iter().enumerate().rev() {
            if end <= a.0 {
                break;
            }
            let raw = match self.messages.get(&index) {
                Some(Message::Reply(raw)) => Some(raw),
                _ => None,
            };
            end = record(end, entry, self.kind(index), raw);
        }
        Some(super::select::selected(
            &lines,
            &joins,
            (0, a.1),
            (b.0 - a.0, b.1),
        ))
    }
    pub fn navigate(&mut self, older: bool) {
        let mut messages = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, s)| clean(s).starts_with(" › ").then_some(i));
        let target = if older {
            messages.rfind(|i| *i < self.first)
        } else {
            messages.into_iter().find(|i| *i > self.first)
        };
        if let Some(i) = target {
            self.scroll_to(i);
        } else if !older {
            self.offset = 0;
        }
        self.dirty = true;
    }
    fn scroll_to(&mut self, row: usize) {
        let bottom = self.first + self.offset;
        self.first = row.min(bottom);
        self.offset = bottom - self.first;
    }
    pub fn scroll(&mut self, delta: i32) {
        self.scroll_to(self.first.saturating_add_signed(-(delta as isize)));
        self.dirty = true;
    }
    pub fn scrolled(&self) -> bool {
        self.offset > 0
    }
    pub fn bottom(&mut self) {
        self.offset = 0;
        self.dirty = true;
    }
    pub fn toggle_output(&mut self) {
        if !self.earlier.is_empty() {
            let mut log = std::mem::take(&mut self.log);
            let messages = std::mem::take(&mut self.messages);
            let groups = std::mem::take(&mut self.groups);
            let live = std::mem::take(&mut self.live_tool);
            let partial = std::mem::take(&mut self.partial);
            self.width = 0;
            for step in std::mem::take(&mut self.earlier) {
                step.show(self, self.ui);
            }
            let n = self.log.len();
            if let Some(hint) = log
                .iter_mut()
                .take(3)
                .find(|s| s.ends_with("earlier steps · Ctrl+O shows them"))
            {
                *hint = " … earlier steps shown above".into();
            }
            self.log.append(&mut log);
            self.messages
                .extend(messages.into_iter().map(|(i, r)| (i + n, r)));
            self.groups.extend(groups.into_iter().map(|mut g| {
                g.at += n;
                g
            }));
            self.live_tool = live;
            self.partial = partial;
        }
        // Expand once after replay, not once per call in a group.
        self.expanded = !self.expanded;
        for g in &mut self.groups {
            g.expanded = self.expanded;
            self.log[g.at] = g.render(self.ui, self.tool_width);
        }
        self.width = 0;
        self.offset = 0;
        self.dirty = true;
    }
    pub fn draw(
        &mut self,
        mut editor: Vec<String>,
        mut y: usize,
        x: usize,
        width: usize,
        height: usize,
        search_footer: Option<&crate::ui::Footer>,
    ) -> io::Result<()> {
        let height = height.max(1);
        if editor.len() > height {
            let skip = (y + 1).saturating_sub(height);
            editor.drain(..skip);
            editor.truncate(height);
            y -= skip;
        }
        let available = height - editor.len();
        let mut frame = String::new();
        let mut anchor = None;
        if self.width != width || self.last.len() != height {
            if self.width != width {
                self.selection = Default::default();
            }
            if self.offset > 0 && self.width > 0 && self.width != width && !self.last.is_empty() {
                let old = self.width;
                let mut at = self.first;
                for index in 0..self.log.len() {
                    let count = self
                        .entry(index)
                        .map(|line| line.layout(old).0.len())
                        .sum::<usize>();
                    if at < count {
                        anchor = Some((index, at, count));
                        break;
                    }
                    at -= count;
                }
            }
            if self.width != width {
                self.width = width;
                self.preview_len = 0;
                for (&at, message) in &self.messages {
                    if let Message::Reply(raw) = message {
                        self.log[at] = crate::markdown::render(self.ui, raw, width);
                    }
                }
                self.rows.clear();
                let mut groups = self.groups.iter_mut().peekable();
                let guide = self.ui.paint(Rule, " │");
                let spacer = format!("\n{guide}");
                for (i, entry) in self.log.iter_mut().enumerate() {
                    let mut group = groups.next_if(|g| g.at == i);
                    if let Some(g) = group.as_mut() {
                        if !g.expanded && self.tool_width != width {
                            *entry = g.render(self.ui, width);
                        }
                        if entry.ends_with(&spacer) {
                            entry.truncate(entry.len() - spacer.len());
                        }
                    }
                    let kind = LineKind::entry(self.ui, group.is_some(), self.messages.get(&i));
                    for line in kind.lines(entry) {
                        self.rows.extend(line.layout(width).0);
                    }
                    if let Some(g) = group {
                        // Reserve a row only if the last visual line can't fit even "  ▸".
                        if self.mouse
                            && !g.running
                            && self
                                .rows
                                .back()
                                .is_some_and(|row| clean(row).width() + 3 > width)
                        {
                            *entry += &spacer;
                            self.rows.push_back(guide.clone());
                        }
                        g.end_row = self.rows.len();
                    }
                }
                self.tool_width = width;
                self.trim_rows();
            }
            self.last.clear();
            frame.push_str("\x1b[2J");
            self.dirty = true;
        }
        if self.dirty || self.last.get(available..) != Some(&editor) {
            let mut extra = Vec::new();
            if !self.partial.is_empty() {
                extra.extend(wrap(&self.partial, width));
            }
            let preview_len = self.preview.len() + self.summary_preview.len();
            if preview_len != self.preview_len {
                self.preview_body = crate::markdown::preview(self.ui, &self.preview, width);
                let separator = self.ui.paint(Rule, " │");
                self.rendered_preview = self
                    .preview_lines(&separator)
                    .flat_map(|line| line.layout(width).0)
                    .collect();
                self.preview_len = preview_len;
            }
            let preview = &self.rendered_preview;
            // Keep the logical live lines for searches spanning two display rows.
            let output = if self.live_expanded() {
                &self.live_tool
            } else if self.find.is_some() {
                self.live_tail(2)
            } else {
                ""
            };
            let indent = self.ui.paint(Rule, " │    ");
            let mut live = Vec::new();
            let partial_len = extra.len();
            let mut extra_joins = vec![None; partial_len];
            let mut diff = super::tools::Diff::default();
            for line in output.lines() {
                let text = indent.clone() + &self.ui.paint(diff.tone(line), line);
                let (rows, guide) = LineKind::Tool(self.ui).line(&text).layout(width);
                extra_joins.push(None);
                extra.extend(rows);
                extra_joins.resize(extra.len(), Some(guide.width()));
                if self.find.is_some() {
                    live.push(text);
                }
            }
            let len = self.rows.len() + preview.len() + extra.len();
            if let Some((index, within, old_count)) = anchor {
                let count = |i| {
                    self.entry(i)
                        .map(|line| line.layout(width).0.len())
                        .sum::<usize>()
                };
                let before = (0..index).map(count).sum::<usize>();
                self.first = before + within * count(index) / old_count;
            }
            // Anchor the first visible row while reading. Preview rows can grow,
            // become committed history, or disappear between two paints.
            if self.scrolled() || self.selection.dragging() {
                self.offset = len.saturating_sub(self.first + available);
            }
            let mut found = Vec::new();
            if let Some(query) = self.find.as_ref().filter(|q| !q.is_empty()) {
                let mut matches = search(self.log_lines(), self.rows.len(), width, query);
                if !extra.is_empty() || !preview.is_empty() {
                    let separator = self.ui.paint(Rule, " │");
                    let active = self
                        .preview_lines(&separator)
                        .chain(
                            extra[..partial_len]
                                .iter()
                                .map(|text| LineKind::Plain.line(text)),
                        )
                        .chain(live.iter().map(|text| LineKind::Tool(self.ui).line(text)));
                    let mut live = search(active, len, width, query);
                    live.append(&mut matches);
                    matches = live;
                }
                self.matches = matches.len();
                if !matches.is_empty() {
                    if self.seek
                        && let Some((r, c)) = self.anchor_hit
                    {
                        self.hit = matches
                            .iter()
                            .position(|p| (p.0, p.1) <= (r, c))
                            .unwrap_or_default();
                    }
                    self.seek = false;
                    self.hit %= matches.len();
                    let at = matches[self.hit];
                    self.anchor_hit = Some((at.0, at.1));
                    self.offset = len.saturating_sub(at.0 + available / 2 + 1);
                    found = matches;
                } else {
                    self.anchor_hit = None;
                }
                if let (Some(footer), Some(hint)) = (search_footer, editor.last_mut()) {
                    let notice = format!(
                        "{} of {} matches · Enter/n older · N newer · Esc close",
                        self.matches.saturating_sub(self.hit),
                        self.matches
                    );
                    *hint = footer.layout(self.ui, width, false, Some(&notice), false).0;
                }
            }
            self.offset = self.offset.min(len.saturating_sub(available));
            let first = len.saturating_sub(available + self.offset);
            let mut lines: Vec<_> = self
                .rows
                .iter()
                .chain(preview)
                .chain(&extra)
                .skip(first)
                .take(available)
                .cloned()
                .collect();
            if !found.is_empty() {
                let mut spans = vec![Vec::new(); lines.len()];
                for (i, (row, left, right, pad)) in found.into_iter().enumerate() {
                    if row < first || row >= first + lines.len() {
                        continue;
                    }
                    let mut cells = right.saturating_sub(left) + 1;
                    let mut start = left;
                    for (line, ranges) in lines.iter().zip(&mut spans).skip(row - first) {
                        let take = clean(line).width().saturating_sub(start).min(cells);
                        if take == 0 {
                            break;
                        }
                        ranges.push((start, start + take - 1, i == self.hit));
                        cells -= take;
                        if cells == 0 {
                            break;
                        }
                        start = pad;
                    }
                }
                for (line, ranges) in lines.iter_mut().zip(spans) {
                    super::select::mark_matches(line, ranges);
                }
            }
            // Overlay controls only on the displayed frame, never in copied or searched text.
            self.buttons.clear();
            if self.mouse && self.find.is_none() && self.held.is_none() {
                for group in self.groups.iter().rev() {
                    if group.end_row <= first {
                        break;
                    }
                    let y = group.end_row - first - 1;
                    if group.running
                        || y >= lines.len()
                        || (self.offset > 0 && y + 1 == lines.len())
                    {
                        continue;
                    }
                    let button = if group.expanded {
                        super::tools::COLLAPSE
                    } else {
                        super::tools::EXPAND
                    };
                    let start = clean(&lines[y]).width() + 2;
                    let button = if start + button.width() <= width {
                        button
                    } else if group.expanded {
                        "▾"
                    } else {
                        "▸"
                    };
                    if start + button.width() <= width {
                        lines[y] += "  ";
                        lines[y] += &self.ui.paint(Code, button);
                        self.buttons.push((
                            y,
                            start..start + button.width(),
                            Button::Group(group.at),
                        ));
                    }
                }
            }
            self.first = first;
            self.visible = available;
            self.extra = extra;
            self.extra_joins = extra_joins;
            self.selection.highlight(&mut lines, first);
            if self.offset > 0
                && !self.selection.dragging()
                && self.find.is_none()
                && self.held.is_none()
                && let Some((row, last)) = lines.iter_mut().enumerate().next_back()
            {
                let hint = fit(
                    &format!("  ↓ {} newer lines · End for latest", self.offset),
                    width,
                );
                if self.mouse {
                    self.buttons.push((row, 2..hint.width(), Button::Latest));
                }
                *last = self.ui.paint(Code, &hint);
            }
            if let Some(held) = &self.held {
                lines = held
                    .iter()
                    .skip(held.len().saturating_sub(available))
                    .cloned()
                    .collect();
            }
            lines.resize(available, String::new());
            lines.extend(editor);

            for (i, line) in lines.iter().enumerate() {
                if self.last.get(i) != Some(line) {
                    frame.push_str(&format!("\x1b[{};1H\x1b[2K{line}\x1b[0m", i + 1));
                }
            }
            self.last = lines;
            self.dirty = false;
        }
        let cursor = (available + y + 1, x.min(width) + 1);
        if frame.is_empty() && self.cursor == Some(cursor) {
            return Ok(());
        }
        self.cursor = Some(cursor);
        let mut out = io::stderr().lock();
        write!(
            out,
            "\x1b[?25l{frame}\x1b[{};{}H\x1b[?25h",
            available + y + 1,
            x.min(width) + 1
        )
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.leave();
        let mut out = io::stderr().lock();
        let width = crate::style::size().0.max(5);
        let lines = self.log_lines().rev().take(EXIT_LINES).collect::<Vec<_>>();
        for line in lines.into_iter().rev() {
            if !matches!(line.kind, LineKind::Plain) {
                if clean(line.text) == " │" {
                    continue;
                }
                for row in line.layout(width).0 {
                    let _ = writeln!(out, "{}", clean(&row));
                }
            } else {
                let _ = writeln!(out, "{}", clean(line.text));
            }
        }
        if !self.partial.is_empty() {
            let _ = writeln!(out, "{}", clean(&self.partial));
        }
    }
}

// Search logical lines so a resize cannot hide a match across a soft wrap.
// Count back from the bottom because the rendered log has its own row limit.
fn search<'a>(
    log: impl DoubleEndedIterator<Item = LogLine<'a>>,
    mut end: usize,
    width: usize,
    query: &str,
) -> Vec<(usize, usize, usize, usize)> {
    let query = query.to_lowercase();
    let mut hits = vec![];
    for line in log.rev() {
        if end == 0 {
            break;
        }
        let (rows, guide) = line.layout(width);
        let pad = guide.width();
        let plain = clean(line.text).replace('\t', "    ").to_lowercase();
        let mut positions = plain.match_indices(&query).peekable();
        let mut bytes = 0;
        let mut group = vec![];
        for (i, row) in rows.iter().enumerate() {
            let text = clean(row).to_lowercase();
            let (row, skip) = if i == 0 {
                (text.as_str(), 0)
            } else {
                (text.strip_prefix(guide).unwrap_or(&text), pad)
            };
            while let Some(&(at, _)) = positions.peek() {
                if at >= bytes + row.len() {
                    break;
                }
                if let Some(index) = end.checked_sub(rows.len() - i) {
                    let left = skip + row[..at - bytes].width();
                    group.push((index, left, left + query.width().saturating_sub(1), pad));
                }
                positions.next();
            }
            bytes += row.len();
        }
        hits.extend(group.into_iter().rev());
        end = end.saturating_sub(rows.len());
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ran_continuations_stay_inside_the_guide() {
        let mut ui = crate::style::Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        let mut group = super::super::tools::Group::default();
        group.push(
            ToolDisplay {
                name: "bash",
                command: "echo abcdefghi".into(),
                description: "检查测试结果".into(),
                count: 1,
            },
            "中文abcdefghi\n[exit 1, 0s]",
            None,
        );
        for expanded in [false, true] {
            group.expanded = expanded;
            let entry = group.render(ui, 12);
            let rows: Vec<_> = LineKind::Tool(ui)
                .lines(&entry)
                .flat_map(|line| line.layout(12).0)
                .collect();
            let plain: Vec<_> = rows.iter().map(|s| clean(s)).collect();
            assert!(
                plain[1..]
                    .iter()
                    .all(|row| row.starts_with(" │  ") && row.width() <= 12),
                "{plain:?}"
            );
            if !expanded {
                assert!(plain.iter().any(|s| s == " │  $ echo …"));
                continue;
            }
            assert!(plain.iter().any(|s| s == " │    bcdefg"));
            assert!(plain.iter().any(|s| s == " │    cdefgh"));
            assert!(plain.iter().any(|s| s == " │  结果"));
        }
    }
    #[test]
    fn tool_wraps_preserve_copy_and_search_offsets_on_resize() {
        let mut ui = Ui::new(Default::default());
        ui.live = false;
        let text = " │    中文abcdefghij";
        let line = LineKind::Tool(ui).line(text);
        for width in 5..32 {
            let (rows, guide) = line.layout(width);
            assert!(rows.iter().all(|row| row.width() <= width));
            if width < 6 {
                continue;
            }
            let mut joins = vec![Some(guide.width()); rows.len()];
            joins[0] = None;
            assert_eq!(
                super::super::select::selected(&rows, &joins, (0, 6), (rows.len() - 1, 99)),
                "中文abcdefghij"
            );
        }
        assert_eq!(search([line].into_iter(), 3, 12, "bcde"), [(0, 11, 14, 6)]);
        assert_eq!(search([line].into_iter(), 3, 12, "def"), [(1, 7, 9, 6)]);
        assert_eq!(search([line].into_iter(), 1, 80, "def"), [(0, 13, 15, 6)]);
    }
    #[test]
    fn prompt_wraps_keep_copy_and_search_aligned_on_resize() {
        let mut ui = Ui::new(Default::default());
        ui.live = true;
        let body = "中文abcdefghij👩‍💻";
        let text = ui.user_text(body);
        let line = LineKind::Prompt(ui).line(&text);
        for width in 5..32 {
            let (rows, guide) = line.layout(width);
            for (i, row) in rows.iter().enumerate() {
                let row = clean(row);
                assert!(row.width() <= width, "{row:?}");
                assert!(row.starts_with(if i == 0 { " › " } else { " │ " }));
            }
            let mut joins = vec![Some(guide.width()); rows.len()];
            joins[0] = None;
            assert_eq!(
                super::super::select::selected(&rows, &joins, (0, 0), (rows.len() - 1, 99)),
                body
            );
        }
        assert_eq!(search([line].into_iter(), 2, 12, "efg"), [(0, 11, 13, 3)]);
        assert_eq!(search([line].into_iter(), 2, 12, "ghi"), [(1, 4, 6, 3)]);
    }
    #[test]
    fn reply_wraps_keep_copy_and_search_aligned_on_resize() {
        let mut ui = Ui::new(Default::default());
        ui.live = true;
        let text = crate::markdown::render(ui, "**注意**：中文 abcdefghij", 80);
        let line = LineKind::Reply(ui).line(&text);
        for width in 5..32 {
            let (rows, guide) = line.layout(width);
            let mut joins = vec![Some(guide.width()); rows.len()];
            joins[0] = None;
            for (i, row) in rows.iter().enumerate() {
                let plain = clean(row);
                assert!(plain.width() <= width, "{plain:?}");
                if i > 0 {
                    assert!(
                        plain.starts_with(if width < 6 { " │ " } else { " │  " }),
                        "{plain:?}"
                    );
                }
            }
            assert_eq!(
                super::super::select::selected(&rows, &joins, (0, 0), (rows.len() - 1, 99)),
                "注意：中文 abcdefghij"
            );
        }
        assert_eq!(search([line].into_iter(), 3, 12, "中文"), [(0, 10, 13, 4)]);
        assert_eq!(search([line].into_iter(), 3, 12, "abc"), [(1, 7, 9, 4)]);
    }
    #[test]
    fn cjk_punctuation() {
        assert_eq!(wrap("你好，今天", 4), ["你", "好，", "今天"]);
    }
    #[test]
    fn find_is_independent_of_soft_wraps_and_styles() {
        let log =
            ["not here", "\x1b[31mEOF (502)\x1b[0m", "end"].map(|text| LineKind::Plain.line(text));
        assert_eq!(search(log.into_iter(), 5, 6, "502"), [(2, 5, 7, 0)]);
        assert_eq!(search(log.into_iter(), 3, 80, "502"), [(1, 5, 7, 0)]);
        assert!(search(log.into_iter(), 3, 80, ")end").is_empty());
    }
}
