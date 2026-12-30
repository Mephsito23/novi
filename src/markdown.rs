//! Terminal Markdown for live previews, completed replies and session replay.
mod mermaid;
use crate::style::{Tone::*, Ui, clean};
use unicode_width::UnicodeWidthStr;

fn cells(s: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut code = false;
    let mut escape = false;
    let s = s.trim();
    let s = s.strip_prefix('|').unwrap_or(s);
    for c in s.chars() {
        if c == '|' && !code && !escape {
            cells.push(String::new());
            continue;
        }
        if c == '`' && !escape {
            code = !code;
        }
        if c == '\\' && !escape {
            escape = true;
            continue;
        }
        if let Some(cell) = cells.last_mut() {
            if escape && c != '|' {
                cell.push('\\');
            }
            cell.push(c);
        }
        escape = false;
    }
    if cells.len() > 1 && cells.last().is_some_and(String::is_empty) {
        cells.pop();
    }
    cells.into_iter().map(|s| s.trim().to_owned()).collect()
}
fn delimiter(line: &str, n: usize) -> bool {
    let cells = cells(line);
    n > 1
        && cells.len() == n
        && cells.iter().all(|c| {
            let c = c.trim_matches(':');
            !c.is_empty() && c.bytes().all(|b| b == b'-')
        })
}
fn table(ui: Ui, rows: &[Vec<String>], align: &[String], width: usize) -> Vec<String> {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(|cell| inline(ui, cell)).collect())
        .collect();
    let n = rows[0].len();
    let budget = width.saturating_sub(3 * n + 1);
    let mut widths = vec![2; n];
    for row in &rows {
        for (w, c) in widths.iter_mut().zip(row) {
            *w = (*w).max(clean(c).width());
        }
    }
    // Allocate short columns first, then share the remaining cells.
    let mut room = budget.max(2 * n);
    let mut order: Vec<_> = (0..n).collect();
    order.sort_by_key(|&i| widths[i]);
    for (k, i) in order.into_iter().enumerate() {
        widths[i] = widths[i].min(room / (n - k));
        room -= widths[i];
    }
    let border = |a: &str, b: &str, c: &str| {
        ui.paint(
            Rule,
            &format!(
                "{a}{}{c}",
                widths
                    .iter()
                    .map(|w| "─".repeat(w + 2))
                    .collect::<Vec<_>>()
                    .join(b)
            ),
        )
    };
    let mut out = vec![border("┌", "┬", "┐")];
    for (i, row) in rows.iter().enumerate() {
        let parts: Vec<_> = row
            .iter()
            .zip(&widths)
            .map(|(s, &w)| chunks(s, w))
            .collect();
        for k in 0..parts.iter().map(Vec::len).max().unwrap_or(1) {
            let mut line = ui.paint(Rule, "│");
            for ((p, &w), align) in parts.iter().zip(&widths).zip(align) {
                let cell = p.get(k).map_or("", String::as_str);
                let padding = w.saturating_sub(clean(cell).width());
                let left = if i == 0 && !align.contains(':') {
                    padding / 2
                } else if !align.ends_with(':') {
                    0
                } else if align.starts_with(':') {
                    padding / 2
                } else {
                    padding
                };
                line += &" ".repeat(left + 1);
                line += &if i == 0 {
                    ui.paint(Bold, cell)
                } else {
                    cell.into()
                };
                line += &" ".repeat(padding - left + 1);
                line += &ui.paint(Rule, "│");
            }
            out.push(line);
        }
        if i + 1 < rows.len() {
            out.push(border("├", "┼", "┤"));
        }
    }
    out.push(border("└", "┴", "┘"));
    out
}
pub fn avoid_break(a: &str, b: &str) -> bool {
    "（【《「『〈〔“‘([{「".contains(a) || "。，、！？：；）》】」』〉〕”’…,.!?;:)]}".contains(b)
}
fn chunks(s: &str, width: usize) -> Vec<String> {
    crate::tui::wrap(s, width)
}
use std::sync::LazyLock;
use syntect::{
    highlighting::{HighlightIterator, HighlightState, Highlighter, ThemeSet},
    parsing::{ParseState, ScopeStack, SyntaxSet},
};
static SYNTAX: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_nonewlines);
static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);
pub(crate) struct Syntax {
    parser: ParseState,
    colors: Highlighter<'static>,
    state: HighlightState,
}
pub(crate) fn highlighter(ui: Ui, lang: &str) -> Option<Syntax> {
    if !ui.live || lang.is_empty() {
        return None;
    }
    let key = match lang {
        "js" | "jsx" | "ts" | "tsx" | "typescript" => "javascript",
        "sh" | "zsh" => "bash",
        "rs" => "rust",
        other => other,
    };
    let syntax = SYNTAX
        .find_syntax_by_token(key)
        .or_else(|| SYNTAX.find_syntax_by_extension(lang))?;
    let theme = THEMES.themes.get(if ui.light() {
        "InspiredGitHub"
    } else {
        "base16-ocean.dark"
    })?;
    let colors = Highlighter::new(theme);
    Some(Syntax {
        parser: ParseState::new(syntax),
        state: HighlightState::new(&colors, ScopeStack::new()),
        colors,
    })
}
pub(crate) fn highlight(ui: Ui, syntax: &mut Option<Syntax>, line: &str) -> String {
    // Zero-width grammar matches can loop even on a short line. Count parser steps too.
    let limit = std::num::NonZeroUsize::new(4096);
    if line.len() <= 8192
        && let Some(s) = syntax
        && let Ok(parsed) = s.parser.parse_line_with_limit(line, &SYNTAX, limit)
    {
        let spans = HighlightIterator::new(&mut s.state, &parsed.ops, line, &s.colors);
        let mut out = String::new();
        let mut last = None;
        for (style, text) in spans {
            let fg = style.foreground;
            if last != Some(fg) {
                out += &format!("\x1b[38;2;{};{};{}m", fg.r, fg.g, fg.b);
                last = Some(fg);
            }
            out += text;
        }
        if last.is_some() {
            out += "\x1b[0m";
        }
        return out;
    }
    // A failed parse leaves invalid state. Resume at the next code block or file.
    *syntax = None;
    ui.paint(Code, line)
}
fn fence(s: &str) -> Option<(&str, &str)> {
    let marker = *s.as_bytes().first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let n = s.bytes().take_while(|c| *c == marker).count();
    (n >= 3).then(|| s.split_at(n))
}
fn closes(line: &str, marker: &str) -> bool {
    fence(line).is_some_and(|(m, tail)| m.starts_with(marker) && tail.trim().is_empty())
}
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
fn parser(s: &str) -> Parser<'_> {
    Parser::new_ext(
        s,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS,
    )
}
pub fn web_url(s: &str) -> bool {
    s.len() <= 2048
        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        && reqwest::Url::parse(s).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.has_host()
                && u.username().is_empty()
                && u.password().is_none()
        })
}
pub fn html(text: &str) -> String {
    let mut out = String::new();
    let events = parser(text).map(|event| match event {
        Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
        Event::Start(Tag::Link { ref dest_url, .. }) if !web_url(dest_url.as_ref()) => {
            Event::Start(Tag::Link {
                link_type: pulldown_cmark::LinkType::Inline,
                dest_url: "".into(),
                title: "".into(),
                id: "".into(),
            })
        }
        // Markdown images may expose the reader's network address. Only local snapshots are embedded.
        Event::Start(Tag::Image { .. }) | Event::End(TagEnd::Image) => Event::Text("".into()),
        other => other,
    });
    pulldown_cmark::html::push_html(&mut out, events);
    out
}
// Focus on delimiters left as literal text by CommonMark. Already paired
// spans, escaped characters and code must never be rewritten by the preview.
fn loose_marks(s: &str) -> Vec<std::ops::Range<usize>> {
    let mut marks: Vec<std::ops::Range<usize>> = Vec::new();
    for (event, span) in parser(s).into_offset_iter() {
        if let Event::Text(t) = event
            && matches!(t.as_ref(), "*" | "_" | "~" | "`")
            && s[span.clone()] == *t
            && !s[..span.start].ends_with('\\')
        {
            if let Some(prev) = marks.last_mut()
                && prev.end == span.start
                && s[prev.start..].starts_with(t.as_ref())
            {
                prev.end = span.end;
            } else {
                marks.push(span);
            }
        }
    }
    marks
}

