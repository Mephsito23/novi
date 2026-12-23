//! Context edit stage ported from FreeHand meter.py (MIT, see LICENSE-FreeHand).
use super::*;
use crate::{
    style::mix,
    ui::{ContextBar, tokens},
};
use std::fmt::Write as _;

const FPS: f64 = 30.;
const TRAVEL: f64 = 10.;
const WAIT: f64 = 60.;
const HIT: f64 = 44.;
const RETURN: f64 = TRAVEL + WAIT + 90. + 45.;
const TOTAL: f64 = RETURN + TRAVEL;
type Rgb = [u8; 3];
const WHITE: Rgb = [255; 3];

// The same 24 trajectories every time. Store FreeHand's Random(44) samples
// (vx, vy, lifetime, delay) rather than shipping a Python PRNG for this effect.
#[rustfmt::skip]
const SPARKS: [(f64, f64, f64, f64); 24] = [
    (-1.255247524015, 0.137567349809, 27.792585863668, 0.529996932586),
    (0.108094768238, 0.116251211540, 15.866408535086, 0.026416877661),
    (0.803008614938, 0.204602565667, 29.831886566041, 2.080530784294),
    (-0.925725621446, 0.150056668591, 25.060954054598, 0.978359617851),
    (1.756872720078, 0.148102234861, 23.875519294625, 0.336029481389),
    (0.721564860723, 0.057523571439, 29.342771925381, 0.323150596241),
    (-1.526087864490, -0.259291768866, 14.560053270406, 1.157636540290),
    (-2.059187951047, 0.050085144807, 17.017490640884, 0.775040605972),
    (0.009293935303, 0.122979993471, 24.779469127723, 2.450116321739),
    (-0.653097820638, 0.046706778879, 25.417279683914, 2.211138051252),
    (-0.662891447690, -0.161652377727, 27.287707027302, 1.891674610681),
    (-1.260904918860, -0.135367924271, 17.732183871681, 1.366717502330),
    (0.469184338136, -0.279450264007, 19.534517838508, 2.458841867149),
    (0.382525119540, -0.102837941595, 16.516308070337, 0.669439514350),
    (1.817727165728, 0.028275824887, 24.348646230221, 1.629605061153),
    (1.205740013147, -0.006841807260, 17.184751201216, 0.334557548782),
    (-1.050164923525, 0.279535410917, 23.707632269466, 0.177817583060),
    (-0.662001027740, 0.049962977706, 23.969405230754, 0.367468717903),
    (0.708734748544, 0.252575153769, 27.368878245997, 1.858911230775),
    (-0.449178008968, 0.269861842445, 18.352785476975, 0.020217741324),
    (-0.257997892685, 0.288408115286, 24.023604950694, 0.577886332379),
    (1.049077348444, -0.277341186169, 18.469982085603, 2.882792695867),
    (-0.059241025378, 0.126731424133, 22.195752591022, 2.594821187594),
    (-1.217069012216, -0.149041505985, 21.802417524506, 0.852415915381),
];

#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    fg: Rgb,
    bg: Option<Rgb>,
    bold: bool,
}
impl Cell {
    fn new(ch: char, fg: Rgb) -> Self {
        Self {
            ch,
            fg,
            bg: None,
            bold: false,
        }
    }
}

// One escape sequence per run, not per cell. Plain spaces need no styling.
fn render(ui: Ui, cells: &[Cell]) -> String {
    let Some(last) = cells.iter().rposition(|c| c.ch != ' ') else {
        return String::new();
    };
    let mut out = String::new();
    for run in cells[..=last].chunk_by(|a, b| (a.fg, a.bg, a.bold) == (b.fg, b.bg, b.bold)) {
        let first = run[0];
        let styled = ui.live && run.iter().any(|cell| cell.ch != ' ');
        if styled {
            let [r, g, b] = first.fg;
            let bold = if first.bold { "1;" } else { "" };
            let _ = write!(out, "\x1b[{bold}38;2;{r};{g};{b}");
            if let Some([r, g, b]) = first.bg {
                let _ = write!(out, ";48;2;{r};{g};{b}");
            }
            out.push('m');
        }
        out.extend(run.iter().map(|cell| cell.ch));
        if styled {
            out.push_str("\x1b[0m");
        }
    }
    out
}

