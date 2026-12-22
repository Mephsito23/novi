//! Movement and cut/yank operate on the same grapheme and attachment boundaries.
use super::*;
use std::ops::Range;

impl Editor {
    pub(super) fn vertical(&mut self, down: bool) -> bool {
        let d = &mut self.draft;
        let (start, end) = d.line();
        let (a, b) = if down {
            if end == d.text.len() {
                return false;
            }
            let next = end + 1;
            (
                next,
                next + d.text[next..].find('\n').unwrap_or(d.text.len() - next),
            )
        } else {
            if start == 0 {
                return false;
            }
            (
                d.text[..start - 1].rfind('\n').map_or(0, |i| i + 1),
                start - 1,
            )
        };
        let goal = *self
            .column
            .get_or_insert_with(|| d.text[start..d.pos].width());
        d.pos = a;
        let mut width = 0;
        while d.pos < b {
            let next = d.right();
            width += d.text[d.pos..next].width();
            if width > goal {
                break;
            }
            d.pos = next;
        }
        true
    }
    pub(super) fn range(&self) -> Option<Range<usize>> {
        let (anchor, line) = self.anchor?;
        let d = &self.draft;
        let (mut start, mut end) = (anchor.min(d.pos), anchor.max(d.pos));
        if line {
            start = d.text[..start].rfind('\n').map_or(0, |i| i + 1);
            end = d.text[end..]
                .find('\n')
                .map_or(d.text.len(), |i| end + i + 1);
        } else if self.normal {
            end = d.next_at(end);
        }
        Some(start..end)
    }
    pub(super) fn cut(&mut self, range: Range<usize>, op: char, line: bool) {
        self.register = self.draft.slice(range.clone());
        self.linewise = line;
        self.anchor = None;
        if op != 'y' {
            self.save();
            self.draft.replace(range.start, range.end, "");
        } else {
            self.draft.pos = range.start;
        }
        if op == 'c' {
            self.normal = false;
        }
    }
    pub(super) fn paste_register(&mut self, after: bool) {
        if self.register.text.is_empty() {
            return;
        }
        self.save();
        let d = &mut self.draft;
        if self.linewise {
            let (start, end) = d.line();
            d.pos = if after {
                if end == d.text.len() {
                    d.pos = end;
                    d.insert("\n");
                    d.pos
                } else {
                    end + 1
                }
            } else {
                start
            };
            let at = d.pos;
            d.splice(&self.register);
            if !self.register.text.ends_with('\n') && d.pos < d.text.len() {
                d.insert("\n");
            }
            d.pos = at;
        } else {
            if after && d.pos < d.line().1 {
                d.pos = d.right();
            }
            d.splice(&self.register);
            if self.normal {
                d.pos = d.left();
            }
        }
    }
    pub(super) fn normal_key(&mut self, code: Key) {
        let c = match code {
            Key::Char(c) => c,
            Key::Left => 'h',
            Key::Right => 'l',
            Key::Up => 'k',
            Key::Down => 'j',
            Key::Home => '0',
            Key::End => '$',
            _ => return,
        };
        let op = self.operator.take();
        if let Some((op, inner)) = op {
            if c == 'i' && !inner {
                self.operator = Some((op, true));
                return;
            }
            let d = &mut self.draft;
            let (start, end) = d.line();
            let old = d.pos;
            let range = match c {
                c if c == op => start..(end + 1).min(d.text.len()),
                'w' if inner => d.inner_word(),
                'w' | 'e' => {
                    d.word(true);
                    if c == 'w' && op != 'c' {
                        d.skip_spaces();
                    }
                    old..d.pos
                }
                'b' => {
                    d.word(false);
                    d.pos..old
                }
                '$' => old..end,
                '0' => start..old,
                _ => return,
            };
            d.pos = old;
            self.cut(range, op, c == op);
            return;
        }
        if let Some(r) = self.range()
            && matches!(c, 'd' | 'y' | 'c' | 'x')
        {
            self.cut(r, c, self.anchor.is_some_and(|a| a.1));
            return;
        }
        let d = &mut self.draft;
        let (start, end) = d.line();
        match c {
            'v' | 'V' => {
                self.anchor = if self.anchor.is_some() {
                    None
                } else {
                    Some((d.pos, c == 'V'))
                };
            }
            'd' | 'c' | 'y' => self.operator = Some((c, false)),
            'p' | 'P' => {
                if let Some(r) = self.range() {
                    self.save();
                    self.draft.replace(r.start, r.end, "");
                    self.anchor = None;
                    self.paste_register(false);
                } else {
                    self.paste_register(c == 'p');
                }
            }
            'i' | 'a' | 'I' | 'A' => {
                self.anchor = None;
                self.normal = false;
                d.pos = match c {
                    'a' => d.right().min(end),
                    'I' => start,
                    'A' => end,
                    _ => d.pos,
                };
            }
            'h' => d.pos = d.left().max(start),
            'l' => d.pos = d.right().min(end),
            'j' | 'k' => {
                self.vertical(c == 'j');
            }
            '0' => d.pos = start,
            '$' => d.pos = end,
            'G' => d.pos = d.text.len(),
            'w' => {
                if !d.text[d.pos..].starts_with(char::is_whitespace) {
                    d.word(true);
                }
                d.skip_spaces();
            }
            'b' => d.word(false),
            'e' => {
                d.word(true);
                d.pos = d.left();
            }
            'x' => {
                let r = d.pos..d.right();
                self.cut(r, 'd', false);
            }
            'D' | 'C' => {
                let r = d.pos..end;
                self.cut(r, c.to_ascii_lowercase(), false);
            }
            'o' | 'O' => {
                self.save();
                self.draft.pos = if c == 'o' { end } else { start };
                self.draft.insert("\n");
                if c == 'O' {
                    self.draft.pos = start;
                }
                self.normal = false;
                self.anchor = None;
            }
            'u' => self.restore(false),
            _ => {}
        }
        if self.normal
            && self.draft.pos == self.draft.line().1
            && self.draft.pos > self.draft.line().0
        {
            self.draft.pos = self.draft.left();
        }
    }
}
impl Draft {
    pub(super) fn line(&self) -> (usize, usize) {
        (
            self.text[..self.pos].rfind('\n').map_or(0, |i| i + 1),
            self.text[self.pos..]
                .find('\n')
                .map_or(self.text.len(), |i| self.pos + i),
        )
    }
    fn skip_spaces(&mut self) {
        while self.text[self.pos..].starts_with(char::is_whitespace) {
            self.pos = self.right();
        }
    }
    fn inner_word(&mut self) -> Range<usize> {
        let class = |s: &str| {
            if s.trim().is_empty() {
                0
            } else if s.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
                1
            } else {
                2
            }
        };
        let kind = class(&self.text[self.pos..self.right()]);
        while self.pos > 0 {
            let i = self.left();
            if class(&self.text[i..self.pos]) != kind {
                break;
            }
            self.pos = i;
        }
        let start = self.pos;
        while self.pos < self.text.len() {
            let i = self.right();
            if class(&self.text[self.pos..i]) != kind {
                break;
            }
            self.pos = i;
        }
        start..self.pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn operators_and_visual_selection_move_whole_pastes() {
        let mut e = Editor {
            normal: true,
            ..Default::default()
        };
        let text = "中文\n".repeat(25);
        e.draft.paste(text.clone(), 4_000_000).unwrap();
        e.draft.insert("\nsecond words");
        e.draft.pos = 0;
        for c in "yyp".chars() {
            e.normal_key(Key::Char(c));
        }
        assert_eq!(e.draft.expanded(), format!("{text}\n{text}\nsecond words"));
        for c in "dddw".chars() {
            e.normal_key(Key::Char(c));
        }
        assert_eq!(e.draft.expanded(), format!("{text}\nwords"));
        e.restore(false);
        assert_eq!(e.draft.expanded(), format!("{text}\nsecond words"));
    }
    #[test]
    fn vertical_motion_restores_wide_column_across_short_rows() {
        let mut e = Editor {
            draft: Draft::from("你好aa\nx\n👩‍💻你好".to_owned()),
            ..Default::default()
        };
        assert!(e.vertical(false));
        assert_eq!(&e.draft.text[..e.draft.pos], "你好aa\nx");
        assert!(e.vertical(false));
        assert_eq!(&e.draft.text[..e.draft.pos], "你好aa");
        assert!(!e.vertical(false));
    }
}
