//! Full-screen rendering after the reply is complete. During streaming the
//! incremental renderer paints a temporary preview without waiting for tables.
use crate::{
    style::{Tone::*, Ui, clean},
    ui::Markdown,
};
use unicode_segmentation::UnicodeSegmentation;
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
fn table(ui: Ui, rows: &[Vec<String>], width: usize) -> Vec<String> {
    let n = rows[0].len();
    let budget = width.saturating_sub(3 * n + 1);
    let mut widths = vec![2; n];
    for row in rows {
        for (w, c) in widths.iter_mut().zip(row) {
            *w = (*w).max(c.width());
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
            for (p, &w) in parts.iter().zip(&widths) {
                let cell = p.get(k).map_or("", String::as_str);
                line.push(' ');
                line += &if i == 0 {
                    ui.paint(Bold, cell)
                } else {
                    cell.into()
                };
                line += &" ".repeat(w.saturating_sub(cell.width()) + 1);
                line += &ui.paint(Rule, "│");
            }
            out.push(line);
        }
        if i == 0 {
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
    let mut rows = vec![];
    let mut current = String::new();
    let mut col = 0;
    for g in s.graphemes(true) {
        if col + g.width() > width && !current.is_empty() {
            let mut next = String::new();
            if let Some((i, prev)) = current.grapheme_indices(true).next_back()
                && i > 0
                && avoid_break(prev, g)
                && prev.width() + g.width() <= width
            {
                next = current.split_off(i);
            }
            rows.push(current);
            current = next;
            col = current.width();
        }
        current += g;
        col += g.width();
    }
    rows.push(current);
    rows
}
fn highlight(ui: Ui, lang: &str, line: &str) -> String {
    let words = match lang {
        "rust" | "rs" => {
            "fn pub use let mut enum struct impl trait type self async await move & return if else match for in while loop true false mod const"
        }
        "py" | "python" => {
            "def class from import as return if elif else for in while with try except raise pass async await True False None"
        }
        "js" | "jsx" | "tsx" | "ts" | "javascript" | "typescript" => {
            "function class interface export import from const let var async await return if else for of in new true false null"
        }
        "sh" | "bash" | "zsh" => {
            "if then else fi for do done in case esac echo export local function"
        }
        "json" => "true false null",
        "go" | "c" | "cpp" | "java" => {
            "package import func var type static void int public private class struct return if else for while true false"
        }
        _ => return ui.paint(Code, line),
    };
    let mut s = line;
    let mut out = String::new();
    while let Some(c) = s.chars().next() {
        if s.starts_with("//")
            || c == '#' && matches!(lang, "py" | "python" | "sh" | "bash" | "zsh")
        {
            out += &ui.paint(Dim, s);
            break;
        }
        let (tone, n) = if matches!(c, '"' | '\'' | '`') {
            let mut esc = false;
            let mut end = s.len();
            for (i, ch) in s.char_indices().skip(1) {
                if ch == c && !esc {
                    end = i + 1;
                    break;
                }
                esc = ch == '\\' && !esc;
            }
            (Success, end)
        } else if c.is_alphanumeric() || c == '_' {
            let end = s
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(s.len());
            (
                if words.split_whitespace().any(|w| w == &s[..end]) {
                    Accent
                } else if c.is_ascii_digit() {
                    Warn
                } else {
                    Code
                },
                end,
            )
        } else {
            (Code, c.len_utf8())
        };
        out += &ui.paint(tone, &s[..n]);
        s = &s[n..];
    }
    out
}
fn links(s: &str) -> String {
    let mut rest = s;
    let mut out = String::new();
    while let Some((prefix, after)) = rest.split_once('[') {
        let Some((label, tail)) = after.split_once("](") else {
            break;
        };
        let Some((url, tail)) = tail.split_once(')') else {
            break;
        };
        out += prefix;
        out += &format!("{label} ‹{url}›");
        rest = tail;
    }
    out + rest
}
pub fn render(ui: Ui, reply: &str, columns: usize) -> String {
    let width = columns.saturating_sub(4).max(4);
    let text = clean(reply).replace('\t', "    ");
    let lines: Vec<_> = text.lines().collect();
    let mut result = vec![];
    let mut code = None;
    let mut i = 0;
    while i < lines.len() {
        let s = lines[i];
        i += 1;
        let trimmed = s.trim_start();
        if let Some((marker, lang)) = code {
            if trimmed.trim_end() == marker {
                code = None;
                result.push(ui.paint(Rule, "──"));
            } else {
                result.push(highlight(ui, lang, s));
            }
            continue;
        }
        if let Some(marker) = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m)) {
            let lang = trimmed[3..].split_whitespace().next().unwrap_or_default();
            code = Some((marker, lang));
            result.push(ui.paint(Rule, &format!("── {lang}")));
            continue;
        }
        if s.contains('|') && i < lines.len() {
            let header = cells(s);
            let n = header.len();
            if n * 5 < width && delimiter(lines[i], n) {
                i += 1;
                let mut rows = vec![header];
                while i < lines.len() && lines[i].contains('|') {
                    let row = cells(lines[i]);
                    if row.len() != n {
                        break;
                    }
                    rows.push(row);
                    i += 1;
                }
                result.extend(table(ui, &rows, width));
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
        if let Some(quote) = trimmed.strip_prefix('>') {
            lead += "▌ ";
            body = quote.trim_start();
        } else if ["- ", "* ", "+ "].iter().any(|p| trimmed.starts_with(p)) {
            lead += "• ";
            body = &trimmed[2..];
        } else if let Some((num, tail)) = trimmed.split_once(". ")
            && !num.is_empty()
            && num.bytes().all(|b| b.is_ascii_digit())
        {
            lead += &format!("{num}. ");
            body = tail;
        }
        let body = links(body);
        let mut md = Markdown::new();
        let rendered = md.push(ui, &body, true);
        let body = rendered
            .strip_prefix(&ui.paint(Rule, " ├─ "))
            .unwrap_or(&rendered);
        if lead.is_empty()
            || lead.width() + clean(body).width() <= width
            || lead.width() >= width - 2
        {
            result.push(ui.paint(Dim, &lead) + body);
        } else {
            for (num, line) in chunks(&clean(body), width - lead.width())
                .into_iter()
                .enumerate()
            {
                let prefix = if num == 0 {
                    ui.paint(Dim, &lead)
                } else {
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
pub fn blocks(s: &str) -> Vec<String> {
    let mut marker = "";
    let mut out = vec![];
    let mut body = vec![];
    for line in s.lines() {
        let t = line.trim();
        if marker.is_empty() {
            if t.starts_with("```") || t.starts_with("~~~") {
                marker = &t[..3];
            }
        } else if t == marker {
            out.push(body.join("\n"));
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
    fn table_and_code() {
        let ui = Ui::new(Default::default());
        let s = "| 名称 | 值 |\n| --- | --- |\n|文件|多行换行的内容|\n\n```rust\nfn f() {}\n```\n> [label](url)";
        let out = clean(&render(ui, s, 22));
        assert!(out.contains('┌') && out.contains('┘') && out.contains("▌ label ‹url›"));
        assert!(out.lines().all(|s| s.width() <= 22), "{out}");
        assert_eq!(blocks(s), ["fn f() {}"]);
        assert_eq!(chunks("你好，今天", 4), ["你", "好，", "今天"]);
    }
}
