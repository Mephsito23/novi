//! Terminal-only diagrams. Keep the original Markdown for copying and export.
mod cards;
mod hybrid;
mod narrow;
mod workflow;
use super::{Accent, Dim, Ui, clean};
use mermaid_text::{Direction, RenderOptions, detect::DiagramKind, parser};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) fn fence(info: &str) -> bool {
    info.split_whitespace()
        .next()
        .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
}

// Both the stream and the final renderer must stop at the same paragraph boundary.
pub(super) struct Bare {
    kind: DiagramKind,
    depth: usize,
    gap: bool,
}

pub(super) fn header(line: &str) -> Option<Bare> {
    let mut words = line.trim_end().trim_end_matches(';').split_whitespace();
    let kind = match words.next()? {
        "flowchart" | "graph" if Direction::parse(words.next()?).is_some() => {
            DiagramKind::Flowchart
        }
        "classDiagram" => DiagramKind::Class,
        "sequenceDiagram" => DiagramKind::Sequence,
        _ => return None,
    };
    words.next().is_none().then_some(Bare {
        kind,
        depth: 0,
        gap: false,
    })
}

impl Bare {
    pub(super) fn row(&mut self, line: &str) -> bool {
        let s = line.trim();
        if s.is_empty() {
            self.gap = true;
            return self.kind != DiagramKind::Class;
        }
        if s.starts_with("%%") {
            return true;
        }
        if self.kind == DiagramKind::Sequence {
            return self.sequence_row(s);
        }
        let after_gap = std::mem::take(&mut self.gap) && self.depth == 0;
        let tail = s.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_');
        let has_id = tail.len() < s.len();
        let shaped = tail.starts_with(['[', '{', '(']);
        if self.kind == DiagramKind::Flowchart {
            if s.starts_with("subgraph ") {
                self.depth += 1;
                return true;
            }
            if s == "end" {
                return self.close();
            }
            if self.depth > 0
                && s.strip_prefix("direction ")
                    .and_then(Direction::parse)
                    .is_some()
            {
                return true;
            }
            // After a paragraph break, `class Foo:` and `run()` may start ordinary code.
            if after_gap {
                return has_id
                    && ["-->", "---", "==>", "-.->", "<-->"].iter().any(|arrow| {
                        tail.trim_start().starts_with(arrow) || shaped && tail.contains(arrow)
                    });
            }
        } else {
            if s == "}" || s.starts_with("class ") {
                return true;
            }
            if let Some(member) = s.strip_prefix(['+', '-', '#', '~']) {
                return member.starts_with(char::is_alphanumeric);
            }
        }
        has_id
            && (shaped
                || ["--", "==>", "-.", "..", "<|", "<--", "*--", "o--"]
                    .iter()
                    .any(|token| tail.trim_start().starts_with(token)))
    }

    fn sequence_row(&mut self, s: &str) -> bool {
        if let Some((from, _)) = s.split_once("->")
            && from.trim_end_matches('-').split_whitespace().count() == 1
        {
            return true;
        }
        let (head, rest) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
        let rest = rest.trim_start();
        match head.to_ascii_lowercase().as_str() {
            "participant" | "actor" | "activate" | "deactivate" => !rest.is_empty(),
            "autonumber" => true,
            "note" => {
                let rest = rest.to_ascii_lowercase();
                rest.contains(':')
                    && ["over ", "left of ", "right of "]
                        .iter()
                        .any(|p| rest.starts_with(p))
            }
            "box" | "loop" | "alt" | "opt" | "par" | "critical" | "break" | "rect" => {
                self.depth += 1;
                true
            }
            "else" | "and" | "option" => self.depth > 0,
            "end" if rest.is_empty() || rest.starts_with("%%") => self.close(),
            // Keep unsupported lifecycle commands in the source so parsing fails as a unit.
            "create" => rest.starts_with("participant ") || rest.starts_with("actor "),
            "destroy" => rest.split_whitespace().count() == 1,
            _ => false,
        }
    }

    fn close(&mut self) -> bool {
        if self.depth == 0 {
            return false;
        }
        self.depth -= 1;
        true
    }
}

