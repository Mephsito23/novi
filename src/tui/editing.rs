//! Movement and cut/yank operate on the same grapheme and attachment boundaries.
use super::*;
use std::ops::Range;

impl Editor {
    pub(super) fn kill(&mut self, range: Range<usize>, continue_kill: bool, backward: bool) {
        if range.is_empty() {
            return;
        }
        self.cut(range, 'd', false);
        if continue_kill && let Some(mut old) = self.kills.pop_front() {
            if backward {
                self.register.splice(&old);
            } else {
                old.splice(&self.register);
                self.register = old;
            }
        }
        self.kills.push_front(self.register.clone());
        self.kills.truncate(60);
        self.killing = true;
    }
    pub(super) fn change_word(&mut self, op: char) {
        self.save();
        let d = &mut self.draft;
        d.skip_spaces();
        let start = d.pos;
        d.word(true);
        if d.has_block(start..d.pos) {
            return;
        }
        let word = &d.text[start..d.pos];
        let new = match op {
            'l' => word.to_lowercase(),
            'u' => word.to_uppercase(),
            _ => {
                let mut chars = word.chars();
                chars.next().map_or_else(String::new, |c| {
                    c.to_uppercase().to_string() + &chars.as_str().to_lowercase()
                })
            }
        };
        d.replace(start, d.pos, &new);
    }
    pub(super) fn transpose(&mut self) {
        let d = &mut self.draft;
        let (start, end) = d.line();
        if d.pos == start {
            return;
        }
        let right = if d.pos == end { end } else { d.right() };
        let old = d.pos;
        d.pos = right;
        let mid = d.left();
        d.pos = mid;
        let left = d.left();
        d.pos = old;
        if left < start || mid == start {
            return;
        }
        let a = d.slice(left..mid);
        let b = d.slice(mid..right);
        self.save();
        self.draft.replace(left, right, "");
        self.draft.splice(&b);
        self.draft.splice(&a);
    }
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
        if let Some(key) = self.register_key.take() {
            if key.is_ascii_uppercase()
                && let Some((prev, _)) = self.named.get_mut(&key.to_ascii_lowercase())
            {
                prev.splice(&self.register);
                self.register = prev.clone();
            } else {
                self.named
                    .insert(key.to_ascii_lowercase(), (self.register.clone(), line));
            }
        }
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
        if let Some(key) = self.register_key.take() {
            let Some((value, linewise)) = self.named.get(&key.to_ascii_lowercase()) else {
                return;
            };
            self.register = value.clone();
            self.linewise = *linewise;
        }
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
    pub(super) fn reset_vi_prefix(&mut self) {
        self.prefix = None;
        self.operator_count = 0;
        self.register_key = None;
        self.count = 0;
    }
    fn goto_line(&mut self, n: usize) {
        let d = &mut self.draft;
        let dest = if n == 1 {
            0
        } else {
            d.text
                .match_indices('\n')
                .nth(n - 2)
                .or_else(|| d.text.rmatch_indices('\n').next())
                .map_or(0, |(i, _)| i + 1)
        };
        if let Some(op) = self.operator.take() {
            let (start, end) = d.line();
            let stop = d.text[dest..]
                .find('\n')
                .map_or(d.text.len(), |i| dest + i + 1);
            let range = start.min(dest)..stop.max((end + 1).min(d.text.len()));
            self.cut(range, op, true);
        } else {
            d.pos = dest;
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
        if self.prefix.is_none()
            && matches!(c, ';' | ',')
            && let Some((motion, target)) = self.last_find
        {
            self.prefix = Some(if c == ';' {
                motion
            } else {
                match motion {
                    'f' => 'F',
                    'F' => 'f',
                    't' => 'T',
                    _ => 't',
                }
            });
            self.normal_key(Key::Char(target));
            self.last_find = Some((motion, target));
            return;
        }
        if let Some(prefix) = self.prefix.take() {
            match prefix {
                'i' | 'a' => {
                    if let Some(op) = self.operator.take()
                        && let Some(range) = self.draft.object(c, prefix == 'a')
                    {
                        self.cut(range, op, false);
                    }
                }
                'f' | 'F' | 't' | 'T' => {
                    self.last_find = Some((prefix, c));
                    let d = &mut self.draft;
                    let (start, end) = d.line();
                    let at = d.pos;
                    let forward = prefix.is_lowercase();
                    let mut n = (self.count.max(1) * self.operator_count.max(1)).min(999);
                    while if forward { d.pos < end } else { d.pos > start } {
                        d.pos = if forward { d.right() } else { d.left() };
                        if d.pos < end && d.text[d.pos..].starts_with(c) {
                            n -= 1;
                            if n == 0 {
                                break;
                            }
                        }
                    }
                    if n != 0 {
                        d.pos = at;
                    } else if prefix == 't' {
                        d.pos = d.left();
                    } else if prefix == 'T' {
                        d.pos = d.right();
                    }
                    if let Some(op) = self.operator.take()
                        && n == 0
                    {
                        let range = if forward {
                            at..d.right().min(end)
                        } else {
                            d.pos..at
                        };
                        d.pos = at;
                        self.cut(range, op, false);
                    }
                }
                '"' if c.is_ascii_alphabetic() => {
                    self.register_key = Some(c);
                    return;
                }
                'g' if c == 'g' => {
                    self.goto_line(self.count.max(1));
                }
                'r' if self.draft.pos < self.draft.line().1 && !c.is_control() => {
                    self.save();
                    let at = self.draft.pos;
                    let end = self.draft.line().1;
                    let mut count = 0;
                    while count < self.count.max(1) && self.draft.pos < end {
                        self.draft.pos = self.draft.right();
                        count += 1;
                    }
                    self.draft
                        .replace(at, self.draft.pos, &c.to_string().repeat(count));
                    self.draft.pos = at;
                }
                _ => {}
            }
            self.reset_vi_prefix();
            return;
        }
        if c.is_ascii_digit() && (self.count != 0 || c != '0') {
            self.count = (self.count * 10 + (c as u8 - b'0') as usize).min(999);
            return;
        }
        if matches!(c, 'f' | 'F' | 't' | 'T') || self.operator.is_some() && matches!(c, 'i' | 'a') {
            self.prefix = Some(c);
            return;
        }
        if c == 'g' || matches!(c, '"' | 'r') && self.operator.is_none() {
            self.prefix = Some(c);
            return;
        }
        let op = self.operator.take();
        if let Some(op) = op {
            let n = (std::mem::take(&mut self.count).max(1)
                * std::mem::take(&mut self.operator_count).max(1))
            .min(999);
            let d = &mut self.draft;
            let (start, end) = d.line();
            let old = d.pos;
            let range = match c {
                c if c == op => {
                    let stop = d.text[start..]
                        .match_indices('\n')
                        .nth(n - 1)
                        .map_or(d.text.len(), |(i, _)| start + i + 1);
                    start..stop
                }
                'w' | 'e' | 'W' | 'E' => {
                    for i in 0..n {
                        d.word(true);
                        if i + 1 < n || matches!(c, 'w' | 'W') && op != 'c' {
                            d.skip_spaces();
                        }
                    }
                    old..d.pos
                }
                'b' | 'B' => {
                    for _ in 0..n {
                        d.word(false);
                    }
                    d.pos..old
                }
                'l' => {
                    for _ in 0..n {
                        d.pos = d.right().min(end);
                    }
                    old..d.pos
                }
                'h' => {
                    for _ in 0..n {
                        d.pos = d.left().max(start);
                    }
                    d.pos..old
                }
                'j' => {
                    start
                        ..d.text[start..]
                            .match_indices('\n')
                            .nth(n)
                            .map_or(d.text.len(), |(i, _)| start + i + 1)
                }
                'k' => {
                    d.text[..start.saturating_sub(1)]
                        .rmatch_indices('\n')
                        .nth(n - 1)
                        .map_or(0, |(i, _)| i + 1)..(end + 1).min(d.text.len())
                }
                'G' => start..d.text.len(),
                '^' => {
                    let first =
                        start + d.text[start..end].len() - d.text[start..end].trim_start().len();
                    first.min(old)..first.max(old)
                }
                '$' => old..end,
                '0' => start..old,
                _ => return,
            };
            d.pos = old;
            self.cut(range, op, c == op || matches!(c, 'j' | 'k' | 'G'));
            return;
        }
        if let Some(r) = self.range()
            && matches!(c, 'd' | 'y' | 'c' | 'x')
        {
            self.cut(r, c, self.anchor.is_some_and(|a| a.1));
            return;
        }
        if matches!(c, 'd' | 'c' | 'y') {
            self.operator_count = std::mem::take(&mut self.count);
            self.operator = Some(c);
            return;
        }
        if c == 'G' && self.count > 0 {
            let n = std::mem::take(&mut self.count);
            self.goto_line(n);
            return;
        }
        let n = std::mem::take(&mut self.count).max(1);
        if matches!(c, 'h' | 'j' | 'k' | 'l' | 'b' | 'w' | 'e') && n > 1 {
            for _ in 1..n {
                self.normal_key(Key::Char(c));
            }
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
            '^' => {
                d.pos = start;
                while d.pos < end && d.text[d.pos..].starts_with(char::is_whitespace) {
                    d.pos = d.right();
                }
            }
            '0' => d.pos = start,
            '$' => d.pos = end,
            'G' => d.pos = d.text.len(),
            'w' | 'W' => {
                if !d.text[d.pos..].starts_with(char::is_whitespace) {
                    d.word(true);
                }
                d.skip_spaces();
            }
            'b' | 'B' => d.word(false),
            'e' | 'E' => {
                d.word(true);
                d.pos = d.left();
            }
            'X' => {
                let old = d.pos;
                for _ in 0..n {
                    d.pos = d.left().max(start);
                }
                let r = d.pos..old;
                d.pos = old;
                self.cut(r, 'd', false);
            }
            'Y' | 'S' => {
                let r = start..(end + 1).min(d.text.len());
                self.cut(r, if c == 'Y' { 'y' } else { 'c' }, true);
            }
            'J' if end < d.text.len() => {
                let mut p = end + 1;
                while p < d.text.len() && d.text[p..].starts_with([' ', '\t']) {
                    p = d.next_at(p);
                }
                self.save();
                self.draft.replace(end, p, " ");
                self.draft.pos = end;
            }
            '~' if d.pos < end => {
                self.save();
                let d = &mut self.draft;
                for _ in 0..n {
                    if d.pos >= end.min(d.text.len()) {
                        break;
                    }
                    let right = d.right();
                    if !d.has_block(d.pos..right) {
                        let old = &d.text[d.pos..right];
                        let new = if old.starts_with(char::is_uppercase) {
                            old.to_lowercase()
                        } else {
                            old.to_uppercase()
                        };
                        d.replace(d.pos, right, &new);
                    } else {
                        d.pos = right;
                    }
                }
            }
            'x' | 's' => {
                let old = d.pos;
                for _ in 0..n {
                    d.pos = d.right().min(end);
                }
                let r = old..d.pos;
                d.pos = old;
                self.cut(r, if c == 's' { 'c' } else { 'd' }, false);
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
    fn object(&mut self, kind: char, around: bool) -> Option<Range<usize>> {
        if matches!(kind, 'w' | 'W') {
            let old = self.pos;
            let mut r = self.inner_word(kind == 'W');
            if around {
                self.skip_spaces();
                r.end = self.pos;
            }
            self.pos = old;
            return Some(r);
        }
        let (open, close) = match kind {
            '(' | ')' | 'b' => ('(', ')'),
            '[' | ']' => ('[', ']'),
            '{' | '}' | 'B' => ('{', '}'),
            '<' | '>' => ('<', '>'),
            '\'' | '"' | '`' => (kind, kind),
            _ => return None,
        };
        let (start, end) = self.line();
        let mut stack = vec![];
        let mut p = start;
        while p < end {
            let next = self.next_at(p);
            let token = &self.text[p..next];
            if token.len() == 1 && !self.text[start..p].ends_with('\\') {
                if token.starts_with(close)
                    && let Some(left) = stack.pop()
                {
                    if left <= self.pos && self.pos <= p {
                        return Some(if around { left..next } else { left + 1..p });
                    }
                } else if token.starts_with(open) {
                    stack.push(p);
                }
            }
            p = next;
        }
        None
    }
    fn skip_spaces(&mut self) {
        while self.text[self.pos..].starts_with(char::is_whitespace) {
            self.pos = self.right();
        }
    }
    fn inner_word(&mut self, big: bool) -> Range<usize> {
        let class = |s: &str| {
            if s.trim().is_empty() {
                0
            } else if big || s.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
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
    fn text_objects_and_find_handle_unicode() {
        let mut e = Editor {
            normal: true,
            draft: "中(前[内容]后)".to_string().into(),
            ..Default::default()
        };
        for c in "ggf内di[da[".chars() {
            e.normal_key(Key::Char(c));
        }
        assert_eq!(e.draft.text, "中(前后)");
        e.draft.set("中👋");
        e.transpose();
        assert_eq!(e.draft.text, "👋中");
    }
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
    fn counts_and_named_registers_preserve_unicode() {
        let mut e = Editor {
            normal: true,
            draft: Draft::from("你好 a b c".to_owned()),
            ..Default::default()
        };
        for c in "gg\"a2dwdw\"aP".chars() {
            e.normal_key(Key::Char(c));
        }
        assert_eq!(e.draft.text, "你好 a c");
        for c in "0r好".chars() {
            e.normal_key(Key::Char(c));
        }
        assert_eq!(e.draft.text, "好好 a c");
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
#[test]
fn counted_operators_repeat_find_and_join_lines() {
    let mut e = Editor {
        normal: true,
        draft: Draft::from("a b c d keep\nxxxfoxfox\nend".to_string()),
        ..Default::default()
    };
    for c in "gg2d2w2ggff;rQJ".chars() {
        e.normal_key(Key::Char(c));
    }
    assert_eq!(e.draft.text, "keep\nxxxfoxQox end");
    for c in "dgg".chars() {
        e.normal_key(Key::Char(c));
    }
    assert_eq!(e.draft.text, "");
}
