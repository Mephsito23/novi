//! A modal has its own input. Neither a draft nor a queued message can accept it.
use super::*;

#[derive(PartialEq, Eq)]
enum Mode {
    List,
    Fixed,
    Model,
    Input,
    Secret,
    History,
}
pub(super) struct Picker {
    title: String,
    subtitle: String,
    rows: Vec<(String, String)>,
    query: Draft,
    selected: usize,
    mode: Mode,
    pub(super) tx: Option<oneshot::Sender<Option<String>>>,
}

async fn open(
    title: &str,
    subtitle: &str,
    mut rows: Vec<(String, String)>,
    current: &str,
    mode: Mode,
) -> Result<Option<String>> {
    let _guard = DIALOG.lock().await;
    let (tx, rx) = oneshot::channel();
    let selected = rows.iter().position(|r| r.0 == current);
    if mode == Mode::Fixed
        && let Some(i) = selected
    {
        let desc = &mut rows[i].1;
        if !desc.is_empty() {
            desc.push_str(" · ");
        }
        desc.push_str("current");
    }
    let selected = selected.unwrap_or_default();
    let picker = Picker {
        title: single(title),
        subtitle: single(subtitle),
        rows,
        query: if mode == Mode::Input {
            Draft::from(single(current))
        } else {
            Draft::default()
        },
        selected,
        mode,
        tx: Some(tx),
    };
    let result = with(|v| {
        v.picker = Some(picker);
        v.draw()
    })
    .context("requires interactive TUI")?;
    if let Err(e) = result {
        with(|v| v.picker = None);
        return Err(e.into());
    }
    Ok(rx.await?)
}

