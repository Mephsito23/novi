//! Full-screen scrollback above a fixed prompt. Reflow on resize, and only
//! replace changed rows on each frame. Never replay cursor controls from data.
use super::ToolDisplay;
use crate::style::{
    Tone::{Accent, Code, Dim, Rule, Shell},
    Ui, clean, fit,
};
use crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture, MouseButton, MouseEvent, MouseEventKind},
    queue, terminal,
};
use std::{
    collections::VecDeque,
    io::{self, Write},
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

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
    User(std::ops::Range<usize>),
    Reply(String),
    Notice,
}
#[derive(Clone, Copy)]
enum LineKind {
    Plain,
    Prompt(Ui),
    User(Ui),
    Reply(Ui),
    Tool(Ui),
}
impl LineKind {
    fn entry(ui: Ui, tool: bool, message: Option<&Message>) -> Self {
        match message {
            Some(Message::User(_)) if tool => Self::Prompt(ui),
            Some(Message::Prompt) => Self::Prompt(ui),
            Some(Message::User(_)) => Self::User(ui),
            Some(Message::Reply(_) | Message::Notice) => Self::Reply(ui),
            None if tool => Self::Tool(ui),
            None => Self::Plain,
        }
    }
    fn append_rows(
        self,
        text: &str,
        width: usize,
        rows: &mut VecDeque<String>,
        message: Option<&mut Message>,
    ) {
        let start = rows.len();
        for line in self.lines(text) {
            rows.extend(line.layout(width).0);
        }
        if let Some(Message::User(range)) = message {
            *range = start..rows.len();
        }
    }
    fn line(self, text: &str) -> LogLine<'_> {
        LogLine { text, kind: self }
    }
    fn lines(self, entry: &str) -> impl DoubleEndedIterator<Item = LogLine<'_>> {
        // Reserve the same non-copying separators as the rest of the conversation.
        let edge = matches!(self, Self::User(_)).then(|| Self::Plain.line(" │"));
        edge.into_iter()
            .chain(entry.split('\n').map(move |text| self.line(text)))
            .chain(edge)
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
            LineKind::Prompt(ui) | LineKind::User(ui) => (ui, super::PROMPT_GUIDE),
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
        let (tone, width) = if matches!(self.kind, LineKind::User(_)) {
            (Accent, width.saturating_sub(2).max(5))
        } else {
            (Rule, width)
        };
        let indent = ui.paint(tone, guide);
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

// Previews keep just their visible rows in the scrollback. Alt+O still
// exposes the full logical lines for keyboard navigation and transcript search.
#[derive(Default)]
enum WindowPosition {
    #[default]
    Start,
    Latest,
    Pinned(usize),
}

#[derive(Default)]
pub(super) struct ToolWindow {
    rows: Vec<(String, Option<usize>)>,
    position: WindowPosition,
    live_start: usize,
    live_bytes: usize,
    diff: super::tools::Diff,
    height: usize,
    reveal: bool,
    selection: super::select::Selection,
}
impl ToolWindow {
    fn limit(available: usize) -> usize {
        // Leave room for the summary and the newer-lines hint.
        available.saturating_sub(2).clamp(1, 8)
    }
    // Reserve a gap and a rail up front so new output never rewraps earlier rows.
    fn content_width(width: usize) -> usize {
        width.saturating_sub(2).max(5)
    }
    fn push_line(&mut self, line: LogLine<'_>, width: usize) {
        let (rows, guide) = line.layout(Self::content_width(width));
        for (i, row) in rows.into_iter().enumerate() {
            self.rows.push((row, (i > 0).then(|| guide.width())));
        }
    }
    pub(super) fn layout(&mut self, ui: Ui, width: usize, details: &str) {
        self.rows.clear();
        for line in LineKind::Tool(ui).lines(details).skip(1) {
            self.push_line(line, width);
        }
        self.live_start = self.rows.len();
        self.live_bytes = 0;
        self.resize(self.height);
    }
    pub(super) fn new_output(&mut self) {
        if !self.selection.dragging() && !matches!(self.position, WindowPosition::Pinned(_)) {
            self.position = WindowPosition::Latest;
        }
    }
    fn sync_live(&mut self, ui: Ui, width: usize, text: &str) {
        if !text
            .get(..self.live_bytes)
            .is_some_and(|s| s.ends_with('\n'))
        {
            self.live_bytes = 0;
            self.rows.truncate(self.live_start);
            self.diff = Default::default();
        }
        let indent = ui.paint(Rule, " │    ");
        for line in text[self.live_bytes..].lines() {
            let row = indent.clone() + &ui.paint(self.diff.tone(line), line);
            self.push_line(LineKind::Tool(ui).line(&row), width);
        }
        self.live_bytes = text.len();
        // A redaction or a rewritten progress line can shrink the window before redraw.
        self.resize(self.height);
    }
    fn top(&self) -> usize {
        let bottom = self.rows.len().saturating_sub(self.height);
        match self.position {
            WindowPosition::Start => 0,
            WindowPosition::Latest => bottom,
            WindowPosition::Pinned(top) => top.min(bottom),
        }
    }
    fn resize(&mut self, limit: usize) {
        self.height = limit.min(self.rows.len());
    }
    fn visible(&self) -> &[(String, Option<usize>)] {
        let top = self.top();
        &self.rows[top..top + self.height]
    }
    fn decorate_header(&self, ui: Ui, width: usize, header: &mut String) {
        let total = self.rows.len();
        if total <= self.height || self.height == 0 {
            return;
        }
        let room = width.saturating_sub(clean(header).width());
        if room < 3 {
            return;
        }
        let top = self.top();
        let end = top + self.height;
        let arrow = if top == 0 {
            "↓"
        } else if end == total {
            "↑"
        } else {
            "↕"
        };
        let range = format!("{}–{end}/{total} ", top + 1);
        let label = if range.width() + 3 <= room {
            range
        } else {
            let short = format!("{end}/{total} ");
            if short.width() + 3 <= room {
                short
            } else {
                String::new()
            }
        };
        let gap = room - label.width() - 1;
        if gap >= 8 {
            *header += "  ";
            *header += &ui.paint(Rule, &"─".repeat(gap - 4));
            *header += "  ";
        } else {
            *header += &" ".repeat(gap);
        }
        *header += &ui.paint(Dim, &label);
        *header += &ui.paint(Accent, arrow);
    }
    fn select(
        &mut self,
        m: MouseEvent,
        end: usize,
        repeat: &mut Option<(MouseEvent, std::time::Instant)>,
    ) -> Option<String> {
        let y = usize::from(m.row);
        let index = self
            .height
            .saturating_sub(end.saturating_sub(y))
            .min(self.height - 1);
        if m.kind == MouseEventKind::Down(MouseButton::Left) {
            self.position = WindowPosition::Pinned(self.top());
        }
        if m.kind == MouseEventKind::Drag(MouseButton::Left) {
            let delta = if index == 0 {
                1
            } else if index + 1 == self.height {
                -1
            } else {
                0
            };
            let old = self.top();
            self.scroll(delta);
            if self.top() != old {
                *repeat = Some((m, std::time::Instant::now()));
            }
        }
        let row = self.top() + index;
        let selected = self.selection.mouse(m, row, &self.rows[row].0);
        if !self.selection.dragging() && self.top() + self.height == self.rows.len() {
            self.position = WindowPosition::Latest;
        }
        let (a, b) = selected?;
        let slice = self.rows.get(a.0..=b.0)?;
        let (lines, joins): (Vec<_>, Vec<_>) = slice.iter().cloned().unzip();
        Some(super::select::selected(
            &lines,
            &joins,
            (0, a.1),
            (b.0 - a.0, b.1),
        ))
    }
    // Paint only the visible slice. Keep the rail out of copy and search text.
    fn scrollbar(&self, ui: Ui, width: usize, lines: &mut [String], end: usize) {
        let start = end.saturating_sub(self.height);
        let stop = end.min(lines.len());
        let Some(body) = lines.get_mut(start..stop) else {
            return;
        };
        let skipped = self.height.saturating_sub(end);
        self.selection.highlight(body, self.top() + skipped);
        let total = self.rows.len();
        if total <= self.height || self.height == 0 {
            return;
        }
        let size = (self.height * self.height / total).max(1);
        let travel = total - self.height;
        let pos = (self.top() * (self.height - size) + travel / 2) / travel;
        let thumb = ui.paint(Accent, "┃");
        let track = ui.paint(Rule, "│");
        for (i, line) in (skipped..).zip(body) {
            let room = width.saturating_sub(clean(line).width());
            if room > 0 {
                *line += &" ".repeat(room - 1);
                *line += if (pos..pos + size).contains(&i) {
                    &thumb
                } else {
                    &track
                };
            }
        }
    }
    fn refresh(&self, rows: &mut VecDeque<String>, end: usize) {
        for (i, (text, _)) in self.visible().iter().rev().take(end).enumerate() {
            rows[end - 1 - i].clone_from(text);
        }
    }
    fn scroll(&mut self, delta: i32) {
        let top = self.top().saturating_add_signed(-(delta as isize));
        self.position = if top >= self.rows.len() - self.height {
            WindowPosition::Latest
        } else {
            WindowPosition::Pinned(top)
        };
    }
}

