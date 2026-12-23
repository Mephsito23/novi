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
    pub fn stage(&self, ui: Ui, width: usize, bar: ContextBar, frame: f64) -> [String; 4] {
        let f = frame - TRAVEL - WAIT;
        let impact = f - HIT;
        let ratio = self.edge(f);
        let n = bar.width(width + 1).max(8).min(width.saturating_sub(18));
        let travel = (frame.min(TOTAL - frame) / TRAVEL).clamp(0., 1.);
        let ease = travel * travel * (3. - 2. * travel);
        let origin = width.saturating_sub(n + 16) as f64;
        let mut x = (origin + (10. - origin) * ease).round() as usize;
        if (0.0..5.0).contains(&impact) {
            x += usize::from((impact as usize).is_multiple_of(2));
        }
        let tip = x + (n as f64 * ratio).round() as usize;
        let sparks = |side: f64| {
            let mut row = vec![' '; width];
            if (0.0..30.0).contains(&impact) {
                for k in 0..24 {
                    let angle = k as f64 * 2.4;
                    let t = impact - (k % 4) as f64;
                    if t < 0. || t > 15. + (k % 15) as f64 {
                        continue;
                    }
                    let distance = (1. - 0.86_f64.powf(t)) / 0.14;
                    let y = angle.sin() * distance * 0.32 + 0.006 * t * t;
                    if (y - side).abs() < 0.62 {
                        let col = (tip as f64 + angle.cos() * distance * 1.8).round();
                        if col >= 0. && col < width as f64 {
                            row[col as usize] = if t < 9. { '˙' } else { '·' };
                        }
                    }
                }
            }
            ui.paint(
                if impact < 10. { Accent } else { Dim },
                &row.into_iter().collect::<String>(),
            )
        };
        let label = if f < HIT {
            let pulse = ui.tint("◆", 0.5 + 0.5 * (frame * std::f64::consts::TAU / 36.).sin());
            format!(
                " {} {}",
                pulse,
                shimmer(
                    ui,
                    &fit(self.doing, width.saturating_sub(4)),
                    self.start.elapsed()
                )
            )
        } else {
            ui.paint(Bold, &fit(&format!(" ◆ {}", self.note), width))
        };
        let mut track = " ".repeat(x.saturating_sub(8)) + &ui.paint(Dim, "context ");
        let glow = (self.edge(f - 1.) - ratio).abs() * n as f64;
        if glow > 0.25 || (0.0..7.0).contains(&impact) {
            let fill = (n as f64 * ratio).round() as usize;
            track += &bar.draw(ui, fill.saturating_sub(1), 1.);
            if fill > 0 {
                track += &ui.paint(Bold, "━");
            }
            let trail = (glow.ceil() as usize).min(n - fill);
            for i in 0..trail {
                track += &ui.tint("━", 1. - i as f64 / trail as f64);
            }
            track += &ui.paint(Rule, &"━".repeat(n - fill - trail));
        } else {
            track += &bar.draw(ui, n, ratio);
        }
        track += &ui.paint(
            if impact.abs() < 6. { Bold } else { Dim },
            &format!(" {:3.0}%", ratio * 100.),
        );
        [sparks(-2.), label, track, sparks(1.)]
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keyframes_and_resize() {
        let s = Slam::new(0.8, 0.2, "editing", "done".into());
        assert_eq!(s.edge(0.), 0.8);
        assert!(s.edge(30.) > 0.8);
        assert_eq!(s.edge(HIT), 0.2);
        assert!((s.edge(90.) - 0.2).abs() < 0.0001);
        for width in [26, 50, 79, 120] {
            for frame in [0., 20., 110., 114., 117., 210., 215.] {
                for line in s.stage(Ui::new(Default::default()), width, ContextBar::Wide, frame) {
                    assert!(clean(&line).width() <= width);
                }
            }
        }
    }
}
