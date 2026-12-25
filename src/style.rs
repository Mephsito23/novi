//! Terminal-only styling. Never put escape sequences in the transcript.
use serde::Deserialize;
use std::{
    env,
    io::{self, IsTerminal},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Auto,
    Dark,
    Light,
}

#[derive(Clone, Copy)]
pub struct Ui {
    pub tty: bool,
    pub live: bool,
    light: bool,
    pub automatic: bool,
}

#[derive(Clone, Copy)]
pub enum Tone {
    Accent,
    Dim,
    DimBold,
    Rule,
    Success,
    Error,
    Warn,
    Shell,
    Code,
    Bold,
    Selected,
}

thread_local! {static BACKGROUND:std::cell::Cell<Option<bool>>=const{std::cell::Cell::new(None)};}
impl Ui {
    pub fn light(self) -> bool {
        if self.automatic {
            BACKGROUND.with(|v| v.get()).unwrap_or(self.light)
        } else {
            self.light
        }
    }
    pub fn background(light: bool) {
        BACKGROUND.with(|v| v.set(Some(light)));
    }
    pub fn new(theme: Theme) -> Self {
        let tty = io::stderr().is_terminal();
        let live = tty
            && env::var("TERM").map_or(cfg!(windows), |t| !t.is_empty() && t != "dumb")
            && env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
        let light = match theme {
            Theme::Light => true,
            Theme::Dark => false,
            Theme::Auto => env::var("COLORFGBG")
                .is_ok_and(|v| matches!(v.rsplit(';').next(), Some("7" | "15"))),
        };
        Self {
            tty,
            live,
            light,
            automatic: matches!(theme, Theme::Auto),
        }
    }

    pub fn tint(self, text: &str, t: f64) -> String {
        let (dim, accent, _) = self.animation_colors();
        self.blend(text, dim, accent, t)
    }
    pub fn glint(self, text: &str, t: f64) -> String {
        let (dim, _, peak) = self.animation_colors();
        self.blend(text, dim, peak, t)
    }
    pub(crate) fn animation_colors(self) -> ([u8; 3], [u8; 3], [u8; 3]) {
        if self.light() {
            ([102, 102, 107], [107, 63, 242], [11, 11, 12])
        } else {
            ([156, 156, 161], [164, 139, 255], [255; 3])
        }
    }
    pub(crate) fn blend(self, text: &str, start: [u8; 3], end: [u8; 3], t: f64) -> String {
        if !self.live {
            return text.into();
        }
        let [r, g, b] = mix(start, end, t);
        format!("\x1b[38;2;{r};{g};{b}m{text}\x1b[0m")
    }
    pub fn paint(self, tone: Tone, text: &str) -> String {
        if !self.live || text.is_empty() {
            return text.into();
        }
        format!("{}{text}\x1b[0m", color(tone, self.light()))
    }
}
pub(crate) fn mix(start: [u8; 3], end: [u8; 3], t: f64) -> [u8; 3] {
    let t = t.clamp(0., 1.);
    std::array::from_fn(|i| {
        let a = f64::from(start[i]);
        (a + (f64::from(end[i]) - a) * t).round_ties_even() as u8
    })
}
static TRUE_COLOR: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    matches!(env::var("COLORTERM").as_deref(), Ok("truecolor" | "24bit"))
});

pub(crate) fn sgr(tone: Tone, is_light: bool) -> &'static str {
    use Tone::*;
    let (dark, light) = match tone {
        Accent if *TRUE_COLOR => ("1;38;2;164;139;255", "1;38;2;107;63;242"),
        Dim if *TRUE_COLOR => ("38;2;156;156;161", "38;2;102;102;107"),
        DimBold if *TRUE_COLOR => ("1;38;2;156;156;161", "1;38;2;102;102;107"),
        Rule if *TRUE_COLOR => ("38;2;85;85;92", "38;2;180;180;174"),
        Success if *TRUE_COLOR => ("38;2;92;201;139", "38;2;26;127;55"),
        Error if *TRUE_COLOR => ("38;2;255;107;107", "38;2;207;34;46"),
        Warn if *TRUE_COLOR => ("38;2;242;184;75", "38;2;143;95;0"),
        Shell if *TRUE_COLOR => ("38;2;255;77;141", "38;2;217;42;94"),
        Code if *TRUE_COLOR => ("38;2;143;182;255", "38;2;42;95;209"),
        Selected if *TRUE_COLOR => ("1;48;2;38;38;43", "1;48;2;235;235;239"),
        Accent => ("1;38;5;141", "1;38;5;62"),
        Dim => ("38;5;247", "38;5;241"),
        DimBold => ("1;38;5;247", "1;38;5;241"),
        Rule => ("38;5;240", "38;5;250"),
        Success => ("38;5;78", "38;5;28"),
        Error => ("38;5;203", "38;5;160"),
        Warn => ("38;5;215", "38;5;130"),
        Shell => ("38;5;205", "38;5;162"),
        Code => ("38;5;111", "38;5;25"),
        Bold => ("1", "1"),
        Selected => ("1;48;5;236", "1;48;5;254"),
    };
    if is_light { light } else { dark }
}
fn color(tone: Tone, light: bool) -> String {
    format!("\x1b[{}m", sgr(tone, light))
}
// Recolour only the SGR sequences emitted by Ui::paint. Replies are reparsed separately.
pub fn recolor(line: &mut String, light: bool) {
    use Tone::*;
    if !line.contains('\x1b') {
        return;
    }
    for t in [
        Accent, Dim, DimBold, Rule, Success, Error, Warn, Shell, Code, Selected,
    ] {
        let before = color(t, !light);
        if line.contains(&before) {
            *line = line.replace(&before, &color(t, light));
        }
    }
}

