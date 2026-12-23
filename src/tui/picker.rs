//! A modal has its own input. Neither a draft nor a queued message can accept it.
use super::*;

pub(super) struct Picker {
    title: String,
    subtitle: String,
    rows: Vec<(String, String)>,
    query: String,
    selected: usize,
    typed: bool,
    secret: bool,
    pub(super) tx: oneshot::Sender<Option<String>>,
}

async fn open(
    title: &str,
    subtitle: &str,
    rows: Vec<(String, String)>,
    current: &str,
    typed: bool,
    secret: bool,
) -> Result<Option<String>> {
    let _guard = DIALOG.lock().await;
    let (tx, rx) = oneshot::channel();
    let selected = rows.iter().position(|r| r.0 == current).unwrap_or_default();
    let picker = Picker {
        title: single(title),
        subtitle: single(subtitle),
        rows,
        query: String::new(),
        selected,
        typed,
        secret,
        tx,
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
    open(title, subtitle, rows, current, false, false).await
}
pub async fn model_picker(rows: Vec<(String, String)>, current: &str) -> Result<Option<String>> {
    open(
        "Model",
        "Type to filter or use a name not listed · saves the default",
        rows,
        current,
        true,
        false,
    )
    .await
}
#[cfg(target_os = "macos")]
pub async fn secret(title: &str) -> Result<Option<String>> {
    open(
        title,
        "Not echoed or saved in history · Enter accept · Esc cancel",
        vec![],
        "",
        false,
        true,
    )
    .await
}
impl Picker {
    fn matches(&self) -> Vec<(&str, &str)> {
        let query = self.query.to_lowercase();
        let mut shown: Vec<_> = self
            .rows
            .iter()
            .filter(|(name, desc)| {
                query.is_empty()
                    || name.to_lowercase().contains(&query)
                    || desc.to_lowercase().contains(&query)
            })
            .map(|(name, desc)| (name.as_str(), desc.as_str()))
            .collect();
        if !query.is_empty() {
            shown.sort_by_key(|(name, _)| {
                (
                    !name.eq_ignore_ascii_case(&query),
                    !name.to_lowercase().starts_with(&query),
                )
            });
            if self.typed && !self.rows.iter().any(|r| r.0 == self.query) {
                shown.push((&self.query, "use unlisted name"));
            }
        }
        shown
    }
    pub(super) fn event(&mut self, event: &Event) -> Option<Option<String>> {
        if let Event::Paste(text) = event {
            if text.len() <= 8192
                && !text.trim().chars().any(char::is_control)
                && self.query.len() + text.len() <= 8192
            {
                self.query.push_str(text.trim());
                self.selected = 0;
            }
            return None;
        }
        let Event::Key(k) = event else { return None };
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        match k.code {
            Key::Esc => return Some(None),
            Key::Char('c' | 'd') if ctrl => return Some(None),
            Key::Enter if self.secret => {
                return Some((!self.query.is_empty()).then(|| std::mem::take(&mut self.query)));
            }
            Key::Enter => {
                return self
                    .matches()
                    .get(self.selected)
                    .map(|r| Some(r.0.to_owned()));
            }
            Key::Backspace => {
                self.query.pop();
                self.selected = 0;
            }
            Key::Char('u') if ctrl => {
                self.query.clear();
                self.selected = 0;
            }
            Key::Char(c) if !ctrl && !c.is_control() && self.query.len() < 8192 => {
                self.query.push(c);
                self.selected = 0;
            }
            code => {
                let n = self.matches().len().max(1);
                self.selected = match code {
                    Key::Up | Key::Char('p') => (self.selected + n - 1) % n,
                    Key::Down | Key::Char('n') | Key::Tab => (self.selected + 1) % n,
                    Key::PageUp => self.selected.saturating_sub(8),
                    Key::PageDown => (self.selected + 8).min(n - 1),
                    Key::Home => 0,
                    Key::End => n - 1,
                    _ => self.selected,
                };
            }
        }
        None
    }
    pub(super) fn draw(&self, ui: Ui, screen: &mut Screen, w: usize, h: usize) -> io::Result<()> {
        let shown = self.matches();
        let mut lines = vec![ui.paint(Bold, &fit(&format!("  {}", self.title), w))];
        if !self.subtitle.is_empty() && h > 5 {
            lines.push(ui.paint(Dim, &fit(&format!("  {}", self.subtitle), w)));
        }
        let query = if self.secret {
            "•".repeat(self.query.chars().count().min(16))
        } else {
            self.query.clone()
        };
        let input = fit(&format!(" › {query}"), w - 1);
        let (y, x) = (lines.len(), input.width());
        lines.push(input);
        if !self.secret {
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
            for (i, (name, detail)) in shown.iter().enumerate().skip(from).take(count) {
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
            lines.push(ui.paint(Dim, &fit(&format!("  {hint}"), w)));
        }
        screen.draw(lines, y, x, w, h)
    }
}