pub(super) fn edit_note(before: u64, after: u64, images: i64) -> String {
    let percent = 100. * (after as f64 - before as f64) / before as f64;
    let mut note = format!(
        "{} → ≈{} tokens ({percent:+.0}%)",
        tokens(before).to_uppercase(),
        tokens(after).to_uppercase()
    );
    if images != 0 {
        let plural = if images.abs() == 1 { "" } else { "s" };
        let _ = write!(note, " · {images:+} image{plural}");
    }
    note
}
fn result_line(ui: Ui, by_model: bool, note: &str) -> Vec<Cell> {
    let text = if ui.light() {
        [11, 11, 12]
    } else {
        [245, 245, 242]
    };
    let dim = ui.animation_colors().0;
    let title = if by_model {
        "The model edited its own context"
    } else {
        "You edited the context"
    };
    let mut line: Vec<_> = " ◆ ".chars().map(|ch| Cell::new(ch, text)).collect();
    line.extend(title.chars().map(|ch| Cell {
        bold: true,
        ..Cell::new(ch, text)
    }));
    line.extend(" · ".chars().map(|ch| Cell::new(ch, dim)));
    line.extend(note.chars().map(|ch| Cell::new(ch, text)));
    line
}
pub(super) fn result(ui: Ui, by_model: bool, note: &str) -> String {
    render(ui, &result_line(ui, by_model, note))
}

pub(super) struct Slam {
    start: Instant,
    from: f64,
    to: f64,
    top_speed: f64,
    by_model: bool,
    note: String,
}
impl Slam {
    pub fn new(from: f64, to: f64, by_model: bool, note: String) -> Self {
        // FreeHand computes its curve in percentage points, not fractions.
        let mut s = Self {
            start: Instant::now(),
            from: from.clamp(0., 1.) * 100.,
            to: to.clamp(0., 1.) * 100.,
            top_speed: 0.,
            by_model,
            note,
        };
        s.top_speed = (30..=44).map(|f| s.speed(f as f64)).fold(0., f64::max);
        s
    }
    pub fn frame(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * FPS
    }
    pub fn done(&self) -> bool {
        self.frame() >= TOTAL
    }
    fn speed(&self, f: f64) -> f64 {
        (self.edge(f) - self.edge(f - 1.)).abs()
    }
    fn edge(&self, f: f64) -> f64 {
        let pull = 2.5_f64.min((100. - self.from) / 2.);
        if f < 16. {
            self.from
        } else if f < 30. {
            self.from + pull * (1. - (1. - (f - 16.) / 14.).powi(3))
        } else if f < HIT {
            self.from + pull + (self.to - self.from - pull) * ((f - 30.) / 14.).powi(4)
        } else {
            let t = f - HIT;
            (self.to + 2.6 * (-t / 5.).exp() * (t * 0.8).sin()).max(0.)
        }
    }
    fn light(&self, f: f64, pct: f64, n: f64) -> Light {
        let t = f - HIT;
        if t >= 0. {
            let fade = (1. - t / 40.).max(0.);
            return Light {
                heat: fade * (-t / 14.).exp(),
                head: fade * (-t / 5.).exp(),
                glint: (-t / 2.2).exp(),
                ..Light::default()
            };
        }
        let arm = ((f - 16.) / 14.).clamp(0., 1.);
        let span = (self.from / self.to.max(0.1) - 1.).max(0.01);
        let speed = self.speed(f) / self.top_speed.max(f64::EPSILON);
        Light {
            heat: if f < 30. {
                0.12 * arm
            } else {
                ((self.from / pct.max(self.to).max(0.1) - 1.) / span).max(0.12)
            },
            head: 0.3 * arm + 0.7 * (speed * 1.5).min(1.),
            trail: (n * 0.5).min(speed * n * 0.6),
            freed: if f >= 30. { self.from / 100. * n } else { 0. },
            glint: 0.,
        }
    }
    fn label(&self, ui: Ui, frame: f64, impact: f64) -> Vec<Cell> {
        let (dim, _, hot) = ui.animation_colors();
        if impact >= 0. {
            let mut line = result_line(ui, self.by_model, &self.note);
            line[1].fg = mix(line[1].fg, hot, (-impact / 4.).exp());
            line[1].bold = impact < 12.;
            return line;
        }
        let doing = if self.by_model {
            "The model is editing its own context"
        } else {
            "Loading your edited context"
        };
        let pulse = 0.5 - 0.5 * (frame * std::f64::consts::TAU / 36.).cos();
        let mark = ['◇', '◈', '◆'][(pulse * 3.).min(2.) as usize];
        let mut line = vec![Cell::new(' ', dim); 3];
        line[1] = Cell {
            bold: pulse > 0.66,
            ..Cell::new(mark, mix(dim, hot, 0.2 + 0.8 * pulse))
        };
        let lit = sweep(doing.len(), frame / FPS);
        line.extend(
            doing
                .chars()
                .enumerate()
                .map(|(i, ch)| Cell::new(ch, mix(dim, hot, lit(i)))),
        );
        line
    }
    pub fn stage(
        &self,
        ui: Ui,
        width: usize,
        bar: ContextBar,
        origin: (usize, usize),
        frame: f64,
    ) -> [String; 4] {
        let f = frame - TRAVEL - WAIT;
        let impact = f - HIT;
        let pct = if frame >= RETURN {
            self.to
        } else {
            self.edge(f)
        };
        let n = origin.1.min(width.saturating_sub(18));
        let travel = (frame.min(TOTAL - frame) / TRAVEL).clamp(0., 1.);
        let ease = travel * travel * (3. - 2. * travel);
        let start = origin.0 as f64;
        let x = ((start + (10. - start) * ease).round_ties_even() as usize)
            .min(width.saturating_sub(n + 6));
        let (dim, accent, hot) = ui.animation_colors();
        let rule = if ui.light() {
            [180, 180, 174]
        } else {
            [85, 85, 92]
        };
        let blank = Cell::new(' ', dim);
        let mut rows = std::array::from_fn(|_| vec![blank; width]);
        let label = self.label(ui, frame, impact);
        let len = label.len().min(width);
        rows[1][..len].copy_from_slice(&label[..len]);
        if x >= 8 {
            for (cell, ch) in rows[2][x - 8..].iter_mut().zip("context".chars()) {
                cell.ch = ch;
            }
        }
        let light = self.light(f, pct, n as f64);
        light.bar(&mut rows[2][x..x + n], pct, bar, accent, rule);
        for (cell, ch) in rows[2]
            .iter_mut()
            .skip(x + n + 1)
            .zip(format!("{pct:3.0}%").chars())
        {
            *cell = Cell {
                bold: light.heat > 0.3,
                ..Cell::new(ch, mix(dim, hot, light.heat))
            };
        }
        if width > 0 && (0.0..33.).contains(&impact) {
            let tip = x as f64 + self.to / 100. * n as f64;
            sparks(&mut rows, impact, tip, len, rule, accent, hot);
            // Only frames 45 and 46 of Random(int(f)) cross half a column.
            let kick = match f as i32 {
                45 => -0.7299986739709095_f64,
                46 => 1.242457844647962,
                _ => 0.,
            };
            let shake = (kick * (-impact / 3.5).exp()).round_ties_even();
            for row in &mut rows {
                if shake > 0. {
                    row.rotate_right(1);
                    row[0] = blank;
                }
                if shake < 0. {
                    row.rotate_left(1);
                    row[width - 1] = blank;
                }
            }
        }
        rows.map(|row| render(ui, &row))
    }
}