fn inline(ui: Ui, s: &str) -> String {
    let mut out = String::new();
    let mut styles = Vec::new();
    let mut link = None;
    // CommonMark leaves **注意：**正文 literal because punctuation touches a word.
    let mut bold = Vec::new();
    if s.contains("**") && s.contains(['：', '。', '！', '？', '）', '】', '》', '”']) {
        let mut start = None;
        for span in loose_marks(s) {
            if &s[span.clone()] != "**" {
                continue;
            }
            if let Some(open) = start.take() {
                if s[..span.start].ends_with(['：', '。', '！', '？', '）', '】', '》', '”'])
                {
                    bold.extend([open, span.start]);
                }
            } else if !s[span.end..].starts_with(char::is_whitespace) {
                start = Some(span.start);
            }
        }
    }
    let mut markers = bold.into_iter().peekable();
    let mut strong = false;
    for (event, range) in parser(s).into_offset_iter() {
        if matches!(event, Event::Text(_))
            && let Some(&at) = markers.peek()
        {
            if range.start == at {
                strong = !strong;
                if strong {
                    styles.push("1");
                } else {
                    styles.pop();
                }
                continue;
            }
            if range.start == at + 1 {
                markers.next();
                continue;
            }
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Strong => styles.push("1"),
                Tag::Emphasis => styles.push("3"),
                Tag::Strikethrough => styles.push("9"),
                Tag::Heading { level, .. } => {
                    use pulldown_cmark::HeadingLevel::*;
                    let accent = crate::style::sgr(Accent, ui.light());
                    if level == H1 {
                        styles.push("4");
                    }
                    styles.push(match level {
                        H1 | H2 => accent,
                        H3 => "1;4",
                        _ => "1",
                    });
                }
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                    let url = clean(&dest_url);
                    if ui.live && web_url(&url) {
                        out += &format!("\x1b]8;;{url}\x1b\\");
                    }
                    styles.push("4");
                    link = Some((url, out.len()));
                }
                _ => {}
            },
            Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough) => {
                styles.pop();
            }
            Event::End(TagEnd::Heading(_)) => styles.clear(),
            Event::End(TagEnd::Link | TagEnd::Image) => {
                styles.pop();
                if let Some((url, start)) = link.take() {
                    let label = clean(&out[start..]);
                    if ui.live && web_url(&url) {
                        out += "\x1b]8;;\x1b\\";
                    }
                    if !url.is_empty() && label != url {
                        out += &ui.paint(Dim, &format!(" ‹{url}›"));
                    }
                }
            }
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => {
                let safe = clean(&t);
                if ui.live && !styles.is_empty() {
                    out += &format!("\x1b[{}m{safe}\x1b[0m", styles.join(";"));
                } else {
                    out += &safe;
                }
            }
            Event::Code(t) => out += &ui.paint(Code, &clean(&t)),
            _ => {}
        }
    }
    out
}
// Give only the unfinished line temporary closing markers. The original text
// stays intact for the next delta and for literal unmatched markers at EOF.
fn preview_inline(s: &str) -> String {
    let mut text = s.trim_end().to_owned();
    if !s.contains(['*', '_', '~', '`']) {
        return text;
    }
    let mut open = Vec::new();
    for span in loose_marks(s) {
        let mark = &s[span.clone()];
        if span.end == s.len() {
            text.truncate(span.start);
            break;
        }
        if mark.starts_with('`') {
            open.push(mark);
            break;
        }
        if open.last() == Some(&mark) {
            open.pop();
        } else if !s[span.end..].starts_with(char::is_whitespace) {
            open.push(mark);
        }
    }
    for mark in open.into_iter().rev() {
        text += mark;
    }
    text
}

pub fn render(ui: Ui, reply: &str, columns: usize) -> String {
    layout(ui, reply, columns, |_, _| {})
}
pub fn preview(ui: Ui, reply: &str, columns: usize) -> String {
    Blocks::default().paint(ui, reply, columns, true, |_, _| {})
}
// A list or quote can wrap before the terminal does. Mark continuation padding
// separately so copied text never has to guess whether an indent was authored.
pub(crate) fn layout(
    ui: Ui,
    reply: &str,
    columns: usize,
    continuation: impl FnMut(usize, usize),
) -> String {
    Blocks::default().paint(ui, reply, columns, false, continuation)
}

