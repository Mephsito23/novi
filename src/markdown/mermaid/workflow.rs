//! Top-down workflows with a single main path. Use numbered jumps when the rails do not fit.
use super::hybrid;
use crate::style::{
    Tone::{Accent, Bold, Dim},
    Ui, clean,
};
use mermaid_text::{Direction, EdgeEndpoint, EdgeStyle, Graph, NodeShape};
use unicode_width::UnicodeWidthStr;

pub(super) fn layout(ui: Ui, graph: &Graph, width: usize) -> Option<Vec<String>> {
    let decisions = graph.nodes.iter().any(|n| n.shape == NodeShape::Diamond);
    if graph.direction != Direction::TopToBottom
        || (!decisions && graph.nodes.len() < 8)
        || !graph.subgraphs.is_empty()
        || graph.nodes.iter().any(|n| {
            !matches!(
                n.shape,
                NodeShape::Rectangle | NodeShape::Diamond | NodeShape::Rounded | NodeShape::Stadium
            )
        })
        || graph.edges.iter().any(|e| {
            e.start != EdgeEndpoint::None
                || e.end != EdgeEndpoint::Arrow
                || e.style != EdgeStyle::Solid
        })
    {
        return None;
    }

    let outgoing = |id| graph.edges.iter().filter(move |e| e.from.as_str() == id);
    let entry = graph
        .nodes
        .iter()
        .find(|n| !graph.edges.iter().any(|e| e.to == n.id))
        .or_else(|| graph.nodes.first())?;
    // Visit the first unvisited branch next. Do not imply an order between parallel tasks.
    let mut order = Vec::new();
    let mut stack = vec![entry.id.as_str()];
    while let Some(id) = stack.pop() {
        if order.contains(&id) {
            continue;
        }
        if graph.node(id)?.shape != NodeShape::Diamond
            && outgoing(id).filter(|e| e.label.is_none()).count() > 1
        {
            return None;
        }
        order.push(id);
        stack.extend(outgoing(id).rev().map(|e| e.to.as_str()));
    }
    if order.len() != graph.nodes.len() {
        return None;
    }

    if decisions && let Some(rows) = hybrid::draw(ui, graph, &order, width) {
        return Some(rows);
    }
    if order.len() < 8 {
        return None;
    }
    let mut rows = Vec::new();
    for (i, &id) in order.iter().enumerate() {
        let node = graph.node(id)?;
        let symbol = match node.shape {
            NodeShape::Diamond => "◇",
            _ if outgoing(id).next().is_none() => "◉",
            _ => "●",
        };
        let number = ui.paint(Dim, &format!("{:02}", i + 1));
        let marker = ui.paint(Accent, symbol);
        let title = clean(&node.label);
        for (line, text) in title.split('\n').enumerate() {
            let mut row = if line == 0 {
                format!("{number}  {marker}  ")
            } else {
                "       ".to_owned()
            };
            if symbol == "●" {
                row += text;
            } else {
                row += &ui.paint(Bold, text);
            }
            rows.push(row);
        }

        let mut down = None;
        let mut jumps = Vec::new();
        for edge in outgoing(id) {
            let target = order.iter().position(|&other| other == edge.to)?;
            let text = clean(edge.label.as_deref().unwrap_or_default());
            if text.contains('\n') {
                return None;
            }
            if target == i + 1 && down.is_none() {
                down = Some(text);
                continue;
            }
            let arrow = if target <= i { "↶" } else { "▸" };
            let mut jump = String::new();
            if !text.is_empty() {
                jump += &format!(" {text} {}", ui.paint(Dim, "──"));
            }
            jump += &ui.paint(Accent, &format!("{arrow} {:02}", target + 1));
            // The destination number is sufficient when repeating its title would wrap.
            let title = clean(&graph.node(&edge.to)?.label);
            if !title.contains('\n') && 8 + clean(&jump).width() + title.width() <= width {
                jump += "  ";
                jump += &ui.paint(Dim, &title);
            }
            jumps.push(jump);
        }
        for (j, jump) in jumps.iter().enumerate() {
            let joint = if down.is_none() && j + 1 == jumps.len() {
                "╰─"
            } else {
                "├─"
            };
            rows.push(format!("    {}{jump}", ui.paint(Dim, joint)));
        }
        match down.as_deref() {
            Some("") => rows.push(ui.paint(Dim, "    │")),
            Some(text) => rows.push(format!("    {}  {text}", ui.paint(Accent, "▾"))),
            None if i + 1 < order.len() => rows.push(String::new()),
            None => (),
        }
    }
    rows.iter()
        .all(|s| clean(s).width() <= width)
        .then_some(rows)
}