pub(super) fn oversized(lines: usize, bytes: usize) -> bool {
    lines > 128 || bytes > 8192
}
pub(super) fn render(ui: Ui, lines: &[&str], width: usize) -> Option<Vec<String>> {
    // Bound layout work before allocating the routing grid for model-generated input.
    if oversized(lines.len(), lines.iter().map(|s| s.len()).sum()) {
        return None;
    }
    let source = lines.join("\n");
    let kind = mermaid_text::detect::detect(&source).ok()?;
    let opts = RenderOptions {
        max_width: Some(width),
        max_width_strict: true,
        ..Default::default()
    };
    std::panic::catch_unwind(|| {
        let output = match kind {
            DiagramKind::Flowchart | DiagramKind::State => {
                let graph = if kind == DiagramKind::State {
                    parser::state::parse(&source)
                } else {
                    parser::parse(&source)
                }
                .ok()?;
                if graph.edges.is_empty() || graph.nodes.len() > 64 || graph.edges.len() > 96 {
                    return None;
                }
                if kind == DiagramKind::State {
                    transitions(&graph)
                } else if let Some(rows) = workflow::layout(ui, &graph, width) {
                    return Some(rows);
                } else if graph.subgraphs.iter().any(|g| graph.node(&g.id).is_some()) {
                    // The router draws group endpoints as extra nodes named after their IDs.
                    narrow::groups(&graph)
                } else {
                    match mermaid_text::render_with_options(&source, &opts) {
                        Err(mermaid_text::Error::TooWide { .. }) => narrow::groups(&graph),
                        result => result.ok(),
                    }
                }
            }
            DiagramKind::Class => {
                let graph = parser::class::parse(&source).ok()?;
                if graph.classes.is_empty()
                    || graph.classes.len() > 64
                    || graph.relations.len() > 96
                {
                    return None;
                }
                cards::classes(graph, &source, width)
            }
            DiagramKind::Er => {
                let graph = parser::er::parse(&source).ok()?;
                if graph.entities.len() > 64 || graph.relationships.len() > 96 {
                    return None;
                }
                cards::entities(graph, width)
            }
            DiagramKind::Sequence => {
                let graph = parser::sequence::parse(&source).ok()?;
                if graph.participants.len() > 32 || graph.messages.len() > 96 {
                    return None;
                }
                let output =
                    compact_sequence(mermaid_text::render::sequence::render(&graph), width);
                if output.lines().any(|s| s.width() > width) {
                    narrow::sequence(&graph, width)
                } else {
                    Some(output)
                }
            }
            DiagramKind::Mindmap | DiagramKind::Pie => {
                mermaid_text::render_with_options(&source, &opts).ok()
            }
            _ => None,
        }?;
        let output = clean(&output);
        let mut rows: Vec<_> = output.lines().collect();
        if rows.iter().any(|s| s.width() > width) {
            return None;
        }
        if kind == DiagramKind::Flowchart {
            rows.dedup_by(|a, b| a == b && a.chars().all(|c| matches!(c, ' ' | '│')));
        }
        (!output.trim().is_empty()).then(|| draw(ui, &rows, kind))
    })
    .ok()?
}

// Keep display columns aligned across rows, including double-width node labels.
fn cells(line: &str) -> Vec<&str> {
    let mut cells = Vec::new();
    for g in line.graphemes(true) {
        cells.push(g);
        cells.extend(std::iter::repeat_n("", g.width().saturating_sub(1)));
    }
    cells
}