#[derive(Default)]
struct Blocks {
    started: bool,
    gap: bool,
    code: Option<String>,
    syntax: Option<Syntax>,
}
impl Blocks {
    fn paint(
        &mut self,
        ui: Ui,
        reply: &str,
        columns: usize,
        preview: bool,
        mut continuation: impl FnMut(usize, usize),
    ) -> String {
        let width = columns.saturating_sub(4).max(4);
        let text = clean(reply).replace('\t', "    ");
        let lines: Vec<_> = text.lines().collect();
        let mut result = vec![];
        let partial = preview && !text.ends_with('\n');
        let mut i = 0;
        while i < lines.len() {
            let s = lines[i];
            i += 1;
            let trimmed = s.trim_start();
            if let Some(marker) = &self.code {
                if closes(trimmed, marker) {
                    self.code = None;
                } else if !(partial
                    && i == lines.len()
                    && !trimmed.is_empty()
                    && marker.starts_with(trimmed))
                {
                    result.push(highlight(ui, &mut self.syntax, s));
                }
                continue;
            }
            // Only materialize a paragraph gap when another block follows it.
            if trimmed.is_empty() {
                self.gap = self.started || !result.is_empty();
                continue;
            }
            if self.gap {
                result.push(String::new());
                self.gap = false;
            }
            if let Some((marker, info)) = fence(trimmed) {
                if mermaid::fence(info)
                    && let Some(len) = lines[i..]
                        .iter()
                        .position(|s| closes(s.trim_start(), marker))
                    && let Some(rows) = mermaid::render(ui, &lines[i..i + len], width)
                {
                    result.extend(rows);
                    i += len + 1;
                    continue;
                }
                let lang = info.split_whitespace().next().unwrap_or_default();
                self.code = Some(marker.to_owned());
                self.syntax = highlighter(ui, lang);
                continue;
            }
            if let Some(mut diagram) = mermaid::header(trimmed) {
                let mut end = i + lines[i..].iter().take_while(|s| diagram.row(s)).count();
                let complete = !preview || end < lines.len() - usize::from(partial);
                // Blank lines between diagram rows belong to the diagram, not its trailing gap.
                while end > i && lines[end - 1].trim().is_empty() {
                    end -= 1;
                }
                if end > i {
                    let source = &lines[i - 1..end];
                    if complete && let Some(rows) = mermaid::render(ui, source, width) {
                        result.extend(rows);
                    } else {
                        result.extend(source.iter().map(|s| ui.paint(Code, s)));
                    }
                    i = end;
                    continue;
                }
            }
            if s.contains('|') && i < lines.len() {
                let header = cells(s);
                let n = header.len();
                if n * 5 < width && delimiter(lines[i], n) {
                    i += 1;
                    let align = cells(lines[i - 1]);
                    let mut rows = vec![header];
                    while i < lines.len() && lines[i].contains('|') {
                        let mut row = cells(lines[i]);
                        if row.len() > n || fence(lines[i].trim_start()).is_some() {
                            break;
                        }
                        if partial
                            && i + 1 == lines.len()
                            && let Some(cell) = row.last_mut()
                        {
                            *cell = preview_inline(cell);
                        }
                        row.resize(n, String::new());
                        rows.push(row);
                        i += 1;
                    }
                    result.extend(table(ui, &rows, &align, width));
                    continue;
                }
            }
            if let Some(marker @ ('-' | '*' | '_')) = trimmed.chars().next()
                && trimmed.chars().all(|ch| ch == marker || ch == ' ')
                && trimmed.matches(marker).count() >= 3
            {
                result.push(ui.paint(Rule, &"─".repeat(width)));
                continue;
            }
            let indent = &s[..s.len() - trimmed.len()];
            let mut lead = indent.to_string();
            let mut body = trimmed;
            while let Some(quote) = body.strip_prefix('>') {
                lead += "▌ ";
                body = quote.trim_start();
            }
            if ["- ", "* ", "+ "].iter().any(|p| body.starts_with(p)) {
                body = &body[2..];
                if let Some(rest) = body.strip_prefix("[ ] ") {
                    lead += "☐ ";
                    body = rest;
                } else if let Some(rest) = body
                    .strip_prefix("[x] ")
                    .or_else(|| body.strip_prefix("[X] "))
                {
                    lead += "☑ ";
                    body = rest;
                } else {
                    lead += "• ";
                }
            } else if let Some((prefix, tail)) = body.split_once(' ')
                && let Some(num) = prefix.strip_suffix(['.', ')'])
                && !num.is_empty()
                && num.bytes().all(|b| b.is_ascii_digit())
            {
                lead += prefix;
                lead.push(' ');
                body = tail;
            }
            let rendered = if partial && i == lines.len() {
                inline(ui, &preview_inline(body))
            } else {
                inline(ui, body)
            };
            let body = rendered.as_str();
            if lead.is_empty()
                || lead.width() + clean(body).width() <= width
                || lead.width() >= width - 2
            {
                result.push(ui.paint(Dim, &lead) + body);
            } else {
                for (num, line) in crate::tui::wrap(body, width - lead.width())
                    .into_iter()
                    .enumerate()
                {
                    let prefix = if num == 0 {
                        ui.paint(Dim, &lead)
                    } else {
                        continuation(result.len(), 4 + lead.width());
                        " ".repeat(lead.width())
                    };
                    result.push(prefix + &line);
                }
            }
        }
        let first = !self.started;
        self.started |= !result.is_empty();
        result
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                ui.paint(
                    Rule,
                    if first && i == 0 {
                        " ├─ "
                    } else {
                        " │  "
                    },
                ) + &s
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}
// Keep only the unfinished line, table or diagram mutable. Committed rows belong to
// terminal scrollback and must never be repainted by a later delta.
#[derive(Default)]
pub(crate) struct Stream {
    filter: crate::style::Filter,
    blocks: Blocks,
    pending: String,
    draft: String,
}
impl Stream {
    pub fn push(&mut self, ui: Ui, delta: &str, finish: bool) -> String {
        self.push_with_size(ui, delta, finish, crate::style::size)
    }

