use crate::style::clean;
use crossterm::event::{MouseButton::Left, MouseEvent, MouseEventKind as Kind};
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) type Point = (usize, usize);
#[derive(Default)]
pub(super) struct Selection {
    click: Option<(Instant, Point)>,
    span: Option<(Point, Point)>,
    dragging: bool,
    whole_word: bool,
}
fn word(line: &str, at: usize) -> (usize, usize) {
    let mut col = 0;
    let mut start = 0;
    for g in line.graphemes(true) {
        let next = col + g.width();
        if g.trim().is_empty() || "`'\"(){}[]<>,;，。".contains(g) {
            if col > at {
                break;
            }
            if next > at {
                return (at, at);
            }
            start = next;
        }
        col = next;
    }
    (start, col.saturating_sub(1))
}
fn range(s: &str, left: usize, right: usize) -> std::ops::Range<usize> {
    let mut col = 0;
    let mut start = s.len();
    let mut end = s.len();
    for (i, g) in s.grapheme_indices(true) {
        if col > right {
            end = i;
            break;
        }
        col += g.width();
        if col > left {
            start = start.min(i);
        }
    }
    start.min(end)..end
}
// Exclude the guide and its padding. Extra indentation belongs to the text.
fn gutter(line: &str, plain: &str) -> usize {
    if let Some((prefix, rest)) = line
        .strip_prefix("\x1b[")
        .and_then(|s| s.split_once("\x1b[0m"))
        && let Some((_, guide)) = prefix.split_once('m')
        && matches!(
            guide,
            " ├─ " | " ╰─ " | " │    " | " │ " | " │  " | " › " | " │"
        )
    {
        // Only strip a separately painted tool label, never literal source text.
        if let Some((span, _)) = rest
            .strip_prefix("\x1b[")
            .and_then(|s| s.split_once("\x1b[0m"))
            && let Some((_, label)) = span.split_once('m')
            && ((guide == " │  " && matches!(label, "$ " | "› "))
                || (guide == " │    "
                    && label
                        .strip_suffix(" | ")
                        .is_some_and(|n| n.parse::<usize>().is_ok())))
        {
            return guide.width() + label.width();
        }
        return guide.width();
    }
    let guide = if plain == " │" {
        plain
    } else {
        [" ├─ ", " ╰─ ", " │  ", " › ", " │ "]
            .into_iter()
            .find(|prefix| plain.starts_with(prefix))
            .unwrap_or_default()
    };
    guide.width()
}