#[derive(Default)]
struct Light {
    heat: f64,
    head: f64,
    trail: f64,
    freed: f64,
    glint: f64,
}
impl Light {
    fn bar(&self, cells: &mut [Cell], pct: f64, kind: ContextBar, accent: Rgb, rule: Rgb) {
        let block = matches!(kind, ContextBar::Block);
        let mut edge = pct / 100. * cells.len() as f64;
        if block && pct > 0.25 {
            edge = edge.max(0.125);
        }
        let count = if block {
            edge.ceil()
        } else {
            edge.round().max(if pct >= 0.5 { 1. } else { 0. })
        };
        let count = (count as usize).min(cells.len());
        for (i, cell) in cells.iter_mut().enumerate() {
            let k = i as f64;
            let d = k + 0.5 - edge;
            let toward = ((k + 0.5) / edge.max(1.)).min(1.);
            let mut fill = mix(accent, WHITE, self.heat * (0.2 + 0.65 * toward * toward));
            if i + 1 == count && self.head > 0.02 {
                fill = mix(fill, WHITE, self.head);
            }
            let mut track = rule;
            if d > 0. && self.trail > 0.5 && d < self.trail {
                track = mix(
                    rule,
                    mix(accent, WHITE, 0.55 + self.heat * 0.4),
                    (1. - d / self.trail).powf(1.1),
                );
            } else if d > 0. && k < self.freed {
                track = mix(
                    rule,
                    accent,
                    0.4 * (1. - d / ((self.freed - edge) * 0.7).max(2.)),
                );
            }
            let glint = self.glint * (1. - d.abs() / 4.);
            if glint > 0.05 {
                fill = mix(fill, WHITE, glint);
                if !block {
                    track = mix(track, WHITE, glint);
                }
            }
            *cell = if block {
                let eighths = ((edge - k).clamp(0., 1.) * 8.).round_ties_even() as usize;
                match eighths {
                    0 => Cell::new('█', track),
                    8 => Cell::new('█', fill),
                    _ => Cell {
                        bg: Some(track),
                        ..Cell::new([' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'][eighths], fill)
                    },
                }
            } else {
                Cell::new('━', if i < count { fill } else { track })
            };
        }
    }
}

