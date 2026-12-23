//! Full-screen rendering after the reply is complete. During streaming the
//! incremental renderer paints a temporary preview without waiting for tables.
use crate::style::{Tone::*, Ui, clean};
use unicode_width::UnicodeWidthStr;

fn cells(s: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut code = false;
    let mut escape = false;
    for c in s.trim().trim_matches('|').chars() {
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
    cells.into_iter().map(|s| s.trim().to_owned()).collect()
}
fn delimiter(line: &str, n: usize) -> bool {
    let cells = cells(line);
    n > 1
        && cells.len() == n
        && cells.iter().all(|c| {
            let c = c.trim_matches(':');
            c.len() >= 3 && c.bytes().all(|b| b == b'-')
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
use syntect::{easy::HighlightLines, highlighting::ThemeSet, parsing::SyntaxSet};
static SYNTAX: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_nonewlines);
static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);
pub(crate) fn highlighter(ui: Ui, lang: &str) -> Option<HighlightLines<'static>> {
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
    Some(HighlightLines::new(syntax, theme))
}
pub(crate) fn highlight(
    ui: Ui,
    parser: &mut Option<HighlightLines<'static>>,
    line: &str,
) -> String {
    // Bound work on generated/minified lines. Parser state normally spans the entire fence.
    if line.len() <= 8192
        && let Some(parser) = parser
        && let Ok(spans) = parser.highlight_line(line, &SYNTAX)
    {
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
fn inline(ui: Ui, s: &str) -> String {
    let mut out = String::new();
    let mut styles = Vec::new();
    let mut link = None;
    for event in parser(s) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Strong => styles.push("1"),
                Tag::Emphasis => styles.push("3"),
                Tag::Strikethrough => styles.push("9"),
                Tag::Heading { .. } => styles.push(crate::style::sgr(Accent, ui.light())),
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                    let url = clean(&dest_url);
                    if ui.live && web_url(&url) {
                        out += &format!("\x1b]8;;{url}\x1b\\");
                    }
                    link = Some(url);
                }
                _ => {}
            },
            Event::End(
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Heading(_),
            ) => {
                styles.pop();
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if let Some(url) = link.take() {
                    if ui.live && web_url(&url) {
                        out += "\x1b]8;;\x1b\\";
                    }
                    out += &ui.paint(Dim, &format!(" ‹{url}›"));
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
pub fn render(ui: Ui, reply: &str, columns: usize) -> String {
    layout(ui, reply, columns, |_, _| {})
}
// A list or quote can wrap before the terminal does. Mark continuation padding
// separately so copied text never has to guess whether an indent was authored.
pub(crate) fn layout(
    ui: Ui,
    reply: &str,
    columns: usize,
    mut continuation: impl FnMut(usize, usize),
) -> String {
    let width = columns.saturating_sub(4).max(4);
    let text = clean(reply).replace('\t', "    ");
    let lines: Vec<_> = text.lines().collect();
    let mut result = vec![];
    let mut code = None;
    let mut parser = None;
    let mut paragraph_gap = false;
    let mut i = 0;
    while i < lines.len() {
        let s = lines[i];
        i += 1;
        let trimmed = s.trim_start();
        if let Some(marker) = code {
            if closes(trimmed, marker) {
                code = None;
            } else {
                result.push(highlight(ui, &mut parser, s));
            }
            continue;
        }
        // Only materialize a paragraph gap when another block follows it.
        if trimmed.is_empty() {
            paragraph_gap = !result.is_empty();
            continue;
        }
        if paragraph_gap {
            result.push(String::new());
            paragraph_gap = false;
        }
        if let Some((marker, info)) = fence(trimmed) {
            let lang = info.split_whitespace().next().unwrap_or_default();
            code = Some(marker);
            parser = highlighter(ui, lang);
            continue;
        }
        if s.contains('|') && i < lines.len() {
            let header = cells(s);
            let n = header.len();
            if n * 5 < width && delimiter(lines[i], n) {
                i += 1;
                let align = cells(lines[i - 1]);
                let mut rows = vec![header];
                while i < lines.len() && lines[i].contains('|') {
                    let row = cells(lines[i]);
                    if row.len() != n {
                        break;
                    }
                    rows.push(row);
                    i += 1;
                }
                result.extend(table(ui, &rows, &align, width));
                continue;
            }
        }
        if trimmed.len() >= 3
            && ['-', '*', '_']
                .iter()
                .any(|&c| trimmed.chars().all(|ch| ch == c))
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
        } else if let Some((num, tail)) = body.split_once(". ")
            && !num.is_empty()
            && num.bytes().all(|b| b.is_ascii_digit())
        {
            lead += &format!("{num}. ");
            body = tail;
        }
        let rendered = inline(ui, body);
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
    result
        .into_iter()
        .enumerate()
        .map(|(i, s)| ui.paint(Rule, if i == 0 { " ├─ " } else { " │  " }) + &s)
        .collect::<Vec<_>>()
        .join("\n")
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