pub async fn pick(
    title: &str,
    subtitle: &str,
    rows: Vec<(String, String)>,
    current: &str,
) -> Result<Option<String>> {
    open(title, subtitle, rows, current, Mode::List).await
}
pub async fn fixed_pick(
    title: &str,
    subtitle: &str,
    rows: Vec<(String, String)>,
    current: &str,
) -> Result<Option<String>> {
    open(title, subtitle, rows, current, Mode::Fixed).await
}
pub async fn ask(title: &str, prompt: &str, default: &str) -> Result<Option<String>> {
    open(title, prompt, vec![], default, Mode::Input).await
}
pub async fn model_picker(rows: Vec<(String, String)>, current: &str) -> Result<Option<String>> {
    open(
        "Model",
        "Type to filter or use a name not listed · saves the default",
        rows,
        current,
        Mode::Model,
    )
    .await
}
pub async fn secret(title: &str) -> Result<Option<String>> {
    open(
        title,
        "Not echoed or saved in history · Enter accept · Esc cancel",
        vec![],
        "",
        Mode::Secret,
    )
    .await
}
impl Picker {
    pub(super) fn history(history: &[String]) -> Self {
        let rows = history
            .iter()
            .rev()
            .map(|s| {
                let count = s.lines().count().saturating_sub(1);
                (
                    s.clone(),
                    if count > 0 {
                        format!("+{count} lines")
                    } else {
                        String::new()
                    },
                )
            })
            .collect();
        Self {
            title: "Search history · Search what you sent".into(),
            subtitle: "Type to filter · Enter puts it in the input".into(),
            rows,
            query: Draft::default(),
            selected: 0,
            mode: Mode::History,
            tx: None,
        }
    }
    fn matches(&self) -> Vec<(&str, &str)> {
        let query = self.query.text.to_lowercase();
        let mut rows: Vec<_> = self
            .rows
            .iter()
            .filter(|(name, desc)| {
                query.is_empty()
                    || name.to_lowercase().contains(&query)
                    || desc.to_lowercase().contains(&query)
            })
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let name = self.query.text.trim();
        if self.mode == Mode::Model && !name.is_empty() && !self.rows.iter().any(|r| r.0 == name) {
            rows.push((name, "use unlisted name"));
        }
        rows
    }
    pub(super) fn event(&mut self, event: &Event) -> Option<Option<String>> {
        let edit = self.mode != Mode::Fixed;
        if let Event::Key(k) = event {
            let ctrl = k.modifiers.contains(Mod::CONTROL);
            match k.code {
                Key::Esc => return Some(None),
                Key::Char('c' | 'd') if ctrl => return Some(None),
                Key::Enter if matches!(self.mode, Mode::Input | Mode::Secret) => {
                    return Some(
                        (!self.query.text.is_empty()).then(|| std::mem::take(&mut self.query.text)),
                    );
                }
                Key::Enter => {
                    return Some(self.matches().get(self.selected).map(|r| r.0.to_owned()));
                }
                Key::Up
                | Key::Down
                | Key::PageUp
                | Key::PageDown
                | Key::Tab
                | Key::Char('p' | 'n')
                    if ctrl || !matches!(k.code, Key::Char(_)) =>
                {
                    let step = match k.code {
                        Key::PageUp => -10,
                        Key::PageDown => 10,
                        Key::Up | Key::Char('p') => -1,
                        _ => 1,
                    };
                    self.selected = self
                        .selected
                        .saturating_add_signed(step)
                        .min(self.matches().len().saturating_sub(1));
                    return None;
                }
                Key::Home | Key::End if !edit => {
                    self.selected = if k.code == Key::Home {
                        0
                    } else {
                        self.rows.len().saturating_sub(1)
                    };
                    return None;
                }
                _ => {}
            }
        }
        if !edit {
            return None;
        }
        let old = self.matches().get(self.selected).map(|r| r.0.to_owned());
        let d = &mut self.query;
        match event {
            Event::Paste(s)
                if s.len() + d.text.len() <= 8192 && !s.trim().chars().any(char::is_control) =>
            {
                d.insert(s.trim())
            }
            Event::Key(k) => {
                let ctrl = k.modifiers.contains(Mod::CONTROL);
                match k.code {
                    Key::Left => d.pos = d.left(),
                    Key::Right => d.pos = d.right(),
                    Key::Home => d.pos = 0,
                    Key::End => d.pos = d.text.len(),
                    Key::Char('a') if ctrl => d.pos = 0,
                    Key::Char('e') if ctrl => d.pos = d.text.len(),
                    Key::Char('b') if ctrl => d.pos = d.left(),
                    Key::Char('f') if ctrl => d.pos = d.right(),
                    Key::Char('w') if ctrl => {
                        let end = d.pos;
                        d.word(false);
                        d.replace(d.pos, end, "");
                    }
                    Key::Char('u') if ctrl => d.set(""),
                    Key::Char('k') if ctrl => d.replace(d.pos, d.text.len(), ""),
                    Key::Backspace => d.replace(d.left(), d.pos, ""),
                    Key::Delete => d.replace(d.pos, d.right(), ""),
                    Key::Char(c)
                        if !ctrl && !c.is_control() && d.text.len() + c.len_utf8() <= 8192 =>
                    {
                        d.insert(&c.to_string())
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        self.selected = self
            .matches()
            .iter()
            .position(|r| Some(r.0) == old.as_deref())
            .unwrap_or_default();
        None
    }
    pub(super) fn draw(&self, ui: Ui, screen: &mut Screen, w: usize, h: usize) -> io::Result<()> {
        let mut shown = self.matches();
        if self.mode == Mode::History {
            for (s, _) in &mut shown {
                *s = s.lines().next().unwrap_or_default();
            }
        }
        let mut lines = vec![ui.paint(Bold, &fit(&format!("   {}", self.title), w))];
        if !self.subtitle.is_empty() && h > 5 {
            lines.push(ui.paint(Dim, &fit(&format!("   {}", self.subtitle), w)));
        }
        let (mut y, mut x) = (0, 0);
        if self.mode != Mode::Fixed {
            let secret = self.mode == Mode::Secret;
            let mask = |s: &str| {
                if secret {
                    "•".repeat(s.graphemes(true).count())
                } else {
                    s.to_owned()
                }
            };
            let mut before = mask(&self.query.text[..self.query.pos]);
            let room = w.saturating_sub(4);
            if before.width() > room {
                let mut width = 0;
                let start = before
                    .grapheme_indices(true)
                    .rev()
                    .take_while(|(_, g)| {
                        width += g.width();
                        width <= room
                    })
                    .last()
                    .map_or(before.len(), |p| p.0);
                before.drain(..start);
            }
            y = lines.len();
            x = 3 + before.width();
            let tail = mask(&self.query.text[self.query.pos..]);
            lines.push(fit(&format!(" › {before}{tail}"), w - 1));
        }
        if !matches!(self.mode, Mode::Secret | Mode::Input) {
            let count = h
                .saturating_sub(lines.len() + 2)
                .clamp(1, 10)
                .min(shown.len());
            let from = self
                .selected
                .saturating_sub(count / 2)
                .min(shown.len() - count);
            let label = shown
                .iter()
                .map(|r| r.0.width())
                .max()
                .unwrap_or(0)
                .min(w.saturating_sub(12).max(1));
            let wrapped: Vec<_> = shown
                .iter()
                .skip(from)
                .take(count)
                .map(|(name, detail)| {
                    let gap = " ".repeat(label.saturating_sub(name.width()) + 2);
                    screen::wrap(
                        &format!("{}{gap}{}", single(name), single(detail)),
                        w.saturating_sub(4).max(1),
                    )
                })
                .collect();
            let fits = wrapped.iter().map(Vec::len).sum::<usize>() + lines.len() + 1 < h;
            for (i, (name, detail)) in shown.iter().enumerate().skip(from).take(count) {
                if fits {
                    for (j, line) in wrapped[i - from].iter().enumerate() {
                        let lead = if i == self.selected && j == 0 {
                            " ❯ "
                        } else {
                            "   "
                        };
                        let row = format!("{lead}{line}");
                        lines.push(if i == self.selected {
                            ui.paint(Accent, &row)
                        } else {
                            row
                        });
                    }
                    continue;
                }
                let name = single(name);
                let name = fit(&name, if detail.is_empty() { w - 4 } else { label });
                let indent = " ".repeat(label.saturating_sub(name.width()) + 2);
                let prefix = if i == self.selected { " ❯ " } else { "   " };
                let row = fit(&format!("{prefix}{name}{indent}{}", single(detail)), w);
                lines.push(if i == self.selected {
                    ui.paint(Accent, &row)
                } else {
                    row
                });
            }
            let hint = if shown.is_empty() {
                "No matches · Esc cancel".to_owned()
            } else {
                format!(
                    "{} of {} · ↑↓ choose · Enter select · Esc cancel",
                    self.selected + 1,
                    shown.len()
                )
            };
            lines.push(ui.paint(Dim, &fit(&format!("   {hint}"), w)));
        }
        screen.draw(lines, y, x, w, h, None)
    }
}
#[test]
fn history_picker_edits_at_grapheme_boundaries_pages_and_cancels() {
    let rows = (0..15).map(|n| format!("test {n}")).collect::<Vec<_>>();
    let mut picker = Picker::history(&rows);
    let key = |k| Event::Key(event::KeyEvent::new(k, Mod::NONE));
    picker.event(&key(Key::PageDown));
    assert_eq!(picker.selected, 10);
    picker.event(&Event::Paste("te👨‍👩‍👧st 1".into()));
    for _ in 0..4 {
        picker.event(&key(Key::Left));
    }
    picker.event(&key(Key::Backspace));
    assert_eq!(picker.query.text, "test 1");
    assert_eq!(picker.matches().len(), 6);
    assert_eq!(picker.event(&key(Key::Esc)), Some(None));
}
