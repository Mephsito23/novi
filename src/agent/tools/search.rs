use super::files::{self, MAX_OUTPUT};
use super::grammar::Grammar;
use anyhow::{Context, Result, ensure};
use ast_grep_core::{AstGrep, Language, Pattern};
use globset::GlobBuilder;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{Searcher, sinks::UTF8};
use serde::Deserialize;
use std::path::Path;

#[derive(Clone, Default, Deserialize, PartialEq, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    #[default]
    Content,
    Files,
    Count,
}

pub(super) enum Query {
    Paths,
    Text(RegexMatcher, usize, Mode),
    Ast(Grammar, Pattern),
}
impl Query {
    pub fn text(pattern: String, literal: bool, context: usize, mode: Mode) -> Result<Self> {
        ensure!(
            !pattern.is_empty() && pattern.len() <= 8192 && context <= 50,
            "expected a pattern up to 8192 bytes and context up to 50"
        );
        let matcher = RegexMatcherBuilder::new()
            .fixed_strings(literal)
            .size_limit(10_000_000)
            .line_terminator(Some(b'\n'))
            .build(&pattern)?;
        Ok(Self::Text(matcher, context, mode))
    }
    pub fn ast(pattern: String, lang: Grammar) -> Result<Self> {
        ensure!(
            !pattern.trim().is_empty() && pattern.len() <= 8192,
            "invalid AST pattern length"
        );
        Ok(Self::Ast(lang, Pattern::try_new(&pattern, lang)?))
    }
}

pub(super) fn run(
    root: &Path,
    path: Option<String>,
    glob: Option<String>,
    limit: Option<usize>,
    query: Query,
    stopped: impl Fn() -> bool,
) -> Result<super::Output> {
    let base = files::target(root, path.as_deref().unwrap_or("."))?;
    ensure!(base.try_exists()?, "search path not found");
    let limit = limit.unwrap_or(100);
    ensure!((1..=1000).contains(&limit), "limit must be 1–1000");
    let basename = glob.as_ref().is_some_and(|g| !g.contains('/'));
    let filter = glob
        .map(|pattern| -> Result<_> {
            ensure!(
                !pattern.is_empty() && pattern.len() <= 4096,
                "invalid glob length"
            );
            Ok(GlobBuilder::new(&pattern)
                .literal_separator(true)
                .build()?
                .compile_matcher())
        })
        .transpose()?;
    // Start directory searches at the project root to inherit intermediate .gitignore files.
    // Prune unrelated subtrees before descending. An explicit file can be read directly.
    let scope = base.clone();
    let mut builder = ignore::WalkBuilder::new(if base.is_file() { &base } else { root });
    let walker = builder
        .require_git(false)
        .git_global(false)
        .parents(false)
        .follow_links(false)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(move |e| {
            e.depth() == 0
                || ((scope.starts_with(e.path()) || e.path().starts_with(&scope))
                    && e.file_name()
                        .to_str()
                        .is_some_and(crate::project::safe_name))
        })
        .build();
    let mut notes = String::new();
    let mut out = String::new();
    let mut searcher = Searcher::new();
    let mut skipped = 0;
    let mut count = 0;
    for entry in walker {
        ensure!(!stopped(), "cancelled");
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        if !entry.file_type().is_some_and(|ty| ty.is_file()) {
            continue;
        }
        let path = entry.path();
        let relative = path.strip_prefix(root)?;
        let name = relative.to_str().context("non-UTF8 path")?;
        #[cfg(windows)]
        let portable = name.replace('\\', "/");
        #[cfg(windows)]
        let name = portable.as_str();
        let candidate = if basename {
            Path::new(entry.file_name())
        } else {
            path.strip_prefix(&base)
                .ok()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(relative)
        };
        if filter.as_ref().is_some_and(|g| !g.is_match(candidate)) {
            continue;
        }
        if let Query::Ast(lang, _) = &query
            && Grammar::from_path(path) != Some(*lang)
        {
            continue;
        }
        if matches!(query, Query::Paths) {
            files::line(&mut out, "", name);
            count += 1;
        } else {
            let content = match files::text(path) {
                Ok(content) => content,
                Err(e) if path == base => return Err(e),
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            let mut ranges = Vec::new();
            let mut hits = 0;
            match &query {
                Query::Text(matcher, context, mode) => {
                    searcher.search_slice(
                        matcher,
                        content.as_bytes(),
                        UTF8(|number, _| {
                            if *mode == Mode::Count {
                                hits += 1;
                                return Ok(true);
                            }
                            let line = number as usize;
                            ranges.push((line.saturating_sub(*context).max(1), line + context));
                            Ok(*mode != Mode::Files && ranges.len() < limit - count)
                        }),
                    )?;
                }
                Query::Ast(lang, pattern) => {
                    let tree = AstGrep::try_new(&content, *lang).map_err(anyhow::Error::msg)?;
                    for node in tree.root().find_all(pattern).take(limit - count) {
                        ranges.push((node.start_pos().line() + 1, node.end_pos().line() + 1));
                    }
                }
                Query::Paths => unreachable!(),
            }
            match query {
                Query::Text(_, _, Mode::Count) if hits > 0 => {
                    count += 1;
                    out.push_str(&format!("{name}: {hits}\n"));
                }
                _ if ranges.is_empty() => continue,
                Query::Text(_, _, Mode::Files) => {
                    count += 1;
                    files::line(&mut out, "", name);
                }
                _ => {
                    count += ranges.len();
                    files::line(&mut out, "", name);
                    // Merge overlapping context and nested AST matches without printing lines twice.
                    let mut lines = content.lines().enumerate().peekable();
                    for (start, end) in ranges {
                        while let Some((i, body)) = lines.next_if(|(i, _)| *i < end) {
                            if i + 1 >= start {
                                files::line(&mut out, &format!("{} | ", i + 1), body);
                            }
                            if out.len() >= MAX_OUTPUT {
                                break;
                            }
                        }
                        if out.len() >= MAX_OUTPUT {
                            break;
                        }
                    }
                }
            }
        }
        if count >= limit || out.len() >= MAX_OUTPUT {
            notes.push_str("[result limit reached]\n");
            break;
        }
    }
    if count == 0 {
        notes.push_str("No matches\n");
    }
    if skipped > 0 {
        notes.push_str(&format!(
            "[skipped {skipped} unreadable, binary or oversized entries]\n"
        ));
    }
    Ok(super::Output {
        text: out,
        notes,
        ..Default::default()
    })
}
