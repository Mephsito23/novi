//! GDScript is a separate Tree-sitter grammar, outside ast-grep's built-in set.
use ast_grep_core::{
    Language, Pattern, PatternError,
    matcher::{PatternBuilder, PatternNode},
    meta_var::MetaVariable,
    source::SgNode,
    tree_sitter::{LanguageExt, StrDoc, TSLanguage},
};
use ast_grep_language::SupportLang;
use serde::Deserialize;
use std::{borrow::Cow, path::Path};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(super) enum Grammar {
    Builtin(SupportLang),
    Gdscript,
}

impl TryFrom<String> for Grammar {
    type Error = ast_grep_language::SupportLangErr;
    fn try_from(name: String) -> Result<Self, Self::Error> {
        name.parse()
    }
}

impl std::str::FromStr for Grammar {
    type Err = ast_grep_language::SupportLangErr;
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        if name.eq_ignore_ascii_case("gdscript") || name.eq_ignore_ascii_case("gd") {
            Ok(Self::Gdscript)
        } else {
            name.parse().map(Self::Builtin)
        }
    }
}

impl LanguageExt for Grammar {
    fn get_ts_language(&self) -> TSLanguage {
        match self {
            Self::Builtin(lang) => lang.get_ts_language(),
            Self::Gdscript => tree_sitter_gdscript::LANGUAGE.into(),
        }
    }
}

impl Language for Grammar {
    fn from_path<P: AsRef<Path>>(path: P) -> Option<Self> {
        if path.as_ref().extension().is_some_and(|ext| ext == "gd") {
            Some(Self::Gdscript)
        } else {
            SupportLang::from_path(path).map(Self::Builtin)
        }
    }
    fn kind_to_id(&self, kind: &str) -> u16 {
        self.get_ts_language().id_for_node_kind(kind, true)
    }
    fn field_to_id(&self, field: &str) -> Option<u16> {
        self.get_ts_language()
            .field_id_for_name(field)
            .map(|id| id.get())
    }
    fn build_pattern(&self, builder: &PatternBuilder) -> Result<Pattern, PatternError> {
        match self {
            Self::Builtin(lang) => lang.build_pattern(builder),
            Self::Gdscript => gd_pattern(builder),
        }
    }
    fn extract_meta_var(&self, source: &str) -> Option<MetaVariable> {
        if let Self::Builtin(lang) = self {
            return lang.extract_meta_var(source);
        }
        // A single underscore would turn ordinary names such as _MAX into wildcards.
        let (arity, name) = source.strip_prefix("__novi_var_")?.split_once('_')?;
        if !name
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        {
            return None;
        }
        let anonymous = name.is_empty() || name.starts_with('_');
        match (arity, anonymous) {
            ("3", true) => Some(MetaVariable::Multiple),
            ("3", false) => Some(MetaVariable::MultiCapture(name.into())),
            ("1" | "2", true) => Some(MetaVariable::Dropped(arity == "1")),
            ("1" | "2", false) => Some(MetaVariable::Capture(name.into(), arity == "1")),
            _ => None,
        }
    }
    fn pre_process_pattern<'q>(&self, query: &'q str) -> Cow<'q, str> {
        if let Self::Builtin(lang) = self {
            return lang.pre_process_pattern(query);
        }
        // GDScript uses $ for scene paths and accepts only ASCII identifiers. Rewrite
        // complete uppercase metavariables only, preserving e.g. $Sprite2D and $HUD/Score.
        let mut result = String::with_capacity(query.len());
        let mut rest = query;
        while let Some((before, tail)) = rest.split_once('$') {
            result.push_str(before);
            let name = tail.trim_start_matches('$');
            let dollars = 1 + tail.len() - name.len();
            let end = name
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(name.len());
            let ident = &name[..end];
            let uppercase = ident.starts_with(|c: char| c == '_' || c.is_ascii_uppercase())
                && !ident.contains(|c: char| c.is_ascii_lowercase());
            let variable = (dollars == 3 && ident.is_empty())
                || (dollars <= 3 && uppercase && !name[end..].starts_with('/'));
            if variable && !result.ends_with('\\') {
                result.push_str(&format!("__novi_var_{dollars}_"));
            } else {
                if variable {
                    result.pop();
                } // Escape an uppercase path such as \$HUD.
                result.extend(std::iter::repeat_n('$', dollars));
            }
            result.push_str(ident);
            rest = &name[end..];
        }
        result.push_str(rest);
        Cow::Owned(result)
    }
}

// The grammar hides the identifiers inside get_node, leaving only `$` and `/` as
// children. Match that node by its complete spelling, including standalone paths.
fn gd_pattern(builder: &PatternBuilder) -> Result<Pattern, PatternError> {
    let kind_id = Grammar::Gdscript.kind_to_id("get_node");
    let mut paths = Vec::new();
    let mut standalone = false;
    let mut pattern = builder.build(|src| {
        let doc = StrDoc::try_new(src, Grammar::Gdscript)?;
        for node in doc
            .tree
            .root_node()
            .dfs()
            .filter(|n| n.kind_id() == kind_id)
        {
            let text = &src[node.byte_range()];
            standalone = text == src.trim();
            paths.push(text.to_owned());
        }
        Ok(doc)
    })?;
    if paths.is_empty() {
        return Ok(pattern);
    }
    let mut paths = paths.into_iter();
    let mut stack = vec![&mut pattern.node];
    while let Some(node) = stack.pop() {
        if standalone || matches!(node, PatternNode::Internal { kind_id: id, .. } if *id == kind_id)
        {
            let text = paths
                .next()
                .ok_or_else(|| PatternError::Parse("invalid node path".into()))?;
            *node = PatternNode::Terminal {
                text,
                kind_id,
                is_named: true,
            };
        } else if let PatternNode::Internal { children, .. } = node {
            stack.extend(children.iter_mut().rev());
        }
    }
    Ok(pattern)
}
