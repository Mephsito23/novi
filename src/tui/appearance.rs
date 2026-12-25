//! Unix delivers complete appearance reports. Keep the key-based OSC fallback
//! for other terminals, including during a picker.
use super::*;
#[derive(Default)]
pub(super) struct Background {
    report: Option<String>,
    queried: Option<Instant>,
    owns: bool,
    #[cfg(unix)]
    negotiated: bool,
}
impl Background {
    pub fn poll(&mut self, ui: Ui, force: bool) -> io::Result<()> {
        if !ui.automatic {
            return self.pause();
        }
        #[cfg(unix)]
        if !self.negotiated {
            io::stderr().write_all(b"\x1b[?2031$p")?;
            self.negotiated = true;
        }
        if force
            || self
                .queried
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
        {
            self.queried = Some(Instant::now());
            self.report = None;
            io::stderr().write_all(b"\x1b]11;?\x1b\\")?;
        }
        Ok(())
    }
    pub fn pause(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.negotiated = false;
        }
        if self.owns {
            io::stderr().write_all(b"\x1b[?2031l")?;
            self.owns = false;
        }
        self.queried = None;
        Ok(())
    }
    #[cfg(unix)]
    pub fn report(&mut self, ui: Ui, p: &[u8]) -> io::Result<()> {
        if !ui.automatic {
            return Ok(());
        }
        match p {
            b"\x1b[?2031;1$y" | b"\x1b[?2031;2$y" | b"\x1b[?2031;3$y" if self.negotiated => {
                if p == b"\x1b[?2031;2$y" && !self.owns {
                    io::stderr().write_all(b"\x1b[?2031h")?;
                    self.owns = true;
                }
                io::stderr().write_all(b"\x1b[?996n")?;
            }
            b"\x1b[?997;1n" => Ui::background(false),
            b"\x1b[?997;2n" => Ui::background(true),
            _ => {
                if let Ok(s) = std::str::from_utf8(p)
                    && let Some(rgb) = s.strip_prefix("\x1b]")
                    && let Some(light) = parse(rgb.trim_end_matches(['\x07', '\x1b', '\\']))
                {
                    Ui::background(light);
                }
            }
        }
        Ok(())
    }
    pub fn consume(&mut self, key: event::KeyEvent, ui: Ui) -> bool {
        let alt = key.modifiers.contains(Mod::ALT);
        if alt && key.code == Key::Char(']') && self.queried.is_some() {
            self.report = Some(String::new());
            return true;
        }
        let Some(s) = &mut self.report else {
            return false;
        };
        if (alt && key.code == Key::Char('\\'))
            || (key.modifiers.contains(Mod::CONTROL) && key.code == Key::Char('g'))
        {
            if ui.automatic
                && let Some(light) = parse(s)
            {
                Ui::background(light);
            }
            self.report = None;
            return true;
        }
        if let Key::Char(c) = key.code
            && !key.modifiers.intersects(Mod::ALT | Mod::CONTROL)
            && s.len() < 64
        {
            s.push(c);
            if "11;rgb:".starts_with(s.as_str()) || s.starts_with("11;rgb:") {
                return true;
            }
        }
        self.report = None;
        false
    }
}
impl Drop for Background {
    fn drop(&mut self) {
        let _ = self.pause();
    }
}
fn parse(s: &str) -> Option<bool> {
    let mut rgb = s.strip_prefix("11;rgb:")?.split('/');
    let mut brightness = 0.;
    for weight in [0.2126, 0.7152, 0.0722] {
        let c = rgb.next()?;
        if !(1..=4).contains(&c.len()) {
            return None;
        }
        brightness +=
            weight * u32::from_str_radix(c, 16).ok()? as f64 / ((1u32 << (4 * c.len())) - 1) as f64;
    }
    rgb.next().is_none().then_some(brightness > 0.5)
}

