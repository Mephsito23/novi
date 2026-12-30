//! Process-wide policy for local headless runs. The caller, never the project, selects it.
use anyhow::{Context, Result, ensure};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Component, Path},
    sync::OnceLock,
};

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Access {
    Allow,
    Deny,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    tools: BTreeMap<String, Access>,
    files: Option<Files>,
    bash_commands: Option<Vec<String>>,
    #[serde(default)]
    extensions: Extensions,
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Extensions {
    pub skills: bool,
    pub project_skills: bool,
    pub hooks: bool,
    pub mcp: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Files {
    writable: Vec<String>,
    #[serde(default)]
    readonly: Vec<String>,
}
struct Policy {
    path: std::path::PathBuf,
    extensions: Extensions,
    bash_commands: Option<Vec<String>>,
    tools: BTreeMap<String, Access>,
    files: Option<(GlobSet, GlobSet)>,
}
static POLICY: OnceLock<Policy> = OnceLock::new();

fn compile(patterns: Vec<String>, deny: bool) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        ensure!(
            !p.is_empty()
                && !p.contains('\\')
                && !p.split('/').any(|part| matches!(part, "" | "." | "..")),
            "expected project-relative policy globs"
        );
        builder.add(
            GlobBuilder::new(&p)
                .literal_separator(true)
                .case_insensitive(deny)
                .build()?,
        );
    }
    Ok(builder.build()?)
}
pub fn load(path: &Path) -> Result<()> {
    let rules: Rules =
        serde_json::from_slice(&crate::session::read(path)?.context("missing policy file")?)?;
    for name in rules.tools.keys() {
        ensure!(
            crate::agent::tools::definition(name).is_some(),
            "unknown policy tool: {name}"
        );
    }
    ensure!(
        rules.files.is_none() || rules.tools.get("bash") != Some(&Access::Allow),
        "unrestricted Bash is incompatible with file rules"
    );
    if let Some(commands) = &rules.bash_commands {
        ensure!(
            rules.tools.get("bash") == Some(&Access::Allow)
                && !commands.is_empty()
                && commands.iter().all(|s| !s.trim().is_empty()),
            "bash_commands requires Bash and nonempty command strings"
        );
    }
    let files = match rules.files {
        Some(f) => Some((compile(f.writable, false)?, compile(f.readonly, true)?)),
        None => None,
    };
    ensure!(
        POLICY
            .set(Policy {
                path: path.canonicalize()?,
                tools: rules.tools,
                extensions: rules.extensions,
                bash_commands: rules.bash_commands,
                files
            })
            .is_ok(),
        "policy already loaded"
    );
    Ok(())
}
// A planner/reviewer may only narrow the caller's policy. Check both advertised
// tools and actual invocations, before the native tool leaves this task.
pub(crate) const READ_TOOLS: &[&str] = &[
    "read",
    "glob",
    "search",
    "symbols",
    "ast_search",
    "view_image",
];
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Scope {
    ReadOnly,
    Verify,
    NoTools,
}
tokio::task_local! { pub(crate) static SCOPE: Scope; }
pub fn active() -> bool {
    SCOPE.try_with(|_| ()).is_ok() || POLICY.get().is_some()
}
pub(crate) fn text_only() -> bool {
    matches!(SCOPE.try_with(|s| *s), Ok(Scope::NoTools))
}
pub fn allows(name: &str) -> bool {
    let permitted = match SCOPE.try_with(|s| *s) {
        Ok(Scope::NoTools) => false,
        Ok(Scope::ReadOnly) => READ_TOOLS.contains(&name),
        Ok(Scope::Verify) => READ_TOOLS.contains(&name) || name == "bash",
        Err(_) => true,
    };
    if !permitted {
        return false;
    }
    POLICY
        .get()
        .is_none_or(|p| p.tools.get(name) == Some(&Access::Allow))
}
pub fn extensions() -> Option<&'static Extensions> {
    POLICY.get().map(|p| &p.extensions)
}
pub fn command_allowed(command: &str) -> bool {
    POLICY
        .get()
        .and_then(|p| p.bash_commands.as_ref())
        .is_none_or(|list| list.iter().any(|s| s == command))
}
pub fn writable(path: &str) -> bool {
    let Some(policy) = POLICY.get() else {
        return true;
    };
    if Path::new(path)
        .canonicalize()
        .is_ok_and(|p| p == policy.path)
    {
        return false;
    }
    let Some((allow, deny)) = &policy.files else {
        return true;
    };
    let path = Path::new(path);
    if !path
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return false;
    }
    let normalized: std::path::PathBuf = path
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .collect();
    !normalized.as_os_str().is_empty()
        && allow.is_match(&normalized)
        && !normalized.ancestors().any(|p| deny.is_match(p))
}
