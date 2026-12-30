//! Keep labels in terminal cells. Only the four diagonal strokes need a 2×4 dot grid.
use crate::style::{
    Tone::{Accent, Bold, Code, Dim, Success, Warn},
    Ui, clean,
};
use mermaid_text::{Graph, NodeShape};
use unicode_width::UnicodeWidthStr;

fn centered(text: &str, width: usize) -> String {
    let pad = width - text.width();
    format!("{}{text}{}", " ".repeat(pad / 2), " ".repeat(pad - pad / 2))
}

fn wrap_title(line: &str, width: usize) -> Vec<String> {
    if line.width() > width {
        for (i, mark) in line.match_indices(['、', '，', ',']) {
            let (a, b) = line.split_at(i + mark.len());
            if a.width() <= width && b.width() <= width {
                return vec![a.to_owned(), b.trim_start().to_owned()];
            }
        }
    }
    crate::tui::wrap(line, width)
}

fn diamond(ui: Ui, text: &str, width: usize) -> Option<Vec<String>> {
    const DOT: [[u8; 2]; 4] = [[1, 8], [2, 16], [4, 32], [64, 128]];
    let mut dots = vec![vec![0u8; width]; 5];
    // Mirror one slope about both axes so every corner meets its opposite exactly.
    for x in 0..width {
        let y = 9 - (9 * x + width / 2) / (width - 1);
        for px in [x, 2 * width - 1 - x] {
            for py in [y, 19 - y] {
                dots[py / 4][px / 2] |= DOT[py % 4][px % 2];
            }
        }
    }
    let edge = dots[2].iter().take_while(|&&v| v != 0).count();
    if text.width() + 2 * edge >= width {
        return None;
    }
    let stroke = |cells: &[u8]| {
        let line: String = cells
            .iter()
            .map(|&v| {
                if v == 0 {
                    ' '
                } else {
                    char::from_u32(0x2800 + u32::from(v)).unwrap_or(' ')
                }
            })
            .collect();
        let ink = line.trim_end();
        ui.paint(Warn, ink) + &line[ink.len()..]
    };
    let mut rows: Vec<_> = dots.iter().map(|r| stroke(r)).collect();
    rows[2] = stroke(&dots[2][..edge])
        + &ui.paint(Bold, &centered(text, width - edge * 2))
        + &stroke(&dots[2][width - edge..]);
    Some(rows)
}

// Branches sharing a destination use one rail and a single arrowhead.
struct Rail {
    target: usize,
    arms: Vec<(usize, String)>,
}

impl Rail {
    fn bounds(&self) -> (usize, usize) {
        self.arms
            .iter()
            .fold((self.target, self.target), |(a, b), &(i, _)| {
                (a.min(i), b.max(i))
            })
    }

    fn width(&self, compact: bool) -> usize {
        let label = self.arms.iter().map(|(_, s)| s.width()).max().unwrap_or(0);
        1 + (label + if compact { 2 } else { 4 }).max(4)
    }

    fn place(&self, ui: Ui, side: &mut [String], left: bool, compact: bool, centers: &[usize]) {
        let (first, last) = self.bounds();
        let (top, bottom) = (centers[first], centers[last]);
        let span = self.width(compact) - 1;
        for (y, row) in side.iter_mut().enumerate().take(bottom + 1).skip(top) {
            let joint = match (left, y == top, y == bottom) {
                (true, true, _) => "╭",
                (true, _, true) => "╰",
                (false, true, _) => "╮",
                (false, _, true) => "╯",
                (true, _, _) => "├",
                (false, _, _) => "┤",
            };
            let arm = if y == centers[self.target] {
                let line = ui.paint(Code, &"─".repeat(span - 1));
                if left {
                    line + &ui.paint(Accent, "▸")
                } else {
                    ui.paint(Accent, "◂") + &line
                }
            } else if let Some((_, label)) = self.arms.iter().find(|(at, _)| centers[*at] == y) {
                if label.is_empty() {
                    ui.paint(Code, &"─".repeat(span))
                } else {
                    let text = if compact {
                        label.clone()
                    } else {
                        format!(" {label} ")
                    };
                    let extra = span - text.width();
                    ui.paint(Code, &"─".repeat(extra / 2))
                        + &text
                        + &ui.paint(Code, &"─".repeat(extra - extra / 2))
                }
            } else {
                *row = if left {
                    ui.paint(Code, "│") + &" ".repeat(span)
                } else {
                    " ".repeat(span) + &ui.paint(Code, "│")
                };
                continue;
            };
            let corner = ui.paint(Code, joint);
            *row = if left { corner + &arm } else { arm + &corner };
        }
    }
}