    fn push_with_size(
        &mut self,
        ui: Ui,
        delta: &str,
        finish: bool,
        size: impl FnOnce() -> (usize, usize),
    ) -> String {
        let safe = self.filter.feed(delta);
        if !ui.live {
            return safe;
        }
        self.pending += &safe;
        // A single unterminated source line can exceed the layout budget too.
        // Defer repainting it until a newline or EOF instead of rescanning it
        // on each small delta. The complete source stays in pending.
        if !finish && mermaid::oversized(0, self.pending.len()) && !safe.contains('\n') {
            return String::new();
        }
        let (width, height) = size();
        let width = width.max(5);
        let mut end = self.pending.len();
        if !finish {
            end = self.pending.rfind('\n').map_or(0, |n| n + 1);
            // A single delta can close a code fence and start a table.
            let mut code = self.blocks.code.as_deref();
            let mut diagram = false;
            let mut bare = None;
            let (mut rows, mut bytes) = (0, 0);
            let mut stable = 0;
            let mut offset = 0;
            for line in self.pending[..end].split_inclusive('\n') {
                offset += line.len();
                let trimmed = line.trim();
                if diagram {
                    rows += 1;
                    bytes += line.trim_end_matches(['\r', '\n']).len();
                }
                if let Some(marker) = code {
                    if closes(trimmed, marker) {
                        code = None;
                        diagram = false;
                    }
                } else if let Some((marker, info)) = fence(trimmed) {
                    code = Some(marker);
                    bare = None;
                    diagram = mermaid::fence(info);
                    rows = 0;
                    bytes = 0;
                } else {
                    if let Some(header) = mermaid::header(trimmed) {
                        if bare.replace(header).is_some() {
                            stable = offset - line.len();
                        }
                        rows = 1;
                        bytes = trimmed.len();
                    } else if let Some(current) = &mut bare
                        && !current.row(trimmed)
                    {
                        bare = None;
                    }
                    diagram = bare.is_some();
                    if !diagram && line.contains('|') {
                        continue;
                    }
                }
                // Once layout is impossible, commit complete source lines even
                // before the closing fence; Blocks retains the code state.
                if !diagram || mermaid::oversized(rows, bytes) {
                    stable = offset;
                }
            }
            end = stable;
        }
        let mut out = String::new();
        if end > 0 {
            let committed = self
                .blocks
                .paint(ui, &self.pending[..end], width, false, |_, _| {});
            self.pending.drain(..end);
            if !committed.is_empty() {
                out += &self.repaint(&committed);
                if !finish {
                    out.push('\n');
                }
                self.draft.clear();
            }
        }
        if finish || self.pending.is_empty() {
            out += &self.repaint("");
            self.draft.clear();
            return out;
        }
        // Do not advance the syntax highlighter until the line is complete.
        let mut draft = Blocks {
            started: self.blocks.started,
            gap: self.blocks.gap,
            code: self.blocks.code.clone(),
            ..Default::default()
        };
        let display = draft.paint(ui, &self.pending, width, true, |_, _| {});
        // Only address rows that still fit on screen. Flush the full block once
        // it is stable, even for tables taller than the terminal.
        let rows = display
            .lines()
            .flat_map(|line| chunks(line, width))
            .take(height.max(1))
            .collect::<Vec<_>>()
            .join("\n");
        out += &self.repaint(&rows);
        self.draft = rows;
        out
    }
    fn repaint(&self, text: &str) -> String {
        if let Some(rest) = text.strip_prefix(&self.draft) {
            return rest.to_owned();
        }
        let mut before = self.draft.as_str();
        let mut after = text;
        while let (Some((a, old)), Some((b, new))) =
            (before.split_once('\n'), after.split_once('\n'))
        {
            if a != b {
                break;
            }
            before = old;
            after = new;
        }
        let mut out = "\r\x1b[2K\x1b[A".repeat(before.matches('\n').count());
        out += "\r\x1b[2K";
        out += after;
        out
    }
}

pub fn blocks(s: &str) -> Vec<(&str, String)> {
    let mut language = "";
    let mut marker = "";
    let mut out = vec![];
    let mut body = vec![];
    for line in s.lines() {
        let t = line.trim();
        if marker.is_empty() {
            if let Some((m, info)) = fence(t) {
                language = info.split_whitespace().next().unwrap_or("text");
                marker = m;
            }
        } else if closes(t, marker) {
            out.push((language, body.join("\n")));
            body.clear();
            marker = "";
        } else {
            body.push(line);
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oversized_mermaid_stream_releases_complete_lines_before_close() {
        let mut ui = Ui::new(Default::default());
        ui.live = true;
        for row in [
            "A --> B\n".to_string(),
            format!("A[{}] --> B\n", "x".repeat(100)),
        ] {
            let mut stream = Stream::default();
            stream.push(ui, "```mermaid\nflowchart TD\n", false);
            for i in 0..400 {
                for piece in row.as_bytes().chunks(5) {
                    stream.push(ui, std::str::from_utf8(piece).unwrap(), false);
                }
                if i >= 128 || i * row.len() > 8500 {
                    assert!(stream.pending.is_empty());
                }
            }
            assert!(stream.blocks.code.is_some());
            assert!(clean(&stream.push(ui, "```\nend", true)).contains("end"));
        }
    }
    #[test]
    fn oversized_mermaid_line_defers_repaint_until_eof_without_losing_text() {
        let mut ui = Ui::new(Default::default());
        ui.live = true;
        let mut stream = Stream::default();
        stream.push(ui, "```mermaid\nflowchart TD\n", false);
        for _ in 0..1000 {
            assert!(
                stream.push(ui, "xxxxxxxxxx", false).is_empty() || stream.pending.len() <= 8192
            );
        }
        let final_text = clean(&stream.push(ui, "\n```\nend", true));
        assert!(final_text.contains("end") && final_text.matches('x').count() >= 9000);
        assert!(stream.pending.is_empty());
    }
    #[test]
    fn mermaid_flowchart_renders_with_or_without_a_fence() {
        let ui = Ui::new(Default::default());
        let source = "flowchart TD
    A[读取完整 PRD] --> B[读取上一次源码快照]
    B --> C[将源码交给 Agent]
    C --> D[Agent 返回代码修改内容]
    D --> E[工作台应用修改并校验]
    E --> F[保存 SQLite 源码快照]
    E --> G[保存本地历史文件]
    F --> H{Agent 判断完成？}
    H -->|否| C
    H -->|是| I[保存最终开发草稿]
    I --> J[AI 团队检查与制定计划]
    I --> K[用户主动触发编译验收]
    K --> L[创建或更新 Git 工程]
    L --> M[验收通过后更新 main]";
        let fenced = format!("```mermaid\n{source}\n```");
        let diagram = clean(&render(ui, &fenced, 79));
        assert!(
            diagram.contains("╭─────────▾────────╮")
                && diagram.contains("│ Agent 判断完成？ ├──")
                && diagram.contains("╰─────────┬────────╯")
                && diagram.contains("┬─┬"),
            "{diagram}"
        );
        let mut live = ui;
        live.live = true;
        let styled = render(live, source, 79);
        assert!(styled.contains(&live.paint(Accent, "▾")));
        assert!(styled.contains(&live.paint(Dim, "╰─────────┬────────╯")));
        assert_eq!(clean(&styled), diagram);
        assert!(
            diagram.contains('▾') && diagram.contains('◂') && !diagram.contains("-->"),
            "{diagram}"
        );
        for label in [
            "读取完整 PRD",
            "Agent 判断完成？",
            "否",
            "是",
            "验收通过后更新 main",
        ] {
            assert!(diagram.contains(label), "{diagram}");
        }
        assert!(diagram.lines().all(|s| s.width() <= 79), "{diagram}");
        assert_eq!(clean(&render(ui, source, 79)), diagram);
        assert_eq!(blocks(&fenced), [("mermaid", source.into())]);
    }

    #[test]
    fn mermaid_long_workflow_keeps_branches_next_to_their_source() {
        let ui = Ui::new(Default::default());
        let source = "flowchart TD
    A[用户设定目标] --> B[分析项目并制定计划]
    B --> C[选择下一项任务]
    C --> D[启动 Agent 会话]
    D --> E[调用工具、修改代码、运行测试]
    E --> F{本轮 Agent 结束？}
    F -->|否| E
    F -->|是| G[独立验证执行结果]
    G --> H[保存进度和工作记录]
    H --> I{整体目标是否达成？}
    I -->|是| J[最终审查和验收]
    I -->|否| K[调整计划]
    J -->|通过| L[完成任务]
    J -->|发现遗漏| K
    K --> M{是否需要用户介入？}
    M -->|否| C
    M -->|是| N[暂停并等待用户]
    N --> C";
        let fenced = format!("```mermaid\n{source}\n```");
        let mut live = ui;
        live.live = true;
        let diagram = clean(&render(live, source, 79));
        let narrow = clean(&render(live, source, 44));
        assert!(narrow.contains(|c| ('⠁'..='⣿').contains(&c)), "{narrow}");
        assert!(narrow.lines().all(|s| s.width() <= 44));
        assert!(narrow.contains("发现遗漏") && narrow.contains("修改代码、运行测试"));
        assert_eq!(narrow, clean(&render(ui, &fenced, 44)));
        assert!(diagram.contains(|c| ('⠁'..='⣿').contains(&c)), "{diagram}");
        assert_eq!(diagram, clean(&render(ui, &fenced, 79)));
        assert_eq!(diagram.matches(" 否 ").count(), 3);
        assert_eq!(diagram.matches("▾ 是").count(), 3);
        assert!(diagram.contains("发现遗漏") && diagram.contains("通过"));
        assert_eq!(diagram.matches('▾').count(), 12);
        assert_eq!(diagram.matches(['◂', '▸']).count(), 3);
        for (title, arrow) in [
            ("选择下一项任务", '▸'),
            ("调用工具", '◂'),
            ("调整计划", '◂'),
        ] {
            assert!(
                diagram
                    .lines()
                    .any(|row| row.contains(title) && row.contains(arrow))
            );
        }
        assert!(diagram.lines().all(|s| s.width() <= 79));
        for columns in [41, 40] {
            let styled = render(live, source, columns);
            let out = clean(&styled);
            assert_eq!(out, clean(&render(ui, &fenced, columns)));
            assert!(out.lines().count() <= 34 && !out.contains("-->"), "{out}");
            assert!(out.lines().all(|s| s.width() <= columns), "{out}");
            assert!(styled.contains(&live.paint(Bold, "本轮 Agent 结束？")));
            assert!(styled.contains(&live.paint(Accent, "↶ 05")));
            for label in [
                "05  ●  调用工具、修改代码、运行测试",
                "06  ◇  本轮 Agent 结束？",
                "├─ 否 ──↶ 05",
                "├─ 否 ──▸ 12  调整计划",
                "├─ 发现遗漏 ──▸ 12",
                "▾  通过",
                "11  ◉  完成任务",
                "12  ●  调整计划",
                "╰─↶ 03",
            ] {
                assert!(out.contains(label), "{out}");
            }
            assert_eq!(out.matches("↶ 03").count(), 2);
            assert_eq!(out.matches("▾  是").count(), 3);
        }
        check_splits_at(
            live,
            source,
            "I -->|否|",
            (44, 12),
            source.match_indices('\n').map(|(i, _)| i + 1),
        );
    }

    #[test]
    fn mermaid_braille_diamond_preserves_text_and_branch_labels() {
        let ui = Ui::new(Default::default());
        let source =
            "flowchart TB\nA[执行任务] --> B{Agent 完成？}\nB -->|否| A\nB -->|是| C[保存结果]";
        let out = clean(&render(ui, source, 48));
        assert!(out.contains(|c| ('⠁'..='⣿').contains(&c)), "{out}");
        assert!(out.contains("Agent 完成？") && out.contains("否") && out.contains("是"));
        assert!(out.contains('◂') && out.contains("保存结果"));
        assert!(out.lines().all(|s| s.width() <= 48));
    }

    #[test]
    fn mermaid_bare_flow_stops_before_surrounding_text() {
        let ui = Ui::new(Default::default());
        let flow = "flowchart TB\nsubgraph S\nA --> B\nend";
        let diagram = clean(&render(ui, flow, 80));
        assert!(diagram.contains('▾'));
        for text in [
            "class Foo:\n    pass",
            "end",
            "run() returns **true**",
            "普通段落",
            "This step --> the next one",
        ] {
            let out = clean(&render(ui, &format!("{flow}\n\n{text}"), 80));
            let tail = clean(&render(ui, text, 80)).replacen(" ├─ ", " │  ", 1);
            assert_eq!(out, format!("{diagram}\n │  \n{tail}"), "{text}");
        }
        let out = clean(&render(ui, &format!("{flow}\nend\n**done**"), 80));
        assert!(out.ends_with(" │  end\n │  done"), "{out}");
    }

    #[test]
    fn mermaid_bare_sequence_keeps_later_messages() {
        let ui = Ui::new(Default::default());
        for body in [
            "Note right of B: Validate request",
            "alt ok\nB->>A: yes\nelse error\nB->>A: no\nend",
            "loop retry\nB->>B: wait\nend",
            "activate B\nB->>B: work\ndeactivate B",
            "B->>A",
            "B -->> A: received",
            "\n%% internal message\nB->>A: ok",
            "api-gateway->>A: update",
            "par read\nA->>B: read\nand write\nA->>B: write\nend",
        ] {
            let source = format!("sequenceDiagram\nA->>B: Request\n{body}\nB-->>A: Response");
            let out = clean(&render(ui, &source, 120));
            let fenced = clean(&render(ui, &format!("```mermaid\n{source}\n```"), 120));
            assert!(
                fenced.contains("Response") && !fenced.contains("sequenceDiagram"),
                "{fenced}"
            );
            assert_eq!(out, fenced, "{body}");
        }
        let unsupported = "sequenceDiagram\nA->>B: Request\ncreate participant C\nB->>C: Response";
        let raw = clean(&render(ui, &format!("```text\n{unsupported}\n```"), 120));
        assert_eq!(clean(&render(ui, unsupported, 120)), raw);
    }

    const GROUPED_FLOW: &str = r#"flowchart TB
    subgraph Browser["浏览器 Browser"]
        UI["页面"] --> API["API Client"]
    end

    subgraph Backend["后端"]
        G["Gateway Service"]
        A["Search Service"]
        B["Report Service"]
        C["History Service"]
        D["Metrics Service"]
        E["Export Service"]
        F["Events Service"]
    end

    API --> G
    G --> A
    G --> B
    G --> C
    G --> D
    G --> E
    G --> F

    A --> DB[("PostgreSQL")]
    B --> DB"#;
    const LONG_SEQUENCE: &str = "sequenceDiagram
    participant P as 查询页面
    participant C as API Client
    participant G as Gateway

    P->>C: fetchSearchResults(query)
    C->>G: GET /api/search/results
    G->>G: 参数校验
    G-->>P: 更新页面状态";

    #[test]
    fn mermaid_compact_keeps_duplicate_nodes_distinct() {
        let ui = Ui::new(Default::default());
        let flow = GROUPED_FLOW
            .replace("Search Service", "Worker")
            .replace("Report Service", "Worker");
        let out = clean(&render(ui, &flow, 48));
        for id in ["A", "B"] {
            assert!(
                out.contains(&format!("Gateway Service ──▸ Worker ({id})")),
                "{out}"
            );
            assert!(
                out.contains(&format!("Worker ({id}) ──▸ PostgreSQL")),
                "{out}"
            );
        }
    }

    #[test]
    fn mermaid_compact_keeps_dashed_self_calls_distinct() {
        let ui = Ui::new(Default::default());
        let out = clean(&render(
            ui,
            &format!("{LONG_SEQUENCE}\n    G-->>G: 参数校验"),
            48,
        ));
        assert!(
            out.contains("↻─  参数校验") && out.contains("↻┄  参数校验"),
            "{out}"
        );
    }

    #[test]
    fn mermaid_grouped_flow_and_long_sequence() {
        let ui = Ui::new(Default::default());
        let (flow, sequence) = (GROUPED_FLOW, LONG_SEQUENCE);
        let bare = format!("{flow}\n\n{sequence}\n\n**结束**");
        let fenced = format!("```mermaid\n{flow}\n```\n\n```mermaid\n{sequence}\n```\n\n**结束**");
        for columns in [48, 80, 160] {
            let out = clean(&render(ui, &bare, columns));
            assert_eq!(out, clean(&render(ui, &fenced, columns)));
            assert!(out.lines().all(|s| s.width() <= columns));
            assert!(
                !out.contains("flowchart") && !out.contains("sequenceDiagram"),
                "{out}"
            );
            for label in [
                "浏览器 Browser",
                "后端",
                "PostgreSQL",
                "查询页面",
                "GET /api/search/results",
                "更新页面状态",
            ] {
                assert!(out.contains(label), "{out}");
            }
            if columns == 48 {
                assert_eq!(
                    out.matches(" ──▸ ").count(),
                    flow.matches("-->").count(),
                    "{out}"
                );
                assert!(out.contains("API Client ──▸ Gateway Service"));
                assert!(out.contains("├───▸   ┆   fetchSearchResults(query)"));
                assert!(out.contains("┆   ┆   ↻─  参数校验"));
                assert!(out.contains("◂┄┄┄┄┄┄┄┤   更新页面状态"));
            }
            assert!(out.ends_with(" │  结束"));
        }
        let raw = clean(&render(ui, &bare, 20));
        assert!(raw.contains("API --> G") && raw.contains("G-->>P: 更新页面状态"));
    }

    #[test]
    fn mermaid_nested_group_links() {
        let ui = Ui::new(Default::default());
        let source = r#"flowchart TB
    subgraph Frontend["前端"]
        Shell["Application Shell<br/>导航 / 工作区 / 用户中心"]
        Router["Router"]

        subgraph Modules["业务领域模块"]
            Search["搜索"]
            History["历史记录"]
        end

        subgraph Foundation["前端公共基础设施"]
            UI["Design System"]
            SDK["Typed API Client"]
        end

        Shell --> Router
        Router --> Modules
        Modules --> Foundation
    end

    subgraph Backend["服务端"]
        API["Search API"]
    end

    SDK --> API
    API --> DB[("PostgreSQL")]"#;
        let fenced = format!("```mermaid\n{source}\n```");
        for columns in [48, 80, 120, 160, 240] {
            let out = clean(&render(ui, source, columns));
            assert_eq!(out.matches("PostgreSQL").count(), 1, "{out}");
            assert_eq!(out, clean(&render(ui, &fenced, columns)));
            assert!(out.lines().all(|s| s.width() <= columns), "{out}");
            assert_eq!(
                out.matches("──▸").count(),
                source.matches("-->").count(),
                "{out}"
            );
            assert_eq!(out.matches("╰─").count(), 4);
            for label in [
                "Application Shell ──▸ Router",
                "│    导航 / 工作区 / 用户中心",
                "Router ──▸ 业务领域模块",
                "业务领域模块 ──▸ 前端公共基础设施",
                "│  ╭─ 业务领域模块",
                "│  │  搜索",
                "│  │  历史记录",
                "│  ╭─ 前端公共基础设施",
                "│  │  Typed API Client ──▸ Search API",
                "│  Search API ──▸ PostgreSQL",
            ] {
                assert!(out.contains(label), "{out}");
            }
        }
        assert!(clean(&render(ui, source, 20)).contains("Modules --> Foundation"));
        let mut live = ui;
        live.live = true;
        check_splits_at(
            live,
            source,
            "Modules --> Foundation",
            (80, 12),
            source.match_indices("\n\n").map(|(i, _)| i + 2),
        );
    }

    #[test]
    fn mermaid_nested_group_without_group_links() {
        let ui = Ui::new(Default::default());
        let source = GROUPED_FLOW.replace(
            "G[\"Gateway Service\"]",
            "subgraph Inner\nG[\"Gateway Service\"]\nend",
        );
        let narrow = clean(&render(ui, &source, 48));
        assert!(
            narrow.contains("│  ╭─ Inner")
                && narrow.contains("│  │  Gateway Service ──▸ Search Service"),
            "{narrow}"
        );
        assert_eq!(narrow.matches("──▸").count(), source.matches("-->").count());
        let wide = clean(&render(ui, &source, 240));
        assert!(wide.contains('▾') && wide.contains("Inner"), "{wide}");
    }

    #[test]
    fn mermaid_compact_rejects_features_it_cannot_draw() {
        let ui = Ui::new(Default::default());
        for source in [
            GROUPED_FLOW.replace("G --> A", "G -.-> A"),
            GROUPED_FLOW.replace("G --> A", "G <--> A"),
            format!("{LONG_SEQUENCE}\nNote over G: Done"),
            format!("{LONG_SEQUENCE}\nactivate G\nG->>G: work\ndeactivate G"),
            format!("{LONG_SEQUENCE}\nloop retry\nG->>G: work\nend"),
            LONG_SEQUENCE.replace(
                "participant C as API Client",
                "box Client\nparticipant C as API Client\nend",
            ),
            LONG_SEQUENCE.replace("sequenceDiagram", "sequenceDiagram\nautonumber"),
            format!("{LONG_SEQUENCE}\nG->P: data"),
            format!("{LONG_SEQUENCE}\nG-->P: data"),
        ] {
            let fenced = format!("```mermaid\n{source}\n```");
            let raw = format!("```text\n{source}\n```");
            assert_ne!(
                clean(&render(ui, &fenced, 240)),
                clean(&render(ui, &raw, 240)),
                "{source}"
            );
            let expected = clean(&render(ui, &raw, 48));
            assert_eq!(clean(&render(ui, &fenced, 48)), expected, "{source}");
            assert_eq!(clean(&render(ui, &source, 48)), expected, "{source}");
        }
    }

    #[test]
    fn mermaid_branches_stay_outside_class_boxes() {
        let ui = Ui::new(Default::default());
        let draw = |body: &str| {
            clean(&render(
                ui,
                &format!("```mermaid\nclassDiagram\n{body}\n```"),
                79,
            ))
        };
        let animals = draw(
            "Animal <|-- Dog\nAnimal <|-- Cat\nAnimal <|-- Bird\nclass Animal {\n+String name\n}\nclass Dog {\n+bark()\n}\nclass Cat {\n+meow()\n}\nclass Bird {\n+fly()\n}",
        );
        assert!(
            animals.contains('△')
                && animals
                    .lines()
                    .any(|s| s.contains('┌') && s.contains('┐') && s.contains(['┴', '┼']))
                && !animals.contains("┼───┤"),
            "{animals}"
        );
        let app = draw(
            "Workbench *-- Agent\nWorkbench *-- Database\nAgent --> SourceCode\nDatabase --> Snapshot\nclass Agent {\n+run()\n}",
        );
        assert!(
            app.contains('◆')
                && app.lines().any(|s| s.matches('▾').count() == 2)
                && !app.contains('▴'),
            "{app}"
        );
        assert_eq!(draw("Dog --|> Animal"), draw("Animal <|-- Dog"));
        let cycle = draw("A --> B\nB --> A");
        assert!(cycle.contains("A --> B") && cycle.contains("B --> A"));
    }

    #[test]
    fn mermaid_pie_shows_horizontal_percentage_bars() {
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        let source = "```mermaid\npie title 项目代码占比\n\"Rust\" : 65\n\"TypeScript\" : 20\n\"Python\" : 10\n\"Shell\" : 5\n```";
        let styled = render(ui, source, 125);
        let text = clean(&styled);
        for (name, value) in [
            ("Rust", "65.0%"),
            ("TypeScript", "20.0%"),
            ("Python", "10.0%"),
            ("Shell", "5.0%"),
        ] {
            assert!(
                text.lines()
                    .any(|s| s.contains(name) && s.contains("█░") && s.contains(value)),
                "{text}"
            );
        }
        assert!(text.contains("项目代码占比"));
        assert_eq!(styled, preview(ui, source, 125));
        for columns in [44, 79, 125] {
            let text = clean(&render(ui, source, columns));
            assert!(
                text.lines().all(|line| line.width() <= columns) && text.contains("65.0%"),
                "{text}"
            );
        }
    }

    #[test]
    fn mermaid_other_fenced_diagrams() {
        let ui = Ui::new(Default::default());
        for (source, label) in [
            ("flowchart TD\nA([开始]) --> B([结束])", "│  开始  │"),
            (
                "flowchart TD\nA[用户登录] --> B{账号是否存在？}\nB -->|否| C[注册账号]\nB -->|是| D[验证密码]\nC --> D\nD --> E{密码正确？}\nE -->|否| F[提示错误]\nF --> D\nE -->|是| G[进入工作台]",
                "▾ 否",
            ),
            (
                "sequenceDiagram\nparticipant U as 用户\nparticipant W as 工作台\nparticipant A as Agent\nparticipant D as 数据库\nU->>W: 提交开发需求\nW->>D: 读取源码快照\nW->>A: 发送开发任务",
                "提交开发需求",
            ),
            (
                "stateDiagram-v2\n[*] --> Idle\nIdle --> Running : 开始任务\nRunning --> Reviewing : 生成完成\nReviewing --> Running : 需要修改\nReviewing --> Completed : 验收通过\nRunning --> Failed : 执行异常\nFailed --> Running : 重试\nCompleted --> [*]",
                "需要修改",
            ),
            (
                "erDiagram\nUSER ||--o{ PROJECT : owns\nPROJECT ||--o{ TASK : contains\nTASK ||--o{ SNAPSHOT : generates\nTASK {\nint project_id FK\n}",
                "project_id",
            ),
            (
                "mindmap\n  root((Novi))\n    模型管理\n      OpenAI\n    工具系统",
                "模型管理",
            ),
            (
                "pie title 项目代码占比\n\"Rust\" : 65\n\"TypeScript\" : 35",
                "65.0%",
            ),
        ] {
            let out = clean(&render(ui, &format!("```mermaid\n{source}\n```"), 79));
            assert!(
                !out.contains(source.lines().next().unwrap()) && out.contains(label),
                "{out}"
            );
            assert!(out.lines().all(|line| line.width() <= 79), "{out}");
        }
    }

    #[test]
    fn mermaid_keeps_surrounding_markdown_and_falls_back_to_source() {
        let ui = Ui::new(Default::default());
        let source = "classDiagram\n  Agent <|-- Bot";
        let fenced = format!("~~~~mermaid\n{source}\n~~~~");
        let diagram = clean(&render(ui, &fenced, 80));
        assert!(diagram.contains('△') && diagram.contains("Agent") && diagram.contains("Bot"));
        assert_eq!(clean(&preview(ui, &fenced, 80)), diagram);
        let reply = format!("{source}\n**说明**\n```text\n{source}\n```");
        let displayed = clean(&render(ui, &reply, 80));
        assert!(
            displayed.starts_with(&diagram) && displayed.contains(" │  说明\n"),
            "{displayed}"
        );
        assert_eq!(displayed.matches("Agent <|-- Bot").count(), 1);
        assert!(clean(&render(ui, &fenced, 9)).contains("Agent <|-- Bot"));
        let partial = "flowchart TD\nA[**开始**] --> B\nC";
        assert!(clean(&preview(ui, partial, 80)).contains("A[**开始**] --> B"));
        for raw in [
            "```mermaid\nflowchart TD\nA --> B",
            "```mermaid\nflowchart TD\nA -->\n```",
            "```mermaid\nnot a diagram\nA --> B\n```",
        ] {
            assert!(clean(&render(ui, raw, 80)).contains("A -->"));
        }
    }

    #[test]
    fn syntax_budget_preserves_text_and_resets_at_the_next_fence() {
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        let dense = "0,".repeat(3000);
        let input = format!("```json\n[{dense}0]\ntrue\n```\n```json\nfalse\n```");
        let output = render(ui, &input, 80);
        assert!(output.contains(&ui.paint(Code, &format!("[{dense}0]"))));
        assert!(output.contains(&ui.paint(Code, "true")));
        assert!(!output.contains(&ui.paint(Code, "false")));
        assert!(clean(&output).ends_with("false"));
    }
    #[test]
    fn split_stream_finishes_like_a_single_render() {
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        let source = "## 进度\n\n> - [x] **检查** *ok* ~~old~~ `v`\n\n```rs\nfn f() {}\n```\n| name | value |\n| :- | -: |\n| 一 | 2 |\n\n[link](https://example.org)";
        check_splits(ui, source, "| :-");
        check_splits(
            ui,
            "图\n```mermaid\nflowchart TD\nA -->|是| B\n```\n\ngraph LR\nX --> Y\n\n**结束**",
            "|是",
        );
        check_splits(
            ui,
            "flowchart TB\nsubgraph Group\nA --> B\nend\n\nB --> C\n\nsequenceDiagram\nparticipant U as 用户\n\nU->>A: 发送\nNote over A: 校验\nA-->>U: 返回\n\n**结束**",
            "B --> C",
        );
    }

    #[test]
    fn mermaid_compact_stream_matches_final_layout() {
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        let source = format!("{GROUPED_FLOW}\n\n{LONG_SEQUENCE}\n\n**结束**");
        let expected = clean(&render(ui, &source, 48));
        assert!(expected.contains("API Client ──▸ Gateway Service") && expected.contains("↻─"));
        let splits = source
            .match_indices("\n\n")
            .flat_map(|(i, _)| [i, i + 1, i + 2]);
        check_splits_at(ui, &source, "sequenceDiagram", (48, 12), splits);
    }

    fn check_splits(ui: Ui, source: &str, marker: &str) {
        check_splits_at(
            ui,
            source,
            marker,
            crate::style::size(),
            source.char_indices().map(|(i, _)| i),
        );
    }

    fn check_splits_at(
        ui: Ui,
        source: &str,
        marker: &str,
        size: (usize, usize),
        splits: impl Iterator<Item = usize>,
    ) {
        let expected = render(ui, source, size.0.max(5));
        for i in splits {
            let mut stream = Stream::default();
            let split = source.find(marker).unwrap().max(i);
            let mut raw = String::new();
            for delta in [&source[..i], &source[i..split], &source[split..]] {
                raw += &stream.push_with_size(ui, delta, false, || size);
            }
            raw += &stream.push_with_size(ui, "", true, || size);
            let mut rows = vec![String::new()];
            for (index, update) in raw.split("\r\x1b[2K").enumerate() {
                if index > 0 {
                    rows.last_mut().unwrap().clear();
                }
                if update == "\x1b[A" {
                    rows.pop();
                    continue;
                }
                let mut lines = update.split('\n');
                *rows.last_mut().unwrap() += lines.next().unwrap();
                rows.extend(lines.map(str::to_owned));
            }
            let visible = rows.join("\n");
            assert_eq!(visible, expected, "split at {i}");
        }
    }

    #[test]
    fn open_styles_only_affect_live_text() {
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        for (input, style, body) in [
            ("**重点", "1", "重点"),
            ("**重点*", "1", "重点"),
            ("***重点***", "3;1", "重点"),
            ("*斜体", "3", "斜体"),
            ("~~删除", "9", "删除"),
            ("**重点：**说明", "1", "重点："),
        ] {
            let live = preview(ui, input, 80);
            assert!(
                live.contains(&format!("\x1b[{style}m{body}\x1b[0m")),
                "{live:?}"
            );
        }
        assert!(preview(ui, "看 `a*b", 80).contains(&ui.paint(Code, "a*b")));
        for input in [
            "a_b_c",
            "`*a*`",
            "\\*literal",
            "```txt\n**text",
            "**a *b***",
            "`a` 和 `b`",
        ] {
            assert_eq!(preview(ui, input, 80), render(ui, input, 80), "{input}");
        }
        assert!(clean(&render(ui, "**unfinished", 80)).ends_with("**unfinished"));
    }

    #[test]
    fn partial_rows_and_compact_tables_keep_their_columns() {
        let ui = Ui::new(Default::default());
        let source = "| 名称 | 值 |\n| :- | -: |\n| 甲 | `a|b` |\n| 乙 |\n| 丙";
        let text = clean(&render(ui, source, 40));
        assert!(text.contains('┌') && text.contains('┘'), "{text}");
        for row in ["甲", "乙", "丙"] {
            let line = text.lines().find(|s| s.contains(row)).unwrap();
            assert_eq!(line.width(), text.lines().next().unwrap().width(), "{text}");
        }
        assert!(text.contains("a|b"));
    }

    #[test]
    fn ordered_lists_and_spaced_rules_keep_their_markers() {
        let ui = Ui::new(Default::default());
        let display = clean(&render(ui, "1) **第一步**\n   - [x] 通过\n\n* * *", 40));
        assert!(display.contains("1) 第一步"), "{display}");
        assert!(
            display.contains("☑ 通过") && display.contains("────"),
            "{display}"
        );
    }

    #[test]
    fn long_fences_preserve_nested_fences() {
        assert_eq!(
            blocks("````md\n```rust\nfoo\n```\n````"),
            [("md", "```rust\nfoo\n```".into())]
        );
        assert!(
            clean(&render(
                Ui::new(crate::style::Theme::Dark),
                "> > - [x] nested",
                60
            ))
            .contains("▌ ▌ ☑ nested")
        );
    }
    #[test]
    fn paragraph_spacing_is_uniform_but_code_keeps_empty_lines() {
        let ui = Ui::new(Default::default());
        let text = "\n\nfirst\n  \n\n\nsecond\n```\na\n\n\nb\n```\n\n\n";
        assert_eq!(
            clean(&render(ui, text, 80)),
            " ├─ first\n │  \n │  second\n │  a\n │  \n │  \n │  b"
        );
    }
    #[test]
    fn nested_inline_and_safe_links() {
        let mut ui = Ui::new(Default::default());
        ui.live = true;
        let s = inline(
            ui,
            r"**bold *em*** ~~gone~~ \* [link](https://example.org) [bad](file:///tmp/a)",
        );
        assert!(s.contains("\x1b[1;3m") && s.contains("\x1b[9m"));
        assert!(s.contains("\x1b]8;;https://example.org") && !s.contains("\x1b]8;;file:"));
        assert!(clean(&s).starts_with("bold em gone * link"));
        assert!(!inline(ui, "&#27;]52;c;secret&#7;").contains('\x1b'));
    }
    #[test]
    fn inline_table_cells() {
        let mut ui = Ui::new(Default::default());
        ui.live = true;
        let source = "| who | value |\n| --- | ---: |\n| **完成** | `x` |\n| [doc](https://example.org) | ~~gone~~ |";
        for w in [28, 80] {
            let out = render(ui, source, w);
            assert!(out.contains("\x1b]8;;https://example.org") && out.contains("\x1b[9m"));
            assert!(!clean(&out).contains("**") && !clean(&out).contains("`x`"));
            assert!(clean(&out).lines().all(|line| line.width() <= w), "{out}");
        }
    }
    #[test]
    fn terminal_table_rules_and_fences_do_not_change_code() {
        let ui = Ui::new(Default::default());
        let md =
            "| a | b |\n| --- | ---: |\n| hello | 2 |\n| hi | 10 |\n\n```rust\nlet x = 1;\n```";
        let out = clean(&render(ui, md, 80));
        assert_eq!(out.matches('├').count(), 3);
        assert!(
            out.contains("│   a   │  b │") && out.contains("│ hello │  2 │"),
            "{out}"
        );
        assert!(!out.contains("── rust") && out.contains("let x = 1;"));
        assert_eq!(blocks(md), [("rust", "let x = 1;".into())]);
    }
    #[test]
    fn table_and_code() {
        let ui = Ui::new(Default::default());
        let s = "| 名称 | 值 |\n| --- | --- |\n|文件|多行换行的内容|\n\n```rust\nfn f() {}\n```\n> [label](url)";
        let out = clean(&render(ui, s, 22));
        assert!(out.contains('┌') && out.contains('┘') && out.contains("▌ label ‹url›"));
        assert!(out.lines().all(|s| s.width() <= 22), "{out}");
        assert_eq!(blocks(s), [("rust", "fn f() {}".into())]);
        assert_eq!(chunks("你好，今天", 4), ["你", "好，", "今天"]);
    }
}