// Sequence layouts leave generous padding between lifelines. Remove only columns
// made entirely of spaces or straight segments, never a label or endpoint.
fn compact_sequence(output: String, width: usize) -> String {
    let natural = output.lines().map(|s| s.width()).max().unwrap_or(0);
    if natural <= width {
        return output;
    }
    let grid: Vec<_> = output.lines().map(cells).collect();
    if grid.iter().any(|row| row.len() > natural) {
        return output;
    }
    let mut keep = vec![true; natural];
    let mut remaining = natural - width;
    for (x, keep_col) in keep.iter_mut().enumerate().take(natural - 1).skip(1) {
        if grid.iter().all(|row| {
            row.get(x).is_none_or(|c| {
                matches!(*c, " " | "─" | "┄")
                    && row.get(x - 1) == Some(c)
                    && row.get(x + 1) == Some(c)
            })
        }) {
            *keep_col = false;
            remaining -= 1;
            if remaining == 0 {
                break;
            }
        }
    }
    grid.iter()
        .map(|row| {
            row.iter()
                .zip(&keep)
                .filter_map(|(&g, &k)| k.then_some(g))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// A routed state graph can hide labels on return edges. Keep one row per transition.
fn transitions(graph: &mermaid_text::Graph) -> Option<String> {
    if !graph.subgraphs.is_empty()
        || graph
            .nodes
            .iter()
            .any(|n| !graph.edges.iter().any(|e| e.from == n.id || e.to == n.id))
    {
        return None;
    }
    let label = |id: &str| {
        let node = graph.node(id)?;
        Some(if node.shape == mermaid_text::NodeShape::DoubleCircle {
            "◉"
        } else {
            node.label.as_str()
        })
    };
    let size = graph.nodes.iter().map(|node| node.label.width()).max()?;
    let mut rows = Vec::new();
    for edge in &graph.edges {
        let (from, to) = (label(&edge.from)?, label(&edge.to)?);
        let left = " ".repeat(size.saturating_sub(from.width()));
        let right = " ".repeat(size.saturating_sub(to.width()));
        let text = edge.label.as_deref().unwrap_or_default();
        rows.push(
            format!("{left}{from} ──▸ {to}{right}  {text}")
                .trim_end()
                .to_owned(),
        );
    }
    Some(rows.join("\n"))
}

// A wide edge label can mask the next vertical track. Move it across its own
// track only when both neighbouring rows confirm the obscured connection.
fn separate_label(row: &mut [&str], above: &[&str], below: &[&str]) {
    for x in 4..row.len().saturating_sub(1) {
        if row[x].width() == 2
            && row[x - 1] == "│"
            && row[x - 4..x - 1] == [" "; 3]
            && row.get(x + 2).is_none_or(|c| *c == " ")
            && above.get(x - 1..=x) == Some(&["│", "│"][..])
            && below.get(x - 1..=x) == Some(&["│", "│"][..])
        {
            row[x - 4] = row[x];
            row[x - 3] = "";
            row[x] = "│";
            row[x + 1] = " ";
        }
    }
}

fn draw(ui: Ui, rows: &[&str], kind: DiagramKind) -> Vec<String> {
    let mut grid = rows.iter().map(|s| cells(s)).peekable();
    let mut out = Vec::with_capacity(rows.len());
    let mut above = Vec::new();
    while let Some(mut row) = grid.next() {
        let below = grid.peek().map_or(&[][..], Vec::as_slice);
        if kind == DiagramKind::Flowchart {
            separate_label(&mut row, &above, below);
        }
        let mut bottom = None;
        for x in 0..row.len() {
            let prev = x.checked_sub(1).map(|i| row[i]);
            let next = row.get(x + 1).copied();
            // Slanted corners don't meet horizontal box-drawing strokes in terminal fonts.
            row[x] = match (prev, row[x], next) {
                (_, "(", _) if below.get(x) == Some(&"╰") => "│",
                (_, ")", _) if below.get(x) == Some(&"╯") => "│",
                (_, "╱", Some("─")) => "╭",
                (Some("─"), "╲", _) => "╮",
                (_, "╲", Some("─")) => "╰",
                (Some("─"), "╱", _) => "╯",
                (Some("├"), "└", Some("─")) => "─",
                _ => row[x],
            };
            match row[x] {
                "└" | "╰" => bottom = Some(x + 1),
                "─" => (),
                "┘" | "╯" => {
                    // Only connect outgoing lines to a closed bottom border, not a passing edge.
                    if let Some(start) = bottom.take() {
                        for (cell, &link) in row[start..x].iter_mut().zip(below.iter().skip(start))
                        {
                            if matches!(link, "│" | "└" | "┘") {
                                *cell = "┬";
                            }
                        }
                    }
                }
                _ => bottom = None,
            }
        }
        let rule = |s: &str| s.starts_with(|c| ('─'..='╿').contains(&c));
        let mut line = String::new();
        for run in row.chunk_by(|a, b| rule(a) && rule(b) || a == b && matches!(*a, "█" | "░"))
        {
            match run[0] {
                arrow @ ("▾" | "▴" | "◂" | "▸" | "↻" | "△" | "◆" | "◇") => {
                    line += &ui.paint(Accent, arrow)
                }
                "█" => line += &ui.paint(Accent, &run.concat()),
                "░" => line += &ui.paint(Dim, &run.concat()),
                s if rule(s) => line += &ui.paint(Dim, &run.concat()),
                text => line += text,
            }
        }
        out.push(line);
        above = row;
    }
    out
}
