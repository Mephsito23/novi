//! Full-screen scrollback above a fixed prompt. Reflow on resize, and only
//! replace changed rows on each frame. Never replay cursor controls from data.
use crate::style::{clean, fit};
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
            let w = g.width();
            let avoid = col > 0
                && glyphs.peek().is_some_and(|next| {
                    crate::markdown::avoid_break(g, next)
                        && col + w + next.width() > width
                        && w + next.width() <= width
                });
            if col + w > width || avoid {
                if !style.is_empty() {
                    row.push_str("\x1b[0m");
                }
                if !link.is_empty() {
                    row += "\x1b]8;;\x1b\\";
                }
                rows.push(row);
                row = link.to_owned() + style;
                col = 0;
            }
            row.push_str(g);
            col += w;
        }
        rest = &rest[n..];
    }
    if !link.is_empty() {
        row += "\x1b]8;;\x1b\\";
    }
    rows.push(row);
    rows
}

pub(super) struct Screen {
    log: VecDeque<String>,
    partial: String,
    rows: VecDeque<String>,
    width: usize,
    offset: usize,
    last: Vec<String>,
    held: Option<Vec<String>>,
    cursor: Option<(usize, usize)>,
    groups: VecDeque<super::tools::Group>,
    pub live_tool: String,
    pub preview: String,
    pub summary_preview: String,
    rendered_preview: Vec<String>,
    preview_len: usize,
    replies: std::collections::BTreeMap<usize, String>,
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
    last_first: usize,
}
impl Screen {
    pub fn open(ui: crate::style::Ui) -> io::Result<Self> {
        let mut screen = Self {
            log: VecDeque::new(),
            partial: String::new(),
            rows: VecDeque::new(),
            width: 0,
            offset: 0,
            last: Vec::new(),
            held: None,
            cursor: None,
            groups: VecDeque::new(),
            live_tool: String::new(),
            preview: String::new(),
            summary_preview: String::new(),
            rendered_preview: vec![],
            preview_len: 0,
            replies: Default::default(),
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
            last_first: 0,
        };
        screen.enter()?;
        Ok(screen)
    }
    // Only freeze visible rows. The bounded scrollback keeps receiving the
    // original events, so releasing never replays a tool or drops new lines.
    pub fn hold(&mut self, enabled: bool) {
        if enabled && self.held.is_none() {
            // A command can finish between paints. Snapshot the committed log, not
            // the last frame (which may still show a running command or a preview).
            let width = crate::style::size().0.max(1);
            let mut rows: Vec<_> = self
                .log
                .iter()
                .rev()
                .flat_map(|entry| entry.rsplit('\n'))
                .flat_map(|line| wrap(line, width).into_iter().rev())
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
                if self.width > 0 {
                    let rows = wrap(&line, self.width);
                    if self.offset > 0 {
                        self.offset += rows.len();
                    }
                    self.rows.extend(rows);
                }
                self.log.push_back(line);
            } else {
                self.partial.push_str(piece);
            }
        }
        let dropped = self.log.len().saturating_sub(LIMIT);
        if dropped > 0 {
            self.log.drain(..dropped);
            self.groups.retain(|g| g.at >= dropped);
            for g in &mut self.groups {
                g.at -= dropped;
            }
            self.replies = self
                .replies
                .split_off(&dropped)
                .into_iter()
                .map(|(i, s)| (i - dropped, s))
                .collect();
        }
        while self.rows.len() > LIMIT {
            self.rows.pop_front();
        }
        self.dirty = true;
    }
    pub fn theme(&mut self, ui: crate::style::Ui) {
        self.ui = ui;
        if self.light != ui.light() {
            self.light = ui.light();
            for line in &mut self.log {
                crate::style::recolor(line, self.light);
            }
            crate::style::recolor(&mut self.partial, self.light);
            self.width = 0;
            self.redraw();
        }
    }
    pub fn reply(&mut self, raw: String) {
        if raw.is_empty() {
            return;
        }
        self.append(&format!(
            "{}\n\n",
            self.ui.paint(crate::style::Tone::Rule, " │")
        ));
        let at = self.log.len() - 1;
        let rendered = crate::markdown::render(
            self.ui,
            &raw,
            if self.width == 0 {
                crate::style::size().0
            } else {
                self.width
            },
        );
        if self.width > 0 {
            self.rows.pop_back();
            let before = self.rows.len();
            self.rows
                .extend(rendered.split('\n').flat_map(|s| wrap(s, self.width)));
            if self.offset > 0 {
                self.offset += self.rows.len().saturating_sub(before + 1);
            }
            self.rows.drain(..self.rows.len().saturating_sub(LIMIT));
        }
        self.log[at] = rendered;
        self.replies.insert(at, raw);
    }
    pub fn finish_preview(&mut self, keep: bool) {
        let text = std::mem::take(&mut self.preview);
        self.summary_preview.clear();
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
        self.replies.clear();
        self.finish_preview(false);
        self.log.clear();
        self.partial.clear();
        self.groups.clear();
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
            .nth(limit.min(4) - 1)
            .map_or(0, |(i, _)| i + 1);
        &text[start.max(text.ceil_char_boundary(text.len().saturating_sub(40000)))..]
    }
    pub fn running(&self) -> bool {
        self.groups.back().is_some_and(|g| g.running)
    }
    pub fn start_tool(&mut self, cmd: &str) {
        self.tool(cmd, "", "", None);
        if let Some(g) = self.groups.back_mut() {
            g.running = true;
            self.log[g.at] = g.render(self.expanded);
        }
    }
    pub fn tool(
        &mut self,
        command: &str,
        output: &str,
        description: &str,
        file: Option<std::path::PathBuf>,
    ) {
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
            self.groups.push_back(group);
        }
        if let Some(g) = self.groups.back_mut() {
            g.push(command, output, description, file);
            self.log[g.at] = g.render(self.expanded);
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
            if y == 0 && self.last_first > 0 {
                self.scroll(1);
            } else if y >= height - 1 && self.offset > 0 {
                self.scroll(-1);
            }
        }
        let first = count.saturating_sub(height + self.offset);
        let row = first + y.min(height - 1);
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
        let mut end = self.rows.len();
        for (index, entry) in self.log.iter().enumerate().rev() {
            if end <= a.0 {
                break;
            }
            let mut padding = std::collections::BTreeMap::new();
            if entry.contains('\n')
                && let Some(raw) = self.replies.get(&index)
            {
                crate::markdown::layout(self.ui, raw, self.width, |line, pad| {
                    padding.insert(line, pad);
                });
            }
            let mut number = entry.split('\n').count();
            for line in entry.rsplit('\n') {
                if end <= a.0 {
                    break;
                }
                number -= 1;
                let start = end.saturating_sub(wrap(line, self.width).len());
                for i in (start + 1).max(a.0)..end.min(b.0 + 1) {
                    joins[i - a.0] = Some(0);
                }
                if (a.0..=b.0).contains(&start) {
                    joins[start - a.0] = padding.get(&number).copied();
                }
                end = start;
            }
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
            messages.rfind(|i| *i < self.last_first)
        } else {
            messages.into_iter().find(|i| *i > self.last_first)
        };
        if let Some(i) = target {
            self.offset = self.rows.len().saturating_sub(i + self.visible);
        } else if !older {
            self.offset = 0;
        }
        self.dirty = true;
    }
    pub fn scroll(&mut self, delta: i32) {
        self.offset = self.offset.saturating_add_signed(delta as isize);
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
        self.expanded = !self.expanded;
        if !self.earlier.is_empty() {
            let mut log = std::mem::take(&mut self.log);
            let replies = std::mem::take(&mut self.replies);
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
            self.replies
                .extend(replies.into_iter().map(|(i, r)| (i + n, r)));
            self.groups.extend(groups.into_iter().map(|mut g| {
                g.at += n;
                g
            }));
            self.live_tool = live;
            self.partial = partial;
        }
        for g in &self.groups {
            self.log[g.at] = g.render(self.expanded);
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
            if self.offset > 0 && self.width > 0 && !self.last.is_empty() {
                let old = self.width;
                let mut at = self.last_first;
                for (index, entry) in self.log.iter().enumerate() {
                    let count = entry
                        .split('\n')
                        .map(|line| wrap(line, old).len())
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
                for (&at, raw) in &self.replies {
                    self.log[at] = crate::markdown::render(self.ui, raw, width);
                }
                self.rows = self
                    .log
                    .iter()
                    .flat_map(|s| s.split('\n'))
                    .flat_map(|s| wrap(s, width))
                    .collect();
                self.rows.drain(..self.rows.len().saturating_sub(LIMIT));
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
                let body = crate::markdown::render(self.ui, &self.preview, width);
                let separator = self.ui.paint(crate::style::Tone::Rule, " │");
                self.rendered_preview = self
                    .summary_preview
                    .lines()
                    .chain((!body.is_empty()).then_some(separator.as_str()))
                    .chain(body.lines())
                    .flat_map(|s| wrap(s, width))
                    .collect();
                self.preview_len = preview_len;
            }
            let preview = &self.rendered_preview;
            // Folded output lives below the active command. Search still needs its rows.
            if self.expanded || self.find.is_some() {
                let output = if self.expanded {
                    &self.live_tool
                } else {
                    self.live_tail(4)
                };
                for line in output.lines() {
                    extra.extend(wrap(&format!(" │    {line}"), width));
                }
            }
            let len = self.rows.len() + preview.len() + extra.len();
            if let Some((index, within, old_count)) = anchor {
                let count = |entry: &String| {
                    entry
                        .split('\n')
                        .map(|line| wrap(line, width).len())
                        .sum::<usize>()
                };
                let before = self.log.iter().take(index).map(count).sum::<usize>();
                let at = before + within * count(&self.log[index]) / old_count;
                self.offset = len.saturating_sub(at + available);
            }
            let mut found = Vec::new();
            if let Some(query) = self.find.as_ref().filter(|q| !q.is_empty()) {
                let mut matches = search(&self.log, self.rows.len(), width, query);
                if !extra.is_empty() || !preview.is_empty() {
                    let active = preview.iter().chain(&extra).cloned().collect();
                    let mut live = search(&active, len, width, query);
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
                for (i, (row, left, right)) in found.into_iter().enumerate() {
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
                        start = 0;
                    }
                }
                for (line, ranges) in lines.iter_mut().zip(spans) {
                    super::select::mark_matches(line, ranges);
                }
            }
            self.last_first = first;
            self.visible = available;
            self.extra = extra;
            self.selection.highlight(&mut lines, first);
            if self.offset > 0
                && !self.selection.dragging()
                && self.find.is_none()
                && let Some(last) = lines.last_mut()
            {
                *last = fit(
                    &format!("  ↓ {} newer lines · End for latest", self.offset),
                    width,
                );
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
        let lines = self
            .log
            .iter()
            .rev()
            .flat_map(|line| line.split('\n').rev())
            .take(EXIT_LINES)
            .collect::<Vec<_>>();
        for line in lines.into_iter().rev() {
            let _ = writeln!(out, "{}", clean(line));
        }
        if !self.partial.is_empty() {
            let _ = writeln!(out, "{}", clean(&self.partial));
        }
    }
}

// Search logical lines so a resize cannot hide a match across a soft wrap.
// Count back from the bottom because the rendered log has its own row limit.
fn search(
    log: &VecDeque<String>,
    mut end: usize,
    width: usize,
    query: &str,
) -> Vec<(usize, usize, usize)> {
    let query = query.to_lowercase();
    let mut hits = vec![];
    for line in log.iter().rev().flat_map(|s| s.split('\n').rev()) {
        if end == 0 {
            break;
        }
        let plain = clean(line).replace('\t', "    ").to_lowercase();
        let rows = wrap(&plain, width);
        let mut positions = plain.match_indices(&query).peekable();
        let mut bytes = 0;
        let mut group = vec![];
        for (i, row) in rows.iter().enumerate() {
            while let Some(&(at, _)) = positions.peek() {
                if at >= bytes + row.len() {
                    break;
                }
                if let Some(index) = end.checked_sub(rows.len() - i) {
                    let left = row[..at - bytes].width();
                    group.push((index, left, left + query.width().saturating_sub(1)));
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
    fn cjk_punctuation() {
        assert_eq!(wrap("你好，今天", 4), ["你", "好，", "今天"]);
    }
    #[test]
    fn find_is_independent_of_soft_wraps_and_styles() {
        let log = VecDeque::from([
            "not here".into(),
            "\x1b[31mEOF (502)\x1b[0m".into(),
            "end".into(),
        ]);
        assert_eq!(search(&log, 5, 6, "502"), [(2, 5, 7)]);
        assert_eq!(search(&log, 3, 80, "502"), [(1, 5, 7)]);
        assert!(search(&log, 3, 80, ")end").is_empty());
    }
}