// Leave the last column free so an inline redraw cannot trigger autowrap.
pub fn size() -> (usize, usize) {
    #[cfg(windows)]
    let (w, h) = crossterm::terminal::size().unwrap_or_default();
    #[cfg(unix)]
    let (w, h) = rustix::termios::tcgetwinsize(io::stderr())
        .map(|s| (s.ws_col, s.ws_row))
        .unwrap_or_default();
    (
        if w == 0 {
            79
        } else {
            usize::from(w).saturating_sub(1)
        },
        if h == 0 { 24 } else { usize::from(h) },
    )
}

pub fn fit(s: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if s.width() <= width {
        return s.into();
    }
    let mut room = width - 1;
    let mut out = String::new();
    for g in s.graphemes(true) {
        if g.width() > room {
            break;
        }
        room -= g.width();
        out.push_str(g);
    }
    out.push('…');
    out
}

// Control sequences (including OSC clipboard commands) can span network deltas.
#[derive(Default)]
pub enum Filter {
    #[default]
    Text,
    Escape,
    Csi,
    String,
    StringEscape,
}

impl Filter {
    pub fn feed(&mut self, text: &str) -> String {
        let mut out = String::new();
        for c in text.chars() {
            *self = match (&*self, c) {
                (Self::Text, '\x1b') => Self::Escape,
                (Self::Escape, '[') | (Self::Text, '\u{9b}') => Self::Csi,
                (Self::Escape, ']' | 'P' | '_' | '^' | 'X') | (Self::Text, '\u{9d}') => {
                    Self::String
                }
                (Self::Escape, _) | (Self::Csi, '@'..='~') => Self::Text,
                (Self::Csi, _) => Self::Csi,
                (Self::StringEscape, '\\') | (Self::String, '\x07' | '\u{9c}') => Self::Text,
                (Self::String, '\x1b') => Self::StringEscape,
                (Self::String | Self::StringEscape, _) => Self::String,
                (Self::Text, _) => {
                    if c == '\n' || c == '\t' || !c.is_control() {
                        out.push(c);
                    }
                    Self::Text
                }
            };
        }
        out
    }
}

pub fn clean(s: &str) -> String {
    Filter::default().feed(s)
}
pub fn single(s: &str) -> String {
    clean(s).replace(['\n', '\t'], " ")
}

// Status-line programs are user configured, but their output may include
// untrusted filenames. Retain only decimal SGR, never OSC or cursor movement.
pub fn status_sgr(text: &str) -> String {
    let mut out = String::new();
    let mut filter = Filter::default();
    let mut rest = text;
    while !rest.is_empty() {
        if matches!(filter, Filter::Text)
            && let Some(tail) = rest.strip_prefix("\x1b[")
        {
            let n = tail
                .bytes()
                .take(64)
                .take_while(|b| b.is_ascii_digit() || *b == b';')
                .count();
            if tail[n..].starts_with('m') {
                out.push_str(&rest[..n + 3]);
                rest = &tail[n + 1..];
                continue;
            }
        }
        let n = rest.chars().next().map_or(1, char::len_utf8);
        out.push_str(&filter.feed(&rest[..n]));
        rest = &rest[n..];
    }
    out.replace(['\n', '\t'], " ").trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_colors_cannot_control_terminal() {
        assert_eq!(
            status_sgr("\x1b[31mhi\x1b[0m\x1b[2J\x1b]52;c;secret\x07世界\n"),
            "\x1b[31mhi\x1b[0m世界"
        );
    }
    #[test]
    fn width_and_control_sequences_use_display_cells() {
        assert_eq!(fit("测试AB", 5), "测试…");
        assert_eq!(fit("👩‍💻测试", 3), "👩‍💻…");
        let mut filter = Filter::default();
        assert_eq!(filter.feed("ok\x1b[2"), "ok");
        assert_eq!(filter.feed("J\x1b]52;c;"), "");
        assert_eq!(filter.feed("private\x1b"), "");
        assert_eq!(filter.feed("\\done\r\n"), "done\n");
    }
}