fn sparks(
    rows: &mut [Vec<Cell>; 4],
    impact: f64,
    tip: f64,
    label: usize,
    rule: Rgb,
    accent: Rgb,
    hot: Rgb,
) {
    let mut brightness = vec![0.; 4 * rows[0].len()];
    for (vx, vy, life, delay) in SPARKS {
        let age = impact - delay;
        if age < 0.5 || age > life {
            continue;
        }
        for (lag, opacity) in [(0., 1.), (1., 0.5), (2., 0.22)] {
            let t = age - lag;
            if t < 0. {
                continue;
            }
            let k = (1. - 0.86_f64.powf(t)) / 0.14;
            let x = (tip + vx * k).trunc();
            let y = 2.5 + vy * k + 0.006 * t * t;
            if x < 0. || x >= rows[0].len() as f64 || !(0.0..4.).contains(&y) {
                continue;
            }
            let (col, row) = (x as usize, y as usize);
            let prev = &mut brightness[col * 4 + row];
            let cell = &mut rows[row][col];
            let light = (1. - age / life) * opacity;
            if light <= *prev || (row == 1 && col <= label) || (*prev == 0. && cell.ch != ' ') {
                continue;
            }
            *prev = light;
            let glyph = if y.fract() < 0.36 {
                '˙'
            } else if y.fract() < 0.64 {
                '·'
            } else {
                '.'
            };
            let color = mix(
                mix(rule, accent, 0.4),
                mix(accent, hot, light),
                0.3 + 0.7 * light,
            );
            *cell = Cell {
                bold: light > 0.7,
                ..Cell::new(glyph, color)
            };
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stage_uses_the_shortened_bar_and_animates_the_diamond() {
        let s = Slam::new(0.8, 0.2, true, "done".into());
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        for (frame, mark) in [(0., "◇"), (9., "◈"), (18., "◆")] {
            let [_, label, track, _] = s.stage(ui, 99, ContextBar::Wide, (51, 22), frame);
            assert!(clean(&label).contains(mark));
            let track = clean(&track);
            assert_eq!(track.matches('━').count(), 22);
            if frame == 0. {
                assert_eq!(track.find('━'), Some(51));
            }
        }
        let [_, label, track, sparks] = s.stage(ui, 99, ContextBar::Block, (51, 22), 120.);
        assert!(clean(&label).contains("done"));
        assert_eq!(
            clean(&track)
                .chars()
                .filter(|c| "▏▎▍▌▋▊▉█".contains(*c))
                .count(),
            22
        );
        assert!(!clean(&sparks).trim().is_empty());
    }
    #[test]
    fn freehand_block_trail_impact_and_sparks() {
        let s = Slam::new(0.78, 0.16, true, "done".into());
        let mut ui = Ui::new(crate::style::Theme::Dark);
        ui.live = true;
        let at = |frame| s.stage(ui, 80, ContextBar::Block, (50, 12), frame);
        let track = &at(111.)[2];
        assert_eq!(clean(track), "  context ██████▊█████  56%");
        assert!(track.contains("38;2;238;233;255") && track.contains("48;2;85;85;92"));
        for (frame, x) in [(114., 10), (115., 9), (116., 11), (117., 10)] {
            let track = clean(&at(frame)[2]);
            assert_eq!(track.chars().position(|c| c == '█'), Some(x));
        }
        assert_eq!(clean(&at(118.)[3]), "        ·˙·· ˙   ˙");
    }
    #[test]
    fn held_label_matches_the_edit_in_scrollback() {
        let mut ui = Ui::new(crate::style::Theme::Light);
        ui.live = true;
        let note = edit_note(7800, 1560, -1);
        assert_eq!(note, "7.8K → ≈1.6K tokens (-80%) · -1 image");
        let s = Slam::new(0.78, 0.156, false, note.clone());
        let label = |f| s.stage(ui, 100, ContextBar::Line, (60, 24), f)[1].clone();
        assert_eq!(clean(&label(0.)), " ◇ Loading your edited context");
        assert_eq!(
            clean(&label(RETURN - 1.)),
            format!(" ◆ You edited the context · {note}")
        );
        assert_eq!(label(RETURN - 1.), result(ui, false, &note));
    }

    #[test]
    fn keyframes_and_resize() {
        let s = Slam::new(0.8, 0.2, true, "done".into());
        assert_eq!(s.edge(0.), 80.);
        assert!(s.edge(30.) > 80.);
        assert_eq!(s.edge(HIT), 20.);
        assert!((s.edge(90.) - 20.).abs() < 0.001);
        for width in [26, 50, 79, 120] {
            for frame in [0., 20., 110., 114., 117., 210., 215.] {
                for line in s.stage(
                    Ui::new(Default::default()),
                    width,
                    ContextBar::Wide,
                    (45, 24),
                    frame,
                ) {
                    assert!(clean(&line).width() <= width);
                }
            }
        }
    }
}
