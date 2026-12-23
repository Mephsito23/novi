use super::{files, grammar::Grammar};
use anyhow::{Context, Result, ensure};
use ast_grep_core::{AstGrep, Language, Node, tree_sitter::StrDoc};
use ast_grep_language::SupportLang;
use std::path::Path;

type Syntax<'a> = Node<'a, StrDoc<Grammar>>;

pub(super) fn outline(
    root: &Path,
    path: &str,
    language: Option<Grammar>,
    offset: usize,
    limit: usize,
    stopped: impl Fn() -> bool,
) -> Result<String> {
    ensure!(
        offset > 0 && (1..=1000).contains(&limit),
        "offset starts at 1, limit must be 1–1000"
    );
    let target = files::target(root, path)?;
    let lang = language
        .or_else(|| Grammar::from_path(&target))
        .context("unknown extension; specify language or use read")?;
    let source = files::text(&target).with_context(|| format!("outline {path}"))?;
    let tree = AstGrep::try_new(&source, lang).map_err(anyhow::Error::msg)?;
    let mut out = format!("{path} · {} lines\n", source.lines().count());
    let mut count = 0;
    let mut ends = Vec::new();
    // Preorder and exclusive byte ends preserve nesting even for one-line classes.
    for node in tree.root().dfs().filter(|n| n.is_named()) {
        ensure!(!stopped(), "cancelled");
        let Some((kind, name)) = symbol(&node) else {
            continue;
        };
        count += 1;
        let span = node.range();
        while ends.last().is_some_and(|end| *end <= span.start) {
            ends.pop();
        }
        let depth = ends.len();
        ends.push(span.end);
        if count < offset {
            continue;
        }
        if count - offset >= limit || out.len() >= files::MAX_OUTPUT {
            out.push_str(&format!("[more at offset {count}]\n"));
            break;
        }
        let first = node.start_pos().line() + 1;
        let (row, col) = node.end_pos().byte_point();
        let last = (row + usize::from(col != 0)).max(first);
        let indent = "  ".repeat(depth.min(12));
        out.push_str(&format!("{indent}{kind} {name}  {first}-{last}\n"));
    }
    if count < offset {
        out.push_str("No symbols in range\n");
    }
    Ok(out)
}

// Only named syntax fields, never the declaration's full text (bodies or initializers).
fn label(node: Syntax<'_>) -> String {
    let text = node.text();
    let mut short = crate::style::single(&text[..text.floor_char_boundary(160)]);
    if text.len() > 160 {
        short.push('…');
    }
    short
}

fn symbol(node: &Syntax<'_>) -> Option<(&'static str, String)> {
    let kind = match node.kind().as_ref() {
        "class_declaration" if *node.lang() == Grammar::Builtin(SupportLang::Swift) => {
            match node.field("declaration_kind")?.text().as_ref() {
                "struct" => "struct",
                "enum" => "enum",
                "actor" => "actor",
                "extension" => "extension",
                _ => "class",
            }
        }
        "protocol_declaration" => "protocol",
        "protocol_function_declaration" => "fn",
        "typealias_declaration" | "associatedtype_declaration" => "type",
        "init_declaration" => return Some(("fn", "init".into())),
        "deinit_declaration" => return Some(("fn", "deinit".into())),
        "class_name_statement" => "class_name",
        "signal_statement" => "signal",
        "enum_definition" => "enum",
        "constructor_definition" => return Some(("fn", "_init".into())),
        "const_statement" => "const",
        "variable_statement" | "onready_variable_statement" | "export_variable_statement"
            if node
                .parent()
                .is_some_and(|p| matches!(p.kind().as_ref(), "source" | "class_body")) =>
        {
            "var"
        }
        "struct_item" | "struct_declaration" => "struct",
        "class_declaration" | "abstract_class_declaration" | "class_definition" => "class",
        "class_specifier" | "struct_specifier" | "enum_specifier" | "union_specifier" => {
            node.field("body")?;
            match node.kind().as_ref() {
                "class_specifier" => "class",
                "struct_specifier" => "struct",
                "enum_specifier" => "enum",
                _ => "union",
            }
        }
        "namespace_definition"
        | "namespace_declaration"
        | "file_scoped_namespace_declaration"
        | "internal_module" => "namespace",
        "mod_item" | "module_declaration" => "mod",
        "enum_item" | "enum_declaration" => "enum",
        "union_item" => "union",
        "record_declaration" => "record",
        "interface_declaration" => "interface",
        "trait_item" => "trait",
        "macro_definition" => "macro",
        "static_item" => "static",
        "const_item" | "const_spec" => "const",
        "type_item"
        | "type_alias_declaration"
        | "type_alias"
        | "type_spec"
        | "alias_declaration"
        | "associated_type" => "type",
        "impl_item" => {
            let ty = label(node.field("type")?);
            let name = match node.field("trait") {
                Some(t) => format!("{} for {ty}", label(t)),
                None => ty,
            };
            return Some(("impl", name));
        }
        "constructor_declaration" | "compact_constructor_declaration" => "constructor",
        "method_declaration"
        | "method_definition"
        | "method_signature"
        | "abstract_method_signature" => "method",
        "function_item" | "function_signature_item" => {
            if node.named_children().any(|n| {
                n.kind() == "function_modifiers"
                    && n.text().split_whitespace().any(|s| s == "async")
            }) {
                "async fn"
            } else {
                "fn"
            }
        }
        "function_definition" if node.field("declarator").is_some() => {
            // C/C++ pointer returns and qualified method names wrap the identifier.
            let mut decl = node.field("declarator")?;
            while let Some(inner) = decl.field("declarator").or_else(|| {
                (decl.kind() == "reference_declarator")
                    .then(|| decl.named_children().next())
                    .flatten()
            }) {
                decl = inner;
            }
            return Some(("fn", label(decl)));
        }
        "function_definition"
        | "function_declaration"
        | "generator_function_declaration"
        | "function_signature" => "fn",
        "variable_declarator" | "public_field_definition" | "field_definition" => {
            let kind = match node.field("value")?.kind().as_ref() {
                "arrow_function" | "function_expression" | "generator_function" => "fn",
                "class" => "class",
                _ => return None,
            };
            return Some((
                kind,
                label(node.field("name").or_else(|| node.field("property"))?),
            ));
        }
        "pair" if *node.lang() == Grammar::Builtin(SupportLang::Json) => {
            return Some(("key", label(node.field("key")?)));
        }
        "rule_set" => {
            return Some((
                "rule",
                label(node.named_children().find(|c| c.kind() == "selectors")?),
            ));
        }
        "element" | "script_element" | "style_element" => {
            let tag = node.named_children().next()?;
            return Some((
                "tag",
                label(tag.named_children().find(|c| c.kind() == "tag_name")?),
            ));
        }
        _ => return None,
    };
    Some((kind, label(node.field("name")?)))
}
