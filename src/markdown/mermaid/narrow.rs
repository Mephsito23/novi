//! Compact layouts for diagrams that do not fit even after removing padding.
use mermaid_text::{EdgeEndpoint, EdgeStyle, Graph, MessageStyle, SequenceDiagram};
use unicode_width::UnicodeWidthStr;

// Show outgoing edges under their source group. References across groups can put
// a node in multiple parser lists; keep it in the first group that mentions it.
pub(super) fn groups(graph: &Graph) -> Option<String> {
    if graph.subgraphs.is_empty()
        || graph.edges.iter().any(|e| {
            e.start != EdgeEndpoint::None
                || e.end != EdgeEndpoint::Arrow
                || e.style != EdgeStyle::Solid
        })
    {
        return None;
    }
    let groups = &graph.subgraphs;
    let mut names = std::collections::HashMap::new();
    for g in groups {
        if names.insert(&g.id, g.label.trim_matches('"')).is_some() {
            return None;
        }
    }
    for node in &graph.nodes {
        names.entry(&node.id).or_insert(&node.label);
    }
    let label = |id: &String| {
        let &name = names.get(id)?;
        Some(
            if names
                .iter()
                .any(|(&other, &text)| other != id && text == name)
            {
                format!("{name} ({id})")
            } else {
                name.to_owned()
            },
        )
    };
    let group = |id: &String| {
        groups
            .iter()
            .position(|g| g.node_ids.contains(id))
            .unwrap_or(groups.len())
    };
    let mut rows = Vec::new();
    // Groups are in declaration order. Close ancestors before the next sibling,
    // then close the last group before drawing ungrouped nodes.
    let mut parents: Vec<&[String]> = Vec::new();
    for index in 0..=groups.len() {
        let next = groups.get(index);
        while let Some(parent) = parents.last() {
            if next.is_some_and(|g| parent.contains(&g.id)) {
                break;
            }
            parents.pop();
            rows.push(format!("{}╰─", "│  ".repeat(parents.len())));
        }
        if let Some(g) = next {
            rows.push(format!(
                "{}╭─ {}",
                "│  ".repeat(parents.len()),
                label(&g.id)?
            ));
            parents.push(&g.subgraph_ids);
        }
        let prefix = "│  ".repeat(parents.len());
        for node in graph.nodes.iter().filter(|n| group(&n.id) == index) {
            let before = rows.len();
            let from = label(&node.id)?;
            for edge in graph.edges.iter().filter(|e| e.from == node.id) {
                let to = label(&edge.to)?;
                let text = edge.label.as_deref().unwrap_or_default();
                let mut left = from.split('\n');
                let mut right = to.split('\n');
                let first = left.next()?;
                let target = right.next()?;
                rows.push(
                    format!("{prefix}{first} ──▸ {target}  {text}")
                        .trim_end()
                        .to_owned(),
                );
                rows.extend(left.map(|line| format!("{prefix}  {line}")));
                rows.extend(
                    right.map(|line| format!("{prefix}{}{line}", " ".repeat(first.width() + 5))),
                );
            }
            // Show a sink separately only to establish group membership or if isolated.
            if rows.len() == before
                && !groups.iter().any(|g| g.id == node.id)
                && !graph
                    .edges
                    .iter()
                    .any(|e| e.to == node.id && (next.is_none() || group(&e.from) == index))
            {
                rows.extend(from.lines().map(|line| format!("{prefix}{line}")));
            }
        }
    }
    Some(rows.join("\n"))
}

// Keep the lifelines, but place message text beside them rather than between them.
pub(super) fn sequence(graph: &SequenceDiagram, width: usize) -> Option<String> {
    if !graph.notes.is_empty()
        || !graph.activations.is_empty()
        || !graph.blocks.is_empty()
        || !graph.autonumber_changes.is_empty()
        || !graph.participant_groups.is_empty()
    {
        return None;
    }
    let people = &graph.participants;
    let step = people.iter().map(|p| p.id.width()).max()?.max(2) + 2;
    if step * people.len() > width {
        return None;
    }
    let mut rows = Vec::new();
    let mut header = String::new();
    for person in people {
        let id = &person.id;
        if id != &person.label {
            rows.push(format!("{id}  {}", person.label));
        }
        header += id;
        header += &" ".repeat(step - id.width());
    }
    rows.push(header.trim_end().to_owned());
    let column = |id: &str| people.iter().position(|p| p.id == id).map(|i| i * step);
    for msg in &graph.messages {
        let from = column(&msg.from)?;
        let to = column(&msg.to)?;
        let stroke = match msg.style {
            MessageStyle::SolidArrow => "─",
            MessageStyle::DashedArrow => "┄",
            _ => return None,
        };
        let mut row = vec![" "; step * people.len()];
        for x in (0..row.len()).step_by(step) {
            row[x] = "┆";
        }
        if from == to {
            row[from] = "↻";
            row[from + 1] = stroke;
        } else {
            row[from.min(to)..from.max(to)].fill(stroke);
            row[from] = if from < to { "├" } else { "┤" };
            row[to] = if from < to { "▸" } else { "◂" };
        }
        rows.push(row.concat() + &msg.text);
    }
    Some(rows.join("\n"))
}
