//! Lay out complete UML/ER cards before drawing connectors between subtrees.
use mermaid_text::{Cardinality, ClassDiagram, ErDiagram, RelKind, render};
use unicode_width::UnicodeWidthStr;

struct Link {
    parent: usize,
    child: usize,
    top: char,
    bottom: char,
    label: String,
    dashed: bool,
}

pub(super) fn classes(graph: ClassDiagram, source: &str, width: usize) -> Option<String> {
    use RelKind::*;
    let mut links = Vec::new();
    // The parser retains declaration order but folds both arrow directions into one kind.
    let mut statements = source.lines();
    for rel in &graph.relations {
        if rel.from_multiplicity.is_some() || rel.to_multiplicity.is_some() {
            return None;
        }
        let marker = statements.find_map(|line| {
            let mut parts = line.split_whitespace();
            let (left, arrow, right) = (parts.next()?, parts.next()?, parts.next()?);
            (left == rel.from && right == rel.to).then_some(arrow)
        })?;
        let mut parent = graph.class_index(&rel.from)?;
        let mut child = graph.class_index(&rel.to)?;
        if matches!(marker, "--|>" | "..|>" | "--*" | "--o" | "<--" | "<..") {
            std::mem::swap(&mut parent, &mut child);
        }
        let (top, bottom) = match rel.kind {
            Inheritance | Realization => ('△', '│'),
            Composition => ('◆', '│'),
            Aggregation => ('◇', '│'),
            AssociationDirected | Dependency => ('│', '▾'),
            AssociationPlain => ('│', '│'),
        };
        links.push(Link {
            parent,
            child,
            top,
            bottom,
            label: rel.label.clone().unwrap_or_default(),
            dashed: rel.kind.is_dashed(),
        });
    }
    let boxes = graph
        .classes
        .into_iter()
        .map(|class| {
            render::class::render(
                &ClassDiagram {
                    classes: vec![class],
                    relations: vec![],
                },
                None,
            )
        })
        .collect();
    layout(boxes, links, width)
}

pub(super) fn entities(graph: ErDiagram, width: usize) -> Option<String> {
    let count = |n| match n {
        Cardinality::ExactlyOne => "1",
        Cardinality::ZeroOrOne => "0..1",
        Cardinality::OneOrMany => "1..*",
        Cardinality::ZeroOrMany => "0..*",
    };
    let mut links = Vec::new();
    for rel in &graph.relationships {
        let from = count(rel.from_cardinality);
        let to = count(rel.to_cardinality);
        let name = rel.label.as_deref().unwrap_or_default();
        links.push(Link {
            parent: graph.entity_index(&rel.from)?,
            child: graph.entity_index(&rel.to)?,
            top: '│',
            bottom: '│',
            label: format!("{from} : {to}  {name}"),
            dashed: rel.line_style.is_dashed(),
        });
    }
    let boxes = graph
        .entities
        .into_iter()
        .map(|entity| {
            render::er::render(
                &ErDiagram {
                    entities: vec![entity],
                    relationships: vec![],
                },
                Some(width),
            )
        })
        .collect();
    layout(boxes, links, width)
}

fn layout(boxes: Vec<String>, links: Vec<Link>, width: usize) -> Option<String> {
    let mut visited = vec![false; boxes.len()];
    let mut out = Vec::new();
    for root in 0..boxes.len() {
        if !links.iter().any(|l| l.child == root) {
            out.push(
                branch(root, &boxes, &links, &mut visited, width, 0)?
                    .0
                    .join("\n"),
            );
        }
    }
    // Never drop a cycle or a shared child from a tree rendering.
    visited.iter().all(|seen| *seen).then(|| out.join("\n\n"))
}

fn branch(
    node: usize,
    boxes: &[String],
    links: &[Link],
    visited: &mut [bool],
    width: usize,
    min_height: usize,
) -> Option<(Vec<String>, usize)> {
    if std::mem::replace(&mut visited[node], true) {
        return None;
    }
    let mut rows: Vec<String> = boxes[node].lines().map(str::to_owned).collect();
    let card = rows.first()?.width();
    if card > width || card < 2 || rows.iter().any(|row| row.width() != card) {
        return None;
    }
    if rows.len() < min_height {
        let bottom = rows.pop()?;
        rows.resize(min_height - 1, format!("│{}│", " ".repeat(card - 2)));
        rows.push(bottom);
    }
    let children: Vec<_> = links.iter().filter(|l| l.parent == node).collect();
    let Some(first) = children.first() else {
        return Some((rows, card));
    };
    let child_height = children
        .iter()
        .map(|l| boxes[l.child].lines().count())
        .max()?;
    let mut subtrees = Vec::new();
    let mut span = 0;
    for link in &children {
        if link.top != first.top || link.dashed != first.dashed {
            return None;
        }
        let (lines, content) = branch(link.child, boxes, links, visited, width, child_height)?;
        let size = content.max(2 * (link.label.width() + 2));
        subtrees.push((lines, content, size));
        span += size + 3;
    }
    span -= 3;
    let total = span.max(card);
    if total > width {
        return None;
    }
    let mid = total / 2;
    let indent = " ".repeat(mid - card / 2);
    for line in &mut rows {
        line.insert_str(0, &indent);
    }
    let vertical = if first.dashed { '┆' } else { '│' };
    let horizontal = if first.dashed { '┄' } else { '─' };
    let stem = |c| if c == '│' { vertical } else { c };
    rows.push(format!("{}{}", " ".repeat(mid), stem(first.top)));
    let mut cross = vec![' '; total];
    let mut offset = mid - span / 2;
    let mut centers = Vec::new();
    let height = subtrees.iter().map(|(rows, ..)| rows.len()).max()?;
    let mut body = vec![String::new(); height + 1];
    for ((lines, content, size), link) in subtrees.iter().zip(children) {
        let center = offset + size / 2;
        centers.push(center);
        let label = &mut body[0];
        label.push_str(&" ".repeat(center.checked_sub(label.width())?));
        label.push(stem(link.bottom));
        if !link.label.is_empty() {
            label.push(' ');
            label.push_str(&link.label);
        }
        let left = center - content / 2;
        for (dst, src) in body[1..].iter_mut().zip(lines) {
            dst.push_str(&" ".repeat(left.checked_sub(dst.width())?));
            dst.push_str(src);
        }
        offset += size + 3;
    }
    if centers.len() > 1 {
        let (start, end) = (centers[0], *centers.last()?);
        cross[start..=end].fill(horizontal);
        cross[mid] = '┴';
        for x in centers {
            cross[x] = if x == start {
                '┌'
            } else if x == end {
                '┐'
            } else if x == mid {
                '┼'
            } else {
                '┬'
            };
        }
        rows.push(cross.into_iter().collect::<String>().trim_end().to_owned());
    }
    rows.extend(body);
    Some((rows, total))
}
