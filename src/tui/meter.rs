//! Context animation timing and edge curve from FreeHand meter.py (MIT).
use super::*;
use crate::ui::ContextBar;
const TRAVEL: f64 = 10.;
const WAIT: f64 = 60.;
const HIT: f64 = 44.;
const RETURN: f64 = 205.;
const TOTAL: f64 = RETURN + TRAVEL;
pub(super) struct Slam {
    start: Instant,
    from: f64,
    to: f64,
    doing: &'static str,
    note: String,
}
impl Slam {
    pub fn new(from: f64, to: f64, doing: &'static str, note: String) -> Self {
        Self {
            start: Instant::now(),
            from: from.clamp(0., 1.),
            to: to.clamp(0., 1.),
            doing,
            note,
        }
    }
    pub fn frame(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 30.
    }
    pub fn done(&self) -> bool {
        self.frame() >= TOTAL
    }
    fn edge(&self, f: f64) -> f64 {
        let pull = 0.025_f64.min((1. - self.from) / 2.);
        if f < 16. {
            self.from
        } else if f < 30. {
            self.from + pull * (1. - (1. - (f - 16.) / 14.).powi(3))
        } else if f < HIT {
            self.from + pull + (self.to - self.from - pull) * ((f - 30.) / 14.).powi(4)
        } else {
            let t = f - HIT;
            (self.to + 0.026 * (-t / 5.).exp() * (t * 0.8).sin()).clamp(0., 1.)
        }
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
        let ratio = self.edge(f);
        let n = origin.1.min(width.saturating_sub(18));
        let travel = (frame.min(TOTAL - frame) / TRAVEL).clamp(0., 1.);
        let ease = travel * travel * (3. - 2. * travel);
        let start = origin.0.min(width.saturating_sub(n + 5)) as f64;
        let x = (start + (10. - start) * ease).round() as usize;
        let shake = if (0.0..6.0).contains(&impact) {
            if (impact as usize).is_multiple_of(2) {
                1
            } else {
                -1
            }
        } else {
            0
        };
        let x = x.saturating_add_signed(shake);
        let tip = x as f64 + n as f64 * self.to;
        let sparks = |side: f64| {
            let mut row = vec![(0., ' '); width];
            if (0.0..30.0).contains(&impact) {
                for k in 0..24 {
                    let angle = k as f64 * 2.4;
                    let t = impact - (k % 4) as f64;
                    let life = 15. + (k % 15) as f64;
                    for (lag, opacity) in [(0., 1.), (1., 0.5), (2., 0.22)] {
                        if t < lag || t > life {
                            continue;
                        }
                        let u = t - lag;
                        let distance = (1. - 0.86_f64.powf(u)) / 0.14;
                        let y = angle.sin() * distance * 0.32 + 0.006 * u * u;
                        if (y - side).abs() >= 0.55 {
                            continue;
                        }
                        let col = (tip + angle.cos() * distance * 1.8).round();
                        if col >= 0. && col < width as f64 {
                            let cell = &mut row[col as usize];
                            let light = (1. - t / life) * opacity;
                            if cell.0 < light {
                                *cell = (
                                    light,
                                    if y < side - 0.15 {
                                        '˙'
                                    } else if y > side + 0.15 {
                                        '.'
                                    } else {
                                        '·'
                                    },
                                );
                            }
                        }
                    }
                }
            }
            let mut out = String::new();
            for (light, ch) in row {
                if ch == ' ' {
                    out.push(ch);
                } else if light > 0.5 {
                    out += &ui.flash(&ch.to_string(), 2. * light - 1.);
                } else {
                    out += &ui.tint(&ch.to_string(), 2. * light);
                }
            }
            out.truncate(out.trim_end().len());
            out
        };
        let indent = 1usize.saturating_add_signed(shake);
        let label = if f < HIT {
            let pulse = 0.5 - 0.5 * (frame * std::f64::consts::TAU / 36.).cos();
            let mark = ["◇", "◈", "◆"][(pulse * 3.).min(2.) as usize];
            format!(
                "{}{} {}",
                " ".repeat(indent),
                ui.glint(mark, 0.2 + 0.8 * pulse),
                shimmer(
                    ui,
                    &fit(self.doing, width.saturating_sub(indent + 2)),
                    Duration::from_secs_f64(frame / 30.)
                )
            )
        } else {
            format!(
                "{}{} {}",
                " ".repeat(indent),
                ui.flash("◆", (-impact / 4.).exp()),
                ui.paint(Bold, &fit(&self.note, width.saturating_sub(indent + 2)))
            )
        };
        let mut track = " ".repeat(x.saturating_sub(8)) + &ui.paint(Dim, "context ");
        let speed = (self.edge(f - 1.) - ratio).abs() * n as f64;
        if (16.0..82.0).contains(&f) {
            // The moving edge lights the cells it vacates. The impact flash fades
            // faster than the residual colour, including on a growing meter.
            let block = matches!(bar, ContextBar::Block);
            let glyph = if block { "█" } else { "━" };
            let edge = ratio * n as f64;
            let heat = if impact >= 0. {
                (-impact / 10.).exp()
            } else {
                (speed / 3.).min(1.)
            };
            for i in 0..n {
                let d = i as f64 + 0.5 - edge;
                let flash = if impact >= 0. {
                    (-impact / 2.2).exp() * (1. - d.abs() / 4.).max(0.)
                } else {
                    0.
                };
                if d <= 0. || flash > 0.04 {
                    track += &ui.flash(glyph, flash.max(heat / (1. + d.abs())));
                } else if impact < 0. && d < speed * 2. {
                    track += &ui.flash(glyph, 1. - d / (speed * 2.));
                } else if impact < 0. && f >= 30. && (i as f64) < self.from * n as f64 {
                    track += &ui.tint(glyph, 0.35 / (1. + d / 5.));
                } else {
                    track += &ui.paint(Rule, glyph);
                }
            }
        } else {
            track += &bar.draw(ui, n, ratio);
        }
        track += &ui.glint(
            &format!(" {:3.0}%", ratio * 100.),
            (-impact.abs() / 6.).exp(),
        );
        [sparks(-2.), label, track, sparks(1.)]
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stage_uses_the_shortened_bar_and_animates_the_diamond() {
        let s = Slam::new(0.8, 0.2, "editing", "done".into());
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
        assert_eq!(clean(&track).matches('█').count(), 22);
        assert!(!clean(&sparks).trim().is_empty());
    }
    #[test]
    fn freehand_block_trail_impact_and_sparks() {
        let s = Slam::new(0.78, 0.16, "editing", "done".into());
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
    fn keyframes_and_resize() {
        let s = Slam::new(0.8, 0.2, "editing", "done".into());
        assert_eq!(s.edge(0.), 0.8);
        assert!(s.edge(30.) > 0.8);
        assert_eq!(s.edge(HIT), 0.2);
        assert!((s.edge(90.) - 0.2).abs() < 0.0001);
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