pub(super) const HELP: &[(&str, &str)] = &[
    ("/", "Commands and skills"),
    ("@", "Find files and folders"),
    ("! / !!", "Run and share / run privately"),
    ("Enter", "Send or queue"),
    ("Alt/Shift/Ctrl+Enter", "New line · also Ctrl+J"),
    ("↑ ↓", "Move vertically, then history"),
    ("Ctrl+R", "Search input history"),
    ("Ctrl+P / Ctrl+N", "History or previous/next choice"),
    ("Ctrl+G / Ctrl+X Ctrl+E", "Open message in editor"),
    ("Alt+P", "Switch model, keep draft"),
    ("Ctrl+V", "Attach clipboard image"),
    ("Ctrl+_ / Ctrl+Y", "Undo / redo"),
    ("Shift+arrows", "Select text"),
    ("Ctrl+C", "Copy selection or clear draft"),
    ("Ctrl+X", "Cut selection"),
    ("Ctrl+Y", "Paste selection when no redo"),
    ("Alt+B / Alt+F", "Move by word"),
    ("Ctrl+W / Alt+D", "Cut word"),
    ("Alt+Y", "Cycle past cuts after Ctrl+Y"),
    ("Alt+U/L/C", "Upper/lower/capitalize word"),
    ("Ctrl+K / Ctrl+T", "Cut to end / transpose"),
    ("Ctrl+O", "Toggle tool preview"),
    ("Alt+O", "Expand or fold all tool output"),
    ("Ctrl+F", "Find · Tab for your messages"),
    ("Alt or Ctrl + ↑↓", "Jump between your messages"),
    ("PgUp / PgDn", "Scroll · End follows latest"),
    ("Esc", "Stop active turn"),
    ("Esc Esc", "Clear draft"),
    ("Ctrl+L", "Redraw"),
    ("Ctrl+Z", "Suspend · fg resumes"),
    ("Ctrl+D", "Quit when idle"),
];
// Keep the popover small. /help also includes the less common editing keys.
const QUICK: &[(&str, &str)] = &[
    ("/", "Commands"),
    ("@", "Mention a file"),
    ("! / !!", "Shared / private"),
    ("Enter", "Send or queue"),
    ("Alt+Enter", "New line"),
    ("↑ ↓", "History"),
    ("Ctrl+R", "Search history"),
    ("Ctrl+G", "Edit in $EDITOR"),
    ("Alt+P", "Switch model"),
    ("Esc", "Stop task"),
    ("Esc Esc", "Clear draft"),
    ("Ctrl+O", "Tool preview"),
    ("Ctrl+V", "Paste an image"),
    ("PgUp/PgDn", "Scroll"),
    ("Ctrl+F", "Search chat"),
    ("Alt+↑ ↓", "Your messages"),
    ("Ctrl+L", "Redraw"),
    ("Ctrl+D", "Quit"),
];
pub(super) fn shortcuts(ui: Ui, width: usize, quick: bool) -> Vec<String> {
    let entries = if quick { QUICK } else { HELP };
    let key = entries
        .iter()
        .map(|(key, _)| key.width())
        .max()
        .unwrap_or(0)
        + 2;
    let cell = key
        + entries
            .iter()
            .map(|(_, label)| label.width())
            .max()
            .unwrap_or(0)
        + 3;
    let cols = (width / cell).clamp(1, 3);
    let rows = entries.len().div_ceil(cols);
    (0..rows)
        .map(|r| {
            let mut line = String::new();
            for &(name, desc) in entries.iter().skip(r).step_by(rows) {
                let name = fit(name, width.saturating_sub(3));
                line += "   ";
                line += &ui.paint(Accent, &name);
                line += &" ".repeat(key - name.width());
                let desc = fit(desc, width.min(cell).saturating_sub(key + 3));
                line += &ui.paint(Dim, &desc);
                if cols > 1 {
                    line += &" ".repeat(cell - key - 3 - desc.width());
                }
            }
            line.trim_end().to_owned()
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quick_help_keeps_the_conversation_visible() {
        let ui = Ui::new(Default::default());
        for (width, rows) in [(99, 6), (79, 9), (40, 18)] {
            let lines = shortcuts(ui, width, true);
            assert_eq!(lines.len(), rows);
            assert!(lines.iter().all(|s| clean(s).width() <= width));
            assert!(lines.join("\n").contains("Ctrl+O"));
        }
        assert!(shortcuts(ui, 99, false).join("\n").contains("Alt+Y"));
    }
    #[test]
    fn osc_luminance() {
        assert_eq!(parse("11;rgb:ffff/ffff/ffff"), Some(true));
        assert_eq!(parse("11;rgb:f/0/0"), Some(false));
        assert_eq!(parse("11;rgb:ff/00"), None);
    }
}