// Ranges use plain UTF-8 byte offsets. Keep the rendered row intact outside
// them, restoring the active SGR even when a range ends mid-token.
fn overlay(line: &mut String, spans: impl Iterator<Item = (std::ops::Range<usize>, &'static str)>) {
    let mut out = String::with_capacity(line.len());
    let mut rest = line.as_str();
    let mut style = "";
    let mut pos = 0;
    for (r, paint) in spans {
        if r.is_empty() || r.start < pos {
            continue;
        }
        while pos < r.end {
            if let Some((_, tail)) = rest
                .strip_prefix("\x1b]8;;")
                .and_then(|s| s.split_once("\x1b\\"))
            {
                out += &rest[..rest.len() - tail.len()];
                rest = tail;
                continue;
            }
            if let Some((codes, tail)) = rest.strip_prefix("\x1b[").and_then(|s| s.split_once('m'))
            {
                let seq = &rest[..rest.len() - tail.len()];
                style = if codes == "0" { "" } else { seq };
                if pos <= r.start {
                    out += seq;
                }
                rest = tail;
                continue;
            }
            if pos == r.start {
                if !style.is_empty() {
                    out += "\x1b[0m";
                }
                out += paint;
            }
            let Some(c) = rest.chars().next() else { return };
            out.push(c);
            pos += c.len_utf8();
            rest = &rest[c.len_utf8()..];
        }
        out += "\x1b[0m";
        out += style;
    }
    out += rest;
    *line = out;
}

fn mark(line: &mut String, left: usize, right: usize) {
    let s = clean(line);
    let r = range(&s, left.max(gutter(line, &s)), right);
    overlay(line, std::iter::once((r, "\x1b[7m")));
}
pub(super) fn mark_matches(line: &mut String, mut spans: Vec<(usize, usize, bool)>) {
    if spans.is_empty() {
        return;
    }
    spans.sort_unstable();
    let text = clean(line);
    overlay(
        line,
        spans.into_iter().map(|(start, stop, current)| {
            let paint = if current { "\x1b[1;7m" } else { "\x1b[4;7m" };
            (range(&text, start, stop), paint)
        }),
    );
}
impl Selection {
    pub fn dragging(&self) -> bool {
        self.dragging
    }
    pub fn mouse(&mut self, m: MouseEvent, row: usize, line: &str) -> Option<(Point, Point)> {
        let col = (m.column as usize).min(clean(line).width().saturating_sub(1));
        let at = (row, col);
        match m.kind {
            Kind::Down(Left) => {
                let double = self
                    .click
                    .is_some_and(|(t, p)| p == at && t.elapsed().as_millis() < 400);
                self.click = Some((Instant::now(), at));
                self.dragging = true;
                self.whole_word = double;
                if double {
                    let (a, b) = word(&clean(line), at.1);
                    self.span = Some(((at.0, a), (at.0, b)));
                    self.click = None;
                } else {
                    self.span = Some((at, at));
                }
            }
            Kind::Drag(Left) if self.dragging => {
                self.whole_word = false;
                if let Some((_, end)) = &mut self.span {
                    *end = at;
                }
                self.click = None;
            }
            Kind::Up(Left) if self.dragging => {
                self.dragging = false;
                let (a, mut b) = self.span.take()?;
                if !self.whole_word {
                    b = at;
                }
                if a == b && self.click.is_some() {
                    return None;
                }
                return Some((a.min(b), a.max(b)));
            }
            _ => {}
        }
        None
    }
    pub fn highlight(&self, lines: &mut [String], first: usize) {
        if let Some((a, b)) = self.span {
            let (a, b) = (a.min(b), a.max(b));
            for (row, line) in (first..)
                .zip(lines)
                .take_while(|p| p.0 <= b.0)
                .skip_while(|p| p.0 < a.0)
            {
                mark(
                    line,
                    if row == a.0 { a.1 } else { 0 },
                    if row == b.0 { b.1 } else { usize::MAX },
                );
            }
        }
    }
}
pub(super) fn selected(lines: &[String], joins: &[Option<usize>], a: Point, b: Point) -> String {
    let mut out = String::new();
    for (row, line) in lines.iter().enumerate().take(b.0 + 1).skip(a.0) {
        let plain = clean(line);
        if plain == " │" {
            continue;
        }
        let mut left = if row == a.0 { a.1 } else { 0 };
        let right = if row == b.0 { b.1 } else { usize::MAX };
        let join = joins.get(row).copied().flatten();
        left = left.max(join.unwrap_or_else(|| gutter(line, &plain)));
        if join.is_none() && !out.is_empty() {
            out.push('\n');
        }
        let part = &plain[range(&plain, left, right)];
        if matches!(joins.get(row + 1), Some(Some(_))) {
            out += part;
        } else {
            out += part.trim_end();
        }
    }
    out.truncate(out.trim_end().len());
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn double_click_keeps_word_instead_of_cutting_at_release() {
        let mut selection = Selection::default();
        let lines = ["hello world".to_owned()];
        let mut send = |kind| {
            selection
                .mouse(
                    MouseEvent {
                        kind,
                        column: 2,
                        row: 0,
                        modifiers: crossterm::event::KeyModifiers::NONE,
                    },
                    0,
                    &lines[0],
                )
                .map(|(a, b)| selected(&lines, &[None], a, b))
        };
        send(Kind::Down(Left));
        assert!(send(Kind::Up(Left)).is_none());
        send(Kind::Down(Left));
        assert_eq!(send(Kind::Up(Left)).as_deref(), Some("hello"));
    }
    #[test]
    fn copy_wrapped_lists_and_quotes_without_continuation_indents() {
        let mut joins = vec![None; 20];
        let rendered = crate::markdown::layout(
            crate::style::Ui::new(Default::default()),
            "> - one two three four five\n> next row",
            16,
            |i, width| joins[i] = Some(width),
        );
        let lines = rendered.lines().map(str::to_string).collect::<Vec<_>>();
        assert_eq!(
            selected(&lines, &joins, (0, 0), (lines.len() - 1, 99)),
            "▌ • one two three four five\n▌ next row"
        );
    }
    #[test]
    fn drag_skips_the_gutter_in_both_highlight_and_clipboard() {
        use crate::style::{Tone::Rule, Ui};
        let mut ui = Ui::new(Default::default());
        ui.live = true;
        let rows = [
            ui.paint(Rule, " ├─ ") + "第一行",
            ui.paint(Rule, " │    ") + "    code()",
            ui.paint(Rule, " │  ") + "│ left │ right │",
            ui.paint(Rule, " │"),
            ui.paint(Rule, " ╰─ ") + "✓ Done",
        ];
        let mut display = rows.clone();
        let selection = Selection {
            span: Some(((4, 99), (0, 1))),
            ..Default::default()
        };
        selection.highlight(&mut display, 0);
        assert_eq!(
            selected(&rows, &[None; 5], (0, 1), (4, 99)),
            "第一行\n    code()\n│ left │ right │\n✓ Done"
        );
        for (i, guide) in [(0, " ├─ "), (1, " │    "), (2, " │  "), (4, " ╰─ ")] {
            assert!(
                display[i].starts_with(&ui.paint(Rule, guide)),
                "{:?}",
                display[i]
            );
        }
        assert!(display[0].contains("\x1b[7m第一行"));
        assert!(display[1].contains("\x1b[7m    code()"));
        assert_eq!(display[3], rows[3]);
        assert!(display[4].contains("\x1b[7m✓ Done"));
        assert!(selected(&rows, &[None; 5], (4, 0), (4, 2)).is_empty());
    }
    #[test]
    fn selecting_chinese_reply_keeps_the_guide_dim_even_in_a_partial_selection() {
        use crate::style::{Theme, Tone::Rule, Ui};
        for theme in [Theme::Light, Theme::Dark] {
            let mut ui = Ui::new(theme);
            ui.live = true;
            let guide = ui.paint(Rule, " ├─ ");
            let original = crate::markdown::render(ui, "已完成。底部命令", 80);
            let mut line = original.clone();
            mark(&mut line, 0, 2);
            assert_eq!(line, original);
            mark(&mut line, 0, 9);
            assert!(line.starts_with(&guide), "{line:?}");
            assert!(line.contains("\x1b[7m已完成\x1b[0m"));
            assert_eq!(selected(&[original], &[None], (0, 0), (0, 9)), "已完成");
        }
    }
    #[test]
    fn selecting_code_keeps_styles_on_both_sides_and_inside_a_split_token() {
        let original = "\x1b[36mnovi stats \x1b[31m--tools\x1b[0m \x1b[2m# 当前项目\x1b[0m";
        let mut line = original.to_owned();
        mark(&mut line, 0, 3);
        assert!(line.contains("\x1b[7mnovi\x1b[0m"), "{line:?}");
        assert!(line.ends_with(&original.replace("novi", "")), "{line:?}");

        let mut line = original.to_owned();
        mark(&mut line, 5, 12);
        assert!(line.starts_with("\x1b[36mnovi "), "{line:?}");
        assert!(
            line.contains("\x1b[7mstats --\x1b[0m\x1b[31mtools"),
            "{line:?}"
        );
        assert_eq!(clean(&line), clean(original));
    }
    #[test]
    fn matches_keep_link_targets_and_colors_between_wide_characters() {
        let link = "\x1b]8;;https://example.org\x1b\\";
        let close = "\x1b]8;;\x1b\\";
        let mut line = format!("{link}\x1b[36m甲乙丙丁\x1b[0m{close}");
        mark_matches(&mut line, vec![(4, 5, false), (0, 1, true)]);
        assert!(line.starts_with(link) && line.ends_with(close));
        assert!(line.contains("\x1b[1;7m甲\x1b[0m\x1b[36m乙"));
        assert!(line.contains("\x1b[4;7m丙\x1b[0m\x1b[36m丁"));
        assert_eq!(clean(&line), "甲乙丙丁");
    }
    #[test]
    fn numbered_output_skips_only_the_rendered_number_and_prompt() {
        use crate::style::{Tone::*, Ui};
        let mut ui = Ui::new(Default::default());
        ui.live = true;
        let prefix = ui.paint(Rule, " │    ") + &ui.paint(Dim, "123 | ");
        let mut rows = [
            prefix.clone() + "  1 | text",
            ui.paint(Rule, " │  ") + &ui.paint(Shell, "$ ") + "echo hi",
        ];
        assert_eq!(
            selected(&rows, &[None; 2], (0, 0), (1, 99)),
            "  1 | text\necho hi"
        );
        mark(&mut rows[0], 0, 99);
        assert!(rows[0].starts_with(&(prefix + "\x1b[7m  1 | text")));
    }
    #[test]
    fn copying_indented_code_preserves_blank_lines_and_literal_guides() {
        let rows = [
            " ├─     if ready:",
            " │          run()",
            " │  ",
            " │      │  text",
        ]
        .map(String::from);
        assert_eq!(
            selected(&rows, &[None; 4], (0, 0), (3, 99)),
            "    if ready:\n        run()\n\n    │  text"
        );
    }
    #[test]
    fn thread_dividers_are_not_copied() {
        let rows = [
            " │".into(),
            " ├─ first".into(),
            " │".into(),
            " ├─ next".into(),
        ];
        assert_eq!(selected(&rows, &[None; 4], (0, 0), (3, 20)), "first\nnext");
    }
    #[test]
    fn copies_cells() {
        assert_eq!(word(" see src/a.rs now", 6), (5, 12));
        assert_eq!(
            selected(
                &[" ├─ 你好".into(), "啊".into(), " │  好".into()],
                &[None, Some(0), None],
                (0, 5),
                (2, 5)
            ),
            "你好啊\n好"
        );
    }
}