// Footer rows are relative to the editor, not part of conversation scrollback.
#[derive(Default)]
pub(super) struct CommandOutput {
    text: String,
    pub command: String,
    window: ToolWindow,
    layout: (usize, bool),
    reserved: usize,
    pub hit: std::ops::Range<usize>,
}
impl CommandOutput {
    pub fn update(&mut self, text: &str, replace_last: bool, clear: bool) {
        if clear {
            self.text.clear();
        } else if replace_last {
            self.text
                .truncate(self.text.rfind('\n').map_or(0, |i| i + 1));
        }
        if clear || replace_last {
            self.window.live_bytes = 0;
        }
        self.text.push_str(&clean(text));
    }
    pub fn render(
        &mut self,
        ui: Ui,
        width: usize,
        limit: usize,
        lines: &mut Vec<String>,
        mut header: String,
    ) {
        let w = &mut self.window;
        if self.layout.0 != width {
            self.reserved = 0;
        }
        if self.layout != (width, ui.light()) {
            self.layout = (width, ui.light());
            w.live_bytes = 0;
        }
        if w.live_bytes != self.text.len() || (self.text.is_empty() && !w.rows.is_empty()) {
            w.sync_live(ui, width, &self.text);
            w.new_output();
        }
        w.resize(limit);
        let start = lines.len();
        w.decorate_header(ui, width, &mut header);
        lines.push(header);
        lines.extend(w.visible().iter().map(|(text, _)| text.clone()));
        self.hit = start..lines.len();
        w.scrollbar(ui, width, lines, self.hit.end);
        // A rewritten progress line may shrink. Keep its space, not its hit area.
        self.reserved = self.reserved.max(w.height).min(limit);
        lines.resize(start + 1 + self.reserved, String::new());
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Button {
    Group(usize),
    Latest,
}

// Smooth network bursts on the existing display clock. Only the preview is paced.
#[derive(Default)]
struct ReplyPreview {
    text: String,
    shown: usize,
    deadline: Option<Instant>,
}
impl ReplyPreview {
    fn push(&mut self, delta: &str, now: Instant) {
        if !delta.is_empty() {
            self.text.push_str(delta);
            self.deadline = Some(now + Duration::from_millis(120));
        }
    }
    fn visible(&self) -> &str {
        &self.text[..self.shown]
    }
    fn advance(&mut self, now: Instant, immediate: bool) -> bool {
        let Some(deadline) = self.deadline else {
            return false;
        };
        let frames =
            (deadline.saturating_duration_since(now).as_secs_f64() * super::FPS).ceil() as usize;
        if immediate || frames <= 1 {
            self.shown = self.text.len();
        } else {
            // Include the previous glyph: an emoji may span two network chunks.
            let start = self
                .visible()
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i);
            let mut glyphs = self.text[start..]
                .grapheme_indices(true)
                .skip(usize::from(self.shown > 0));
            let step = glyphs.clone().count().div_ceil(frames);
            self.shown = glyphs.nth(step).map_or(self.text.len(), |(i, _)| start + i);
        }
        if self.shown == self.text.len() {
            self.deadline = None;
        }
        true
    }
}

pub(super) struct Screen {
    log: VecDeque<String>,
    partial: String,
    rows: VecDeque<String>,
    width: usize,
    tool_width: usize,
    offset: usize,
    // Keep the conversation still even before there are enough new rows for an offset.
    reading_window: bool,
    last: Vec<String>,
    held: Option<Vec<String>>,
    cursor: Option<(usize, usize)>,
    groups: VecDeque<super::tools::Group>,
    buttons: Vec<(usize, std::ops::Range<usize>, Button)>,
    pressed: Option<Button>,
    drag_repeat: Option<(MouseEvent, std::time::Instant)>,
    pub live_tool: CommandOutput,
    pub side_output: CommandOutput,
    preview: ReplyPreview,
    pub summary_preview: String,
    preview_body: String,
    rendered_preview: Vec<String>,
    preview_len: usize,
    messages: std::collections::BTreeMap<usize, Message>,
    ui: crate::style::Ui,
    light: bool,
    pub(super) expanded: bool,
    pub(super) dirty: bool,
    pub find: Option<String>,
    pub user_only: bool,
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
            tool_width: crate::style::size().0.max(5),
            offset: 0,
            reading_window: false,
            last: Vec::new(),
            held: None,
            cursor: None,
            groups: VecDeque::new(),
            buttons: Vec::new(),
            pressed: None,
            drag_repeat: None,
            live_tool: Default::default(),
            side_output: Default::default(),
            preview: ReplyPreview::default(),
            summary_preview: String::new(),
            preview_body: String::new(),
            rendered_preview: vec![],
            preview_len: 0,
            messages: Default::default(),
            ui,
            light: ui.light(),
            expanded: false,
            dirty: true,
            find: None,
            user_only: false,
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
    fn window(&self, index: usize) -> Option<&ToolWindow> {
        let i = self.groups.binary_search_by_key(&index, |g| g.at).ok()?;
        self.groups[i].window.as_ref()
    }
    fn entry(&self, index: usize) -> impl DoubleEndedIterator<Item = LogLine<'_>> {
        let visible = self.window(index).map_or(&[][..], ToolWindow::visible);
        self.kind(index)
            .lines(&self.log[index])
            .chain(visible.iter().map(|(text, _)| LineKind::Plain.line(text)))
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
            if self.width == width {
                let first = self.rows.len().saturating_sub(self.offset + rows.len());
                self.frame_users(&mut rows, first, width);
            }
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
    // Standalone login/logout have no conversation; their notices are the command result.
    pub fn finish_account(&mut self) -> io::Result<()> {
        self.leave()?;
        let mut out = io::stderr().lock();
        for line in &self.log {
            writeln!(out, "{}", clean(line))?;
        }
        Ok(())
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
    fn push(&mut self, text: String, mut message: Option<Message>) {
        if self.width > 0 {
            let kind = LineKind::entry(self.ui, false, message.as_ref());
            kind.append_rows(&text, self.width, &mut self.rows, message.as_mut());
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
            for message in self.messages.values_mut() {
                if let Message::User(range) = message {
                    range.start = range.start.saturating_sub(dropped);
                    range.end = range.end.saturating_sub(dropped);
                }
            }
            for g in &mut self.groups {
                g.end_row = g.end_row.saturating_sub(dropped);
            }
        }
    }
    pub fn theme(&mut self, ui: crate::style::Ui) {
        self.ui = ui;
        if self.light != ui.light() {
            self.light = ui.light();
            for (i, line) in self.log.iter_mut().enumerate() {
                if let Some(Message::Reply(raw)) = self.messages.get(&i) {
                    *line = crate::markdown::render(ui, raw, self.tool_width);
                } else {
                    crate::style::recolor(line, self.light);
                }
            }
            // Syntax colors come from the active highlighter theme, not Ui::paint.
            for g in self
                .groups
                .iter_mut()
                .filter(|g| g.expanded || g.window.is_some())
            {
                self.log[g.at] = g.render(ui, self.tool_width);
            }
            crate::style::recolor(&mut self.partial, self.light);
            self.width = 0;
            self.redraw();
        }
    }
    pub fn prompt(&mut self, rendered: String, user: bool) {
        if !self.partial.is_empty() {
            self.append("\n");
        }
        // Mid-turn input can follow a tool, reply or another prompt without a receipt.
        if let Some(last) = self.log.len().checked_sub(1)
            && !matches!(self.kind(last), LineKind::Plain)
        {
            self.push(self.ui.paint(Rule, " │"), None);
        }
        let message = if user {
            Message::User(0..0)
        } else {
            Message::Prompt
        };
        self.push(rendered, Some(message));
        self.trim_log();
    }
    pub fn shell_result(&mut self, body: &str, time: &str, side: bool) {
        if body.is_empty() && time.is_empty() {
            return;
        }
        // The foreground prompt is already in the log. A concurrent shell needs
        // its own header, even when the model still has a tool in flight.
        if side
            || !matches!(
                self.log
                    .len()
                    .checked_sub(1)
                    .and_then(|i| self.messages.get(&i)),
                Some(Message::Prompt | Message::User(_))
            )
        {
            let command = if side {
                &self.side_output.command
            } else {
                &self.live_tool.command
            };
            let label = super::tools::command_preview(command, self.tool_width.saturating_sub(24));
            self.push(
                self.ui.paint(Rule, " ├─ ")
                    + &self.ui.paint(Shell, "local $ ")
                    + &self.ui.paint(Dim, &label),
                None,
            );
            self.trim_log();
        }
        let at = self.log.len() - 1;
        self.log[at] += &self.ui.paint(Dim, &super::tools::clock(time));
        if !body.is_empty() {
            let live = if side {
                &self.side_output
            } else {
                &self.live_tool
            };
            let mut group = super::tools::Group::default();
            group.at = at;
            group.shell = Some((self.log[at].clone(), clean(body)));
            group.expanded = self.expanded;
            group.window = (!self.expanded).then(|| ToolWindow {
                position: match live.window.position {
                    WindowPosition::Pinned(top) => WindowPosition::Pinned(top),
                    _ => WindowPosition::Latest,
                },
                ..Default::default()
            });
            self.log[at] = group.render(self.ui, self.tool_width);
            self.groups.push_back(group);
        }
        self.width = 0;
        self.dirty = true;
    }
    // Keep the original lines for reflow, search and copying, without parsing Markdown.
    pub(super) fn notice(&mut self, rendered: String) {
        if !self.partial.is_empty() {
            self.append("\n");
        }
        self.push(rendered, Some(Message::Notice));
        self.trim_log();
    }
    pub fn reply(&mut self, raw: String) {
        if raw.is_empty() {
            return;
        }
        self.append(&format!(
            "{}\n",
            self.ui.paint(crate::style::Tone::Rule, " │")
        ));
        let rendered = crate::markdown::render(self.ui, &raw, self.tool_width);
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
    pub fn preview(&mut self, delta: &str) {
        self.preview.push(delta, Instant::now());
    }
    pub fn advance_preview(&mut self) {
        let immediate = self.scrolled() || self.find.is_some() || self.selection.dragging();
        self.dirty |= self.preview.advance(Instant::now(), immediate);
    }
    fn layout_preview(&mut self, width: usize) {
        let len = self.preview.visible().len() + self.summary_preview.len();
        if len == self.preview_len && (len == 0 || self.width == width) {
            return;
        }
        // Use the final reply's position and width even with a tool preview open.
        self.preview_body = crate::markdown::preview(self.ui, self.preview.visible(), width);
        let separator = self.ui.paint(Rule, " │");
        self.rendered_preview = self
            .preview_lines(&separator)
            .flat_map(|line| line.layout(width).0)
            .collect();
        self.preview_len = len;
    }
    pub fn finish_preview(&mut self, keep: bool) {
        let text = std::mem::take(&mut self.preview).text;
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
        self.messages.clear();
        self.finish_preview(false);
        self.log.clear();
        self.partial.clear();
        self.groups.clear();
        self.buttons.clear();
        self.pressed = None;
        self.rows.clear();
        self.selection = Default::default();
        self.live_tool = Default::default();
        self.expanded = false;
        self.find_text(None);
        self.redraw();
    }
    // Local shell results can follow a still-running model tool.
    fn latest_tool_index(&self) -> Option<usize> {
        self.groups.iter().rposition(|g| g.shell.is_none())
    }
    fn running_index(&self) -> Option<usize> {
        self.latest_tool_index().filter(|&i| self.groups[i].running)
    }
    pub fn update_live(&mut self, text: &str, replace_last: bool, clear: bool) {
        self.live_tool.update(text, replace_last, clear);
        self.dirty = true;
        if let Some(g) = self.running_index().map(|i| &mut self.groups[i])
            && let Some(window) = &mut g.window
        {
            window.new_output();
            if clear || replace_last {
                window.live_bytes = 0;
            }
            if self.width > 0 {
                let old_height = window.height;
                window.sync_live(self.ui, self.width, &self.live_tool.text);
                // Reflow only when the window changes height.
                if old_height == window.rows.len().min(ToolWindow::limit(self.visible)) {
                    window.refresh(&mut self.rows, g.end_row);
                } else {
                    self.width = 0;
                }
            }
        }
    }
    pub fn live_tail(&self, limit: usize) -> &str {
        if limit == 0 {
            return "";
        }
        let text = self.live_tool.text.trim_end_matches('\n');
        let start = text
            .rmatch_indices('\n')
            .nth(limit.min(2) - 1)
            .map_or(0, |(i, _)| i + 1);
        &text[start.max(text.ceil_char_boundary(text.len().saturating_sub(40000)))..]
    }
    pub fn live_expanded(&self) -> bool {
        self.running_index().map_or(self.expanded, |i| {
            let g = &self.groups[i];
            g.expanded || g.window.is_some()
        })
    }
    pub fn running_tool(&self) -> Option<&ToolDisplay> {
        self.groups[self.running_index()?].running_tool()
    }
    pub fn start_tool(&mut self, display: &ToolDisplay) {
        self.record_tool(display.clone(), None, None);
    }
    pub fn tool(&mut self, display: ToolDisplay, output: &str, file: Option<std::path::PathBuf>) {
        self.record_tool(display, Some(output), file);
    }
    fn record_tool(
        &mut self,
        display: ToolDisplay,
        output: Option<&str>,
        file: Option<std::path::PathBuf>,
    ) {
        self.live_tool = Default::default();
        let latest = self.latest_tool_index();
        let running = latest.filter(|&i| self.groups[i].running);
        if let Some(i) = latest
            && let g = &mut self.groups[i]
            && !g.running
            && std::mem::take(&mut g.auto_preview)
            && let Some(window) = g.window.take()
        {
            if matches!(window.position, WindowPosition::Pinned(_)) || window.selection.dragging() {
                self.reading_window = false;
            }
            self.log[g.at] = g.render(self.ui, self.tool_width);
        }
        if running.is_none()
            && self
                .groups
                .back()
                .is_none_or(|g| g.shell.is_some() || g.at + 1 != self.log.len())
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
        let index = running.unwrap_or(self.groups.len() - 1);
        let g = &mut self.groups[index];
        g.push(display, output.unwrap_or_default(), file);
        g.running = output.is_none();
        if g.running && !g.expanded && g.window.is_none() {
            g.auto_preview = true;
            g.window = Some(ToolWindow {
                position: WindowPosition::Latest,
                ..Default::default()
            });
        }
        self.log[g.at] = g.render(self.ui, self.tool_width);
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
    pub fn search_footer(&self, footer: &crate::ui::Footer, width: usize) -> String {
        let empty = self.find.as_deref().is_none_or(str::is_empty);
        let notice = if empty && !self.user_only {
            "Tab your messages · Type to find · Esc close".into()
        } else {
            let tab = if self.user_only {
                "all"
            } else {
                "your messages"
            };
            let unit = if empty { "messages" } else { "matches" };
            format!(
                "{} of {} {unit} · Tab {tab} · ↑ older · ↓ newer · Esc close",
                self.matches.saturating_sub(self.hit),
                self.matches
            )
        };
        footer.layout(self.ui, width, false, Some(&notice), false).0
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
    pub fn toggle_find_scope(&mut self) {
        self.user_only = !self.user_only;
        self.anchor_hit = None;
        self.query_changed();
    }
    pub fn find_text(&mut self, query: Option<String>) {
        self.user_only = false;
        self.anchor_hit = None;
        self.find = query;
        self.query_changed();
    }
    pub fn repeat_drag(&mut self) {
        if let Some((m, at)) = self.drag_repeat
            && at.elapsed().as_millis() >= 75
        {
            self.drag_repeat = None;
            if self.mouse && self.find.is_none() {
                self.select(m);
            }
        }
    }
    pub fn select(&mut self, m: MouseEvent) -> Option<String> {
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
                } else if let Some(Button::Group(at)) = hit {
                    self.toggle_preview(Some(at));
                }
                return None;
            }
            Kind::Down(Left) | Kind::Drag(Left) => self.pressed = None,
            _ => {}
        }
        if matches!(m.kind, Kind::Down(Left) | Kind::Drag(Left) | Kind::Up(Left))
            && !self.selection.dragging()
        {
            self.drag_repeat = None;
            let y = usize::from(m.row);
            let down = m.kind == Kind::Down(Left);
            for output in [&mut self.live_tool, &mut self.side_output] {
                let end = self.visible + output.hit.end;
                let w = &mut output.window;
                if w.height > 0
                    && !output.hit.is_empty()
                    && (if down {
                        (end - w.height..end).contains(&y)
                    } else {
                        w.selection.dragging()
                    })
                {
                    return w.select(m, end, &mut self.drag_repeat);
                }
            }
            for g in self
                .groups
                .iter_mut()
                .rev()
                .take_while(|g| g.end_row > self.first)
            {
                let end = g.end_row - self.first;
                if let Some(w) = &mut g.window
                    && w.height > 0
                    && (if down {
                        y < self.visible && (end.saturating_sub(w.height)..end).contains(&y)
                    } else {
                        w.selection.dragging()
                    })
                {
                    let text = w.select(m, end, &mut self.drag_repeat);
                    w.refresh(&mut self.rows, g.end_row);
                    self.reading_window =
                        w.selection.dragging() || matches!(w.position, WindowPosition::Pinned(_));
                    return text;
                }
            }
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
        let record = |mut end: usize,
                      entry: &str,
                      kind: LineKind,
                      raw: Option<&str>,
                      joins: &mut [Option<usize>]| {
            let mut padding = std::collections::BTreeMap::new();
            if entry.contains('\n')
                && let Some(raw) = raw
            {
                crate::markdown::layout(self.ui, raw, self.width, |line, pad| {
                    padding.insert(line, pad);
                });
            }
            let mut number = kind.lines(entry).count();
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
        if b.0 >= self.rows.len()
            && a.0 < extra_start
            && !self.rendered_preview.is_empty()
            && !self.preview_body.is_empty()
        {
            record(
                extra_start,
                &self.preview_body,
                LineKind::Reply(self.ui),
                Some(self.preview.visible()),
                &mut joins,
            );
        }
        let mut end = self.rows.len();
        for (index, entry) in self.log.iter().enumerate().rev() {
            if end <= a.0 {
                break;
            }
            if let Some(window) = self.window(index) {
                for (i, (_, join)) in window.visible().iter().enumerate().rev() {
                    if end <= a.0 {
                        break;
                    }
                    end -= 1;
                    if end <= b.0 {
                        // The first visible row never continues the summary above it.
                        joins[end - a.0] = if i == 0 { None } else { *join };
                    }
                }
            }
            let raw = match self.messages.get(&index) {
                Some(Message::Reply(raw)) => Some(raw.as_str()),
                _ => None,
            };
            end = record(end, entry, self.kind(index), raw, &mut joins);
        }
        Some(super::select::selected(
            &lines,
            &joins,
            (0, a.1),
            (b.0 - a.0, b.1),
        ))
    }
    fn user_messages(&self) -> impl DoubleEndedIterator<Item = (usize, &std::ops::Range<usize>)> {
        self.messages
            .iter()
            .filter_map(|(&i, message)| match message {
                Message::User(rows) if !rows.is_empty() => Some((i, rows)),
                _ => None,
            })
    }
    // Paint only the visible part. The frame and its padding aren't searchable or copied.
    fn frame_users(&self, lines: &mut [String], first: usize, width: usize) {
        let end = first + lines.len();
        for (i, rows) in self.user_messages().rev() {
            if rows.end <= first {
                break;
            }
            if rows.start >= end || !matches!(self.kind(i), LineKind::User(_)) {
                continue;
            }
            let mut size = 24.min(width);
            for row in self.rows.range(rows.clone()) {
                size = size.max(clean(row).width() + 2).min(width);
                if size == width {
                    break;
                }
            }
            for y in rows.start.max(first)..rows.end.min(end) {
                let line = &mut lines[y - first];
                if y == rows.start && self.rows[y] == " │" {
                    let label = if size >= 10 { "─ Me " } else { "" };
                    let rule = "─".repeat(size - 3 - label.width());
                    *line = self.ui.paint(Accent, &format!(" ╭{label}{rule}╮"));
                } else if y + 1 == rows.end {
                    let rule = "─".repeat(size - 3);
                    *line = self.ui.paint(Accent, &format!(" ╰{rule}╯"));
                } else if let Some(pad) = size.checked_sub(clean(line).width() + 1) {
                    *line += &" ".repeat(pad);
                    *line += &self.ui.paint(Accent, "│");
                }
            }
        }
    }
    fn search_user(&self, width: usize, query: &str) -> Vec<(usize, usize, usize, usize)> {
        let mut hits = vec![];
        for (i, rows) in self.user_messages().rev() {
            if query.is_empty() {
                let body = (rows.start + 1).min(rows.end - 1);
                hits.push((body, 1, 1, super::PROMPT_GUIDE.width()));
            } else {
                hits.extend(search(
                    self.kind(i).lines(&self.log[i]),
                    rows.end,
                    width,
                    query,
                ));
            }
        }
        hits
    }
    pub fn navigate(&mut self, older: bool) {
        self.reading_window = false;
        let target = if older {
            self.user_messages()
                .rfind(|(_, rows)| rows.start < self.first)
        } else {
            self.user_messages()
                .find(|(_, rows)| rows.start > self.first)
        }
        .map(|(_, rows)| rows.start);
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
    pub fn wheel(&mut self, y: u16, delta: i32) {
        let y = usize::from(y);
        if self.mouse
            && let Some(row) = y.checked_sub(self.visible)
        {
            for output in [&mut self.live_tool, &mut self.side_output] {
                if output.hit.contains(&row) && output.window.rows.len() > output.window.height {
                    output.window.scroll(delta);
                    self.dirty = true;
                    return;
                }
            }
        }
        if self.mouse
            && self.width > 0
            && self.find.is_none()
            && self.held.is_none()
            && !self.selection.dragging()
            && y + usize::from(self.offset > 0) < self.visible
        {
            let row = self.first + y;
            for g in self.groups.iter_mut().rev().take_while(|g| g.end_row > row) {
                if let Some(window) = &mut g.window
                    && window.rows.len() > window.height
                    && row >= g.end_row.saturating_sub(window.height)
                {
                    window.scroll(delta);
                    self.reading_window = matches!(window.position, WindowPosition::Pinned(_));
                    window.refresh(&mut self.rows, g.end_row);
                    self.dirty = true;
                    return;
                }
            }
        }
        self.scroll(delta);
    }
    pub fn scroll(&mut self, delta: i32) {
        self.reading_window = false;
        self.scroll_to(self.first.saturating_add_signed(-(delta as isize)));
        self.dirty = true;
    }
    pub fn scrolled(&self) -> bool {
        self.offset > 0 || self.reading_window
    }
    pub fn bottom(&mut self) {
        self.reading_window = false;
        self.offset = 0;
        self.dirty = true;
    }
    pub fn toggle_preview(&mut self, clicked: Option<usize>) {
        // At the live end target the latest group, even below a long reply.
        // When reading history, stay in the current viewport.
        let Some(g) = self.groups.iter_mut().rev().find(|g| {
            if let Some(at) = clicked {
                return g.at == at;
            }
            if g.shell.is_some() && g.window.as_ref().is_some_and(|w| w.rows.len() <= w.height) {
                return false;
            }
            let height = g.window.as_ref().map_or(0, |w| w.height);
            self.offset == 0
                || (g.end_row > self.first
                    && g.end_row.saturating_sub(height) < self.first + self.visible)
        }) else {
            return;
        };
        g.auto_preview = false;
        g.window = (!g.expanded && g.window.is_none()).then(|| ToolWindow {
            reveal: true,
            position: if g.running {
                WindowPosition::Latest
            } else {
                WindowPosition::Start
            },
            ..Default::default()
        });
        self.reading_window = g.window.is_some() && g.at + 1 < self.log.len();
        g.expanded = false;
        self.log[g.at] = g.render(self.ui, self.tool_width);
        self.width = 0;
        self.dirty = true;
    }
    pub fn toggle_all_output(&mut self) {
        self.reading_window = false;
        self.expanded = !self.expanded;
        for g in &mut self.groups {
            g.auto_preview = false;
            g.window = (!self.expanded && g.shell.is_some()).then(|| ToolWindow {
                position: WindowPosition::Latest,
                ..Default::default()
            });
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
        let search_footer = search_footer.filter(|_| editor.len() <= height);
        if editor.len() > height {
            let skip = (y + 1).saturating_sub(height);
            editor.drain(..skip);
            editor.truncate(height);
            y -= skip;
        }
        let available = height - editor.len();
        let mut frame = String::new();
        let mut anchor = None;
        let mut reveal = None;
        let window_limit = ToolWindow::limit(available);
        if window_limit != ToolWindow::limit(self.visible)
            && self.groups.iter().any(|g| g.window.is_some())
        {
            self.width = 0;
        }
        // A zero layout width requests reflow, not a terminal resize.
        let resized = self.tool_width != width || self.last.len() != height;
        if self.tool_width != width {
            for g in self.groups.iter_mut().filter(|g| !g.expanded) {
                self.log[g.at] = g.render(self.ui, width);
            }
        }
        self.layout_preview(width);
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
                // Tool toggles invalidate row positions, not Markdown or syntax highlighting.
                if self.tool_width != width {
                    for (&at, message) in &self.messages {
                        if let Message::Reply(raw) = message {
                            self.log[at] = crate::markdown::render(self.ui, raw, width);
                        }
                    }
                }
                self.rows.clear();
                let mut groups = self.groups.iter_mut().peekable();
                let guide = self.ui.paint(Rule, " │");
                let spacer = format!("\n{guide}");
                for (i, entry) in self.log.iter_mut().enumerate() {
                    let group = groups.next_if(|g| g.at == i);
                    if group.is_some() && entry.ends_with(&spacer) {
                        entry.truncate(entry.len() - spacer.len());
                    }
                    let message = self.messages.get_mut(&i);
                    let kind = LineKind::entry(self.ui, group.is_some(), message.as_deref());
                    kind.append_rows(entry, width, &mut self.rows, message);
                    if let Some(g) = group {
                        // Reserve a row only if the last visual line can't fit even "  ▸".
                        if self.mouse
                            && !(g.shell.is_some()
                                && g.window
                                    .as_ref()
                                    .is_some_and(|w| w.rows.len() <= window_limit))
                            && self
                                .rows
                                .back()
                                .is_some_and(|row| clean(row).width() + 3 > width)
                        {
                            *entry += &spacer;
                            self.rows.push_back(guide.clone());
                        }
                        if let Some(window) = &mut g.window {
                            if g.running {
                                window.sync_live(self.ui, width, &self.live_tool.text);
                            }
                            window.resize(window_limit);
                            self.rows
                                .extend(window.visible().iter().map(|(text, _)| text.clone()));
                            if std::mem::take(&mut window.reveal) {
                                reveal = Some((self.rows.len(), window.height));
                            }
                        }
                        g.end_row = self.rows.len();
                    }
                }
                self.tool_width = width;
                let dropped = self.rows.len().saturating_sub(LIMIT);
                self.trim_rows();
                if let Some((end, _)) = &mut reveal {
                    *end = end.saturating_sub(dropped);
                }
            }
            if resized {
                self.last.clear();
                frame.push_str("\x1b[2J");
            }
            self.dirty = true;
        }
        if self.dirty || self.last.get(available..) != Some(&editor) {
            let mut extra = Vec::new();
            if !self.partial.is_empty() {
                extra.extend(wrap(&self.partial, width));
            }
            let preview = &self.rendered_preview;
            // Keep the logical live lines for searches spanning two display rows.
            let output = if self
                .running_index()
                .is_some_and(|i| self.groups[i].window.is_some())
            {
                ""
            } else if self.live_expanded() {
                &self.live_tool.text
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
            if self.offset > 0
                || (self.reading_window && reveal.is_none())
                || self.selection.dragging()
            {
                self.offset = len.saturating_sub(self.first + available);
            }
            // Move the conversation only as far as needed to expose the clicked
            // summary and its window, including when reading older messages.
            if let Some((end, height)) = reveal {
                let header = end.saturating_sub(height + 1);
                let first = len
                    .saturating_sub(available + self.offset)
                    .max((end + 1).saturating_sub(available))
                    .min(header);
                self.offset = len.saturating_sub(first + available);
            }
            let mut found = Vec::new();
            if let Some(query) = self
                .find
                .as_ref()
                .filter(|q| self.user_only || !q.is_empty())
            {
                let mut matches = if self.user_only {
                    self.search_user(width, query)
                } else {
                    search(self.log_lines(), self.rows.len(), width, query)
                };
                if !self.user_only && (!extra.is_empty() || !preview.is_empty()) {
                    let separator = self.ui.paint(Rule, " │");
                    let active = self
                        .preview_lines(&separator)
                        .filter(|_| !preview.is_empty())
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
                    self.anchor_hit = (!query.is_empty()).then_some((at.0, at.1));
                    self.offset = len.saturating_sub(at.0 + available / 2 + 1);
                    found = matches;
                } else {
                    self.anchor_hit = None;
                }
                if let (Some(footer), Some(hint)) = (search_footer, editor.last_mut()) {
                    *hint = self.search_footer(footer, width);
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
            self.selection.highlight(&mut lines, first);
            self.frame_users(&mut lines, first, width);
            // Overlay controls after selection so a multi-row drag never highlights them.
            self.buttons.clear();
            let mut headers = Vec::new();
            if self.mouse && self.find.is_none() && self.held.is_none() {
                for group in self.groups.iter().rev() {
                    if group.end_row <= first {
                        break;
                    }
                    if let Some(window) = &group.window
                        && !self.selection.dragging()
                    {
                        window.scrollbar(self.ui, width, &mut lines, group.end_row - first);
                    }
                    if group.shell.is_some()
                        && group
                            .window
                            .as_ref()
                            .is_some_and(|w| w.rows.len() <= w.height)
                    {
                        continue;
                    }
                    let height = group.window.as_ref().map_or(0, |w| w.height);
                    let Some(y) = group.end_row.checked_sub(first + height + 1) else {
                        continue;
                    };
                    if y >= lines.len() || (self.offset > 0 && y + 1 == lines.len()) {
                        continue;
                    }
                    let open = group.expanded || group.window.is_some();
                    let button = if open {
                        super::tools::COLLAPSE
                    } else {
                        super::tools::EXPAND
                    };
                    let start = clean(&lines[y]).width() + 2;
                    let button = if start + button.width() <= width {
                        button
                    } else if open {
                        "▾"
                    } else {
                        "▸"
                    };
                    if start + button.width() <= width {
                        lines[y] += "  ";
                        lines[y] += &self.ui.paint(Dim, button);
                        if let Some(w) = &group.window {
                            headers.push(y);
                            w.decorate_header(self.ui, width, &mut lines[y]);
                        }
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

            for output in [&self.live_tool, &self.side_output] {
                if !output.hit.is_empty() {
                    headers.push(available + output.hit.start);
                }
            }
            for (i, line) in lines.iter().enumerate() {
                let previous = self.last.get(i);
                if previous == Some(line) {
                    continue;
                }
                let (mut col, mut text) = (1, line.as_str());
                if let Some(old) = previous
                    && headers.contains(&i)
                {
                    // Leave the command in place when just the clock or range changes.
                    // Resume only after a style reset, at a display-cell boundary.
                    let bytes = line
                        .split_inclusive("\x1b[0m")
                        .zip(old.split_inclusive("\x1b[0m"))
                        .take_while(|(a, b)| a == b && a.ends_with("\x1b[0m"))
                        .map(|(span, _)| span.len())
                        .sum::<usize>();
                    col += clean(&line[..bytes]).width();
                    text = &line[bytes..];
                }
                frame.push_str(&format!("\x1b[{};{col}H{text}\x1b[0m\x1b[K", i + 1));
            }
            self.last = lines;
            self.dirty = false;
        }
        let cursor = (available + y + 1, x.min(width) + 1);
        if frame.is_empty() && self.cursor == Some(cursor) {
            return Ok(());
        }
        self.cursor = Some(cursor);
        // Synchronized updates present one frame; older terminals ignore mode 2026.
        let update = format!(
            "\x1b[?2026h\x1b[?25l{frame}\x1b[{};{}H\x1b[?25h\x1b[?2026l",
            cursor.0, cursor.1
        );
        io::stderr().write_all(update.as_bytes())
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.leave();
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
    fn reply_animation_keeps_graphemes_whole_and_catches_up_after_a_stall() {
        let mut preview = ReplyPreview::default();
        let now = Instant::now();
        preview.push("中👩‍💻e\u{301}文", now);
        for (i, expected) in ["中", "中👩‍💻", "中👩‍💻e\u{301}", "中👩‍💻e\u{301}文"]
            .iter()
            .enumerate()
        {
            assert!(preview.advance(now + Duration::from_millis(17 * i as u64), false));
            assert_eq!(preview.visible(), *expected);
        }
        assert!(!preview.advance(now + Duration::from_millis(70), false));
        let later = now + Duration::from_secs(1);
        preview.push(&"字".repeat(500), later);
        preview.advance(later, false);
        assert!((50..100).contains(&preview.visible().graphemes(true).count()));
        preview.advance(later + Duration::from_millis(120), false);
        assert_eq!(preview.visible(), preview.text);
    }

    #[test]
    fn reply_animation_combines_split_emoji_and_skips_delay_while_reading() {
        let mut preview = ReplyPreview::default();
        let now = Instant::now();
        preview.push("👩", now);
        preview.advance(now, false);
        preview.push("‍💻继续输出", now);
        preview.advance(now, false);
        assert_eq!(preview.visible(), "👩‍💻继");
        preview.advance(now, true);
        assert_eq!(preview.visible(), "👩‍💻继续输出");
        assert!(!preview.advance(now, false));
    }

    #[test]
    fn preview_follows_new_calls_until_scrolled_back_then_resumes_at_the_bottom() {
        let ui = Ui::new(Default::default());
        let mut g = super::super::tools::Group::default();
        let add = |g: &mut super::super::tools::Group, name: &str| {
            g.push(
                ToolDisplay {
                    name: "bash",
                    command: name.into(),
                    description: String::new(),
                    count: 1,
                },
                "result\n[exit 0, 0s]",
                None,
            );
            g.render(ui, 80);
        };
        add(&mut g, "first");
        add(&mut g, "second");
        g.window = Some(ToolWindow::default());
        g.render(ui, 80);
        let w = g.window.as_mut().unwrap();
        w.resize(2);
        assert!(clean(&w.visible()[0].0).contains("first"));
        add(&mut g, "third");
        let w = g.window.as_mut().unwrap();
        assert!(clean(&w.visible()[0].0).contains("third"));
        w.scroll(2);
        let pinned = w.visible().to_vec();
        add(&mut g, "fourth");
        let w = g.window.as_mut().unwrap();
        assert_eq!(w.visible(), pinned);
        w.scroll(-4);
        add(&mut g, "fifth");
        assert!(clean(&g.window.unwrap().visible()[0].0).contains("fifth"));
    }

    #[test]
    fn footer_reflows_output_and_replaces_progress_without_stale_rows() {
        let mut ui = Ui::new(Default::default());
        ui.live = false;
        let mut output = CommandOutput::default();
        let draw = |output: &mut CommandOutput, width| {
            let mut lines = vec![];
            output.render(ui, width, 4, &mut lines, "$ job".into());
            lines
        };
        output.update("abcdefghij\n10%", false, false);
        let narrow = draw(&mut output, 14);
        assert_eq!(narrow, ["$ job", " │    abcdef", " │    ghij", " │    10%"]);
        output.update("90%", true, false);
        assert_eq!(draw(&mut output, 14)[3], " │    90%");
        assert_eq!(
            draw(&mut output, 80),
            ["$ job", " │    abcdefghij", " │    90%"]
        );
        output.update("a longer progress message", true, false);
        let tall = draw(&mut output, 14);
        output.update("1%", true, false);
        let short = draw(&mut output, 14);
        assert_eq!(short.len(), tall.len());
        assert!(short.last().unwrap().is_empty());
        assert_eq!(output.hit, 0..4);
        output.update("", false, true);
        assert_eq!(draw(&mut output, 14), ["$ job", "", "", "", ""]);
    }

    #[test]
    fn scroll_indicator_tracks_both_edges_and_fits_narrow_headers() {
        for theme in [crate::style::Theme::Dark, crate::style::Theme::Light] {
            let mut ui = Ui::new(theme);
            ui.live = true;
            let mut output = CommandOutput::default();
            output.update(&"中文│ok\n".repeat(8), false, false);
            for (delta, label, rail) in [
                (0, "5–8/8 ↑", "││┃┃"),
                (2, "3–6/8 ↕", "│┃┃│"),
                (2, "1–4/8 ↓", "┃┃││"),
            ] {
                output.window.scroll(delta);
                let mut lines = vec![];
                output.render(ui, 26, 4, &mut lines, ui.paint(Shell, "$ 测试"));
                assert!(clean(&lines[0]).ends_with(label));
                assert!(lines.iter().all(|line| clean(line).width() == 26));
                for (row, mark) in lines[1..].iter().zip(rail.chars()) {
                    assert!(clean(row).starts_with(" │    中文│ok"));
                    let tone = if mark == '┃' { Accent } else { Rule };
                    assert!(row.ends_with(&ui.paint(tone, &mark.to_string())));
                }
            }
            for (width, expected) in [(13, "$ 测试  4/8 ↓"), (9, "$ 测试  ↓"), (8, "$ 测试")]
            {
                let mut header = ui.paint(Shell, "$ 测试");
                output.window.decorate_header(ui, width, &mut header);
                assert_eq!(clean(&header), expected);
            }
        }
    }

    #[test]
    fn live_preview_replaces_progress_and_clears_stale_rows() {
        let mut ui = Ui::new(Default::default());
        ui.live = false;
        let mut w = ToolWindow::default();
        w.layout(ui, 80, "\n │  $ job");
        w.sync_live(ui, 80, "line\n");
        w.sync_live(ui, 80, "line\n10%");
        w.resize(8);
        w.sync_live(ui, 80, "line\n90%");
        assert_eq!(w.visible().len(), 3);
        assert_eq!(w.visible()[2].0, " │    90%");
        w.sync_live(ui, 80, "");
        assert_eq!(w.visible(), [(" │  $ job".to_owned(), None)]);
    }

    #[test]
    fn preview_counts_wrapped_rows_and_clamps_at_both_ends_and_on_resize() {
        let mut ui = Ui::new(Default::default());
        ui.live = false;
        let mut w = ToolWindow::default();
        let details = "\n │    中文abcdefghij\n │    last";
        w.layout(ui, 12, details);
        w.resize(ToolWindow::limit(4));
        assert_eq!(w.visible().len(), 2);
        assert_eq!(w.visible()[1].1, Some(6));
        w.scroll(-30);
        assert_eq!(w.visible()[1].0, " │    last");
        let mut lines = vec![" │    last".to_owned()];
        w.scrollbar(ui, 12, &mut lines, 1);
        assert_eq!(lines[0], " │    last ┃");
        w.scroll(30);
        assert_eq!(w.top(), 0);
        w.scroll(-30);
        w.layout(ui, 80, details);
        w.resize(ToolWindow::limit(24));
        assert_eq!(w.top(), 0);
        assert_eq!(w.visible().len(), 2);
        assert_eq!(w.visible()[0].0, " │    中文abcdefghij");
    }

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
        let line = LineKind::User(ui).line(&text);
        for width in 5..32 {
            let (rows, guide) = line.layout(width);
            for row in &rows {
                assert!(row.starts_with(&ui.paint(Accent, guide)));
                let row = clean(row);
                assert!(row.width() <= width, "{row:?}");
            }
            let mut joins = vec![Some(guide.width()); rows.len()];
            joins[0] = None;
            assert_eq!(
                super::super::select::selected(&rows, &joins, (0, 0), (rows.len() - 1, 99)),
                body
            );
        }
        assert_eq!(search([line].into_iter(), 2, 14, "efg"), [(0, 11, 13, 3)]);
        assert_eq!(search([line].into_iter(), 2, 14, "ghi"), [(1, 4, 6, 3)]);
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
    fn notice_reflows_without_losing_or_inserting_text() {
        let mut ui = Ui::new(Default::default());
        ui.live = true;
        let body = "① 请确认 `webportal/app/page.tsx`。② 请确认接口来源。";
        let text = ui.paint(Rule, " │  ") + body;
        let line = LineKind::entry(ui, false, Some(&Message::Notice)).line(&text);
        for width in [80, 14, 46, 120] {
            let (rows, guide) = line.layout(width);
            assert!(rows.iter().all(|row| clean(row).width() <= width));
            let mut joins = vec![Some(guide.width()); rows.len()];
            joins[0] = None;
            assert_eq!(
                super::super::select::selected(&rows, &joins, (0, 0), (rows.len() - 1, 150)),
                body
            );
        }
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
