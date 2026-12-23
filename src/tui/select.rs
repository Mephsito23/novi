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
// Guides are painted separately. Use the end of that span to distinguish
// tool padding (six cells) from indentation authored in a reply (four cells).
fn gutter(line: &str, plain: &str) -> usize {
    if let Some((prefix, _)) = line
        .strip_prefix("\x1b[")
        .and_then(|s| s.split_once("\x1b[0m"))
        && let Some((_, guide)) = prefix.split_once('m')
        && matches!(guide, " │    " | " │ " | " │  ")
    {
        return guide.width();
    }
    if plain == " │" {
        return 2;
    }
    [" ├─ ", " ╰─ ", " │  ", " › ", " │ "]
        .into_iter()
        .find(|prefix| plain.starts_with(prefix))
        .map_or(0, UnicodeWidthStr::width)
}

fn mark(line: &mut String, left: usize, right: usize) {
    let s = clean(line);
    let r = range(&s, left.max(gutter(line, &s)), right);
    if !r.is_empty() {
        *line = format!(
            "{}\x1b[7m{}\x1b[0m{}",
            &s[..r.start],
            &s[r.clone()],
            &s[r.end..]
        );
    }
}
pub(super) fn mark_matches(line: &mut String, mut spans: Vec<(usize, usize, bool)>) {
    if spans.is_empty() {
        return;
    }
    spans.sort_unstable();
    let text = clean(line);
    let mut end = 0;
    line.clear();
    for (start, stop, current) in spans {
        let r = range(&text, start, stop);
        if r.is_empty() || r.start < end {
            continue;
        }
        line.push_str(&text[end..r.start]);
        line.push_str(if current { "\x1b[1;7m" } else { "\x1b[4;7m" });
        line.push_str(&text[r.clone()]);
        line.push_str("\x1b[0m");
        end = r.end;
    }
    line.push_str(&text[end..]);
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
        assert!(display[0].contains("\x1b[7m第一行"));
        assert!(display[1].contains("\x1b[7m    code()"));
        assert_eq!(display[3], rows[3]);
        assert!(display[4].contains("\x1b[7m✓ Done"));
        assert!(selected(&rows, &[None; 5], (4, 0), (4, 2)).is_empty());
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