pub(super) fn draw(ui: Ui, graph: &Graph, order: &[&str], width: usize) -> Option<Vec<String>> {
    let nodes = order
        .iter()
        .map(|id| graph.node(id))
        .collect::<Option<Vec<_>>>()?;
    let preferred = nodes
        .iter()
        .map(|n| n.label.width() + if n.shape == NodeShape::Diamond { 10 } else { 4 })
        .max()?
        .max(17)
        | 1;
    let mut down = vec![None; nodes.len()];
    let mut rails: Vec<Rail> = Vec::new();
    for edge in &graph.edges {
        let from = order.iter().position(|&id| id == edge.from)?;
        let to = order.iter().position(|&id| id == edge.to)?;
        let label = clean(edge.label.as_deref().unwrap_or_default());
        if label.contains('\n') || from == to {
            return None;
        }
        if to == from + 1 && down[from].is_none() {
            down[from] = Some(label);
        } else if let Some(rail) = rails.iter_mut().find(|r| r.target == to) {
            if rail.arms.iter().any(|(i, _)| *i == from) {
                return None;
            }
            rail.arms.push((from, label));
        } else {
            rails.push(Rail {
                target: to,
                arms: vec![(from, label)],
            });
        }
    }
    // Assign intervals before wrapping. Wrapping changes row numbers, never node order.
    rails.sort_by_key(|r| std::cmp::Reverse(r.bounds().1));
    let mut sides: [Vec<Rail>; 2] = Default::default();
    for rail in rails {
        let end = rail.bounds().1;
        let side = sides
            .iter_mut()
            .find(|s| s.last().is_none_or(|r| end < r.bounds().0))?;
        side.push(rail);
    }
    // Leave the short, local branches on the right when there is a longer return path.
    if !sides[1].is_empty() && sides[0].len() < sides[1].len() {
        sides.swap(0, 1);
    }
    let widths = |compact| {
        sides
            .each_ref()
            .map(|side| side.iter().map(|r| r.width(compact)).max().unwrap_or(0))
    };
    let compact = preferred + widths(false).iter().sum::<usize>() > width;
    let [right_width, left_width] = widths(compact);
    let room = width.checked_sub(left_width + right_width)?;
    if room < 13 {
        return None;
    }
    let size = preferred.min((room - 1) | 1);
    let indent = left_width + ((room - size) / 2).min(4);
    let mut centers = Vec::new();
    let mut titles = Vec::new();
    let mut height = 0;
    for node in &nodes {
        let title = clean(&node.label);
        let lines: Vec<_> = title
            .split('\n')
            .flat_map(|line| wrap_title(line, size - 4))
            .collect();
        let decision = node.shape == NodeShape::Diamond;
        if (decision && lines.len() != 1) || !(1..=3).contains(&lines.len()) {
            return None;
        }
        centers.push(height + if decision { 2 } else { 1 + lines.len() / 2 });
        height += if decision { 6 } else { 3 + lines.len() };
        titles.push(lines);
    }
    let mut left = vec![String::new(); height];
    let mut right = left.clone();
    for rail in &sides[0] {
        rail.place(ui, &mut right, false, compact, &centers);
    }
    for rail in &sides[1] {
        rail.place(ui, &mut left, true, compact, &centers);
    }
    let half = size / 2;
    let bar = "─".repeat(half - 1);
    let mut rows = Vec::new();
    for (i, node) in nodes.iter().enumerate() {
        if node.shape == NodeShape::Diamond {
            rows.extend(diamond(ui, &titles[i][0], size)?);
        } else {
            let finished = !graph.edges.iter().any(|e| e.from == node.id);
            let rounded = i == 0 || finished || node.shape != NodeShape::Rectangle;
            let tone = if finished {
                Success
            } else if i == 0 {
                Accent
            } else {
                Dim
            };
            let [tl, tr, bl, br] = if rounded {
                ['╭', '╮', '╰', '╯']
            } else {
                ['┌', '┐', '└', '┘']
            };
            let port = if down[i].is_some() { '┬' } else { '─' };
            rows.push(ui.paint(tone, &format!("{tl}{bar}─{bar}{tr}")));
            for title in &titles[i] {
                let y = rows.len();
                let l = if clean(&left[y]).ends_with('─') {
                    "┤"
                } else {
                    "│"
                };
                let r = if clean(&right[y]).starts_with('─') {
                    "├"
                } else {
                    "│"
                };
                rows.push(ui.paint(tone, l) + &centered(title, size - 2) + &ui.paint(tone, r));
            }
            rows.push(ui.paint(tone, &format!("{bl}{bar}{port}{bar}{br}")));
        }
        if i + 1 < nodes.len() {
            let mut gap = String::new();
            if let Some(label) = &down[i] {
                gap = " ".repeat(half) + &ui.paint(Accent, "▾");
                if !label.is_empty() {
                    gap += &format!(" {label}");
                }
            }
            gap += &" ".repeat(size.checked_sub(clean(&gap).width())?);
            rows.push(gap);
        }
    }
    for (y, row) in rows.iter_mut().enumerate() {
        let pad = indent - clean(&left[y]).width();
        *row = " ".repeat(pad) + &left[y] + row + &right[y];
        row.truncate(row.trim_end().len());
    }
    Some(rows)
}
