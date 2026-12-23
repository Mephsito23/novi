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
pub(super) fn mark(line: &mut String, left: usize, right: usize) {
    let s = clean(line);
    let r = range(&s, left, right);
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
    pub fn mouse(&mut self, m: MouseEvent, lines: &[String], joins: &[bool]) -> Option<String> {
        let at = (m.row as usize, m.column as usize);
        match m.kind {
            Kind::Down(Left) => {
                let double = self
                    .click
                    .is_some_and(|(t, p)| p == at && t.elapsed().as_millis() < 400);
                self.click = Some((Instant::now(), at));
                self.dragging = true;
                if double {
                    let (a, b) = word(&clean(lines.get(at.0)?), at.1);
                    self.span = Some(((at.0, a), (at.0, b)));
                    self.click = None;
                } else {
                    self.span = Some((at, at));
                }
            }
            Kind::Drag(Left) if self.dragging => {
                if let Some((_, end)) = &mut self.span {
                    *end = at;
                }
                self.click = None;
            }
            Kind::Up(Left) if self.dragging => {
                self.dragging = false;
                let (a, b) = self.span.take()?;
                if a == b && self.click.is_some() {
                    return None;
                }
                return Some(selected(lines, joins, a.min(b), a.max(b)));
            }
            _ => {}
        }
        None
    }
    pub fn highlight(&self, lines: &mut [String]) {
        if let Some((a, b)) = self.span {
            let (a, b) = (a.min(b), a.max(b));
            for (row, line) in lines.iter_mut().enumerate().take(b.0 + 1).skip(a.0) {
                mark(
                    line,
                    if row == a.0 { a.1 } else { 0 },
                    if row == b.0 { b.1 } else { usize::MAX },
                );
            }
        }
    }
}
fn selected(lines: &[String], joins: &[bool], a: Point, b: Point) -> String {
    let mut out = String::new();
    for (row, line) in lines.iter().enumerate().take(b.0 + 1).skip(a.0) {
        let plain = clean(line);
        let mut left = if row == a.0 { a.1 } else { 0 };
        let right = if row == b.0 { b.1 } else { usize::MAX };
        let joined = joins.get(row) == Some(&true);
        if !joined {
            if row > a.0 {
                out.push('\n');
            }
            for prefix in [" ├─ ", " │  ", " › ", " │ "] {
                if plain.starts_with(prefix) {
                    left = left.max(prefix.width());
                    break;
                }
            }
        }
        out += &plain[range(&plain, left, right)];
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copies_cells() {
        assert_eq!(word(" see src/a.rs now", 6), (5, 12));
        assert_eq!(
            selected(
                &[" ├─ 你好".into(), "啊".into(), " │  好".into()],
                &[false, true, false],
                (0, 5),
                (2, 5)
            ),
            "你好啊\n好"
        );
    }
}
