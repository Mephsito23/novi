//! Project text is context, never permission. Trust must come from the user's
//! own config or the CLI; even a trusted project cannot supply executable hooks.
use crate::style::single;
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub struct Command {
    pub about: String,
    pub skill: bool,
    path: PathBuf,
    manual: bool,
}
#[derive(Default, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub trusted: bool,
    pub commands: BTreeMap<String, Command>,
    pub context: String,
}
fn read(path: &Path, limit: u64) -> Result<Option<String>> {
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    if !meta.is_file() || path.canonicalize()? != path {
        return Ok(None);
    }
    let mut bytes = vec![];
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    let mut text =
        String::from_utf8_lossy(&bytes[..bytes.len().min(limit as usize)]).replace("\r\n", "\n");
    if bytes.len() > limit as usize {
        text.push_str("\n[truncated]");
    }
    Ok(Some(text))
}
fn split(text: &str) -> (&str, &str) {
    text.strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---\n"))
        .unwrap_or(("", text))
}
fn field(meta: &str, key: &str) -> String {
    let mut lines = meta.lines();
    if let Some((_, v)) = lines.find_map(|line| line.split_once(':').filter(|(k, _)| *k == key)) {
        let v = v.trim().trim_matches(['\'', '"']);
        if matches!(v, ">" | "|" | ">-" | "|-") {
            return lines
                .take_while(|s| s.starts_with(char::is_whitespace))
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(" ");
        }
        return v.into();
    }
    String::new()
}
fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
impl Project {
    pub fn load(trust: bool) -> Result<Self> {
        let cwd = env::current_dir()?.canonicalize()?;
        let home = PathBuf::from(env::var_os("HOME").context("missing HOME")?)
            .canonicalize()?
            .join(".novi");
        let git = cwd.ancestors().find(|p| p.join(".git").exists());
        let root = git.unwrap_or(&cwd);
        let trusted = trust || crate::config::trusted(root)?;
        let shell = env::var("SHELL").unwrap_or_else(|_| "sh".into());
        let mut context = format!(
            "\n<environment>\ncwd: {}\nos: {} ({})\nshell: {} (commands run in bash -c)\ndate: {}",
            cwd.display(),
            env::consts::OS,
            env::consts::ARCH,
            Path::new(&shell)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            chrono::Utc::now().date_naive()
        );
        if let Some(root) = git {
            context += &format!("\ngit repository: {}", root.display());
        }
        context += "\n</environment>";
        let mut project = Self {
            root: root.into(),
            trusted,
            context,
            ..Default::default()
        };
        let mut bases = vec![home.clone()];
        project.instructions(&home, "user")?;
        if trusted {
            let mut dirs: Vec<_> = cwd
                .ancestors()
                .take_while(|p| p.starts_with(root))
                .collect();
            dirs.reverse();
            for dir in dirs {
                project.instructions(dir, "project")?;
                if dir == root || dir == cwd {
                    bases.push(dir.join(".agents"));
                    bases.push(dir.join(".novi"));
                }
            }
        }
        for base in &bases {
            project.scan(&base.join("skills"), true)?;
        }
        for base in &bases {
            if !base.ends_with(".agents") {
                project.scan(&base.join("commands"), false)?;
            }
        }
        for (name, c) in &project.commands {
            if c.skill && !c.manual {
                project.context += &format!(
                    "\nSkill {name}: {}. Read {} when needed.",
                    c.about,
                    c.path.display()
                );
            }
        }
        let servers = crate::config::servers()?;
        if !servers.is_empty() {
            project.context += &format!(
                "\nMCP servers: {:?}. Use novi mcp tools SERVER [TOOL] or novi mcp call SERVER TOOL '{{}}' via Bash.",
                servers.keys().collect::<Vec<_>>()
            );
        }
        Ok(project)
    }
    fn instructions(&mut self, dir: &Path, kind: &str) -> Result<()> {
        for file in ["AGENTS.md", "CLAUDE.md"] {
            let path = dir.join(file);
            if let Some(text) = read(&path, 40000)? {
                self.context += &format!(
                    "\n<{kind}_instructions path={:?}>\n{}\n</{kind}_instructions>",
                    path,
                    crate::bash::redact_output(&text)
                );
                break;
            }
        }
        Ok(())
    }
    fn scan(&mut self, dir: &Path, skill: bool) -> Result<()> {
        if !dir.is_dir() || dir.canonicalize()? != dir {
            return Ok(());
        }
        let mut paths = fs::read_dir(dir)?
            .take(512)
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect::<Vec<_>>();
        paths.sort();
        for p in paths {
            if !skill && p.extension().is_none_or(|e| e != "md") {
                continue;
            }
            if skill && !p.is_dir() {
                continue;
            }
            let path = if skill { p.join("SKILL.md") } else { p.clone() };
            let Some(text) = read(&path, 8000)? else {
                continue;
            };
            let (meta, body) = split(&text);
            let mut name = if skill {
                field(meta, "name")
            } else {
                String::new()
            };
            if name.is_empty() {
                name = p
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
            }
            if !valid(&name) {
                continue;
            }
            let name = format!("/{}", name.to_ascii_lowercase());
            if crate::tui::builtin(&name) {
                continue;
            }
            let mut about = field(meta, "description");
            if about.is_empty() && !skill {
                about = body.lines().next().unwrap_or_default().into();
            }
            let about = single(&crate::bash::redact_output(&about))
                .chars()
                .take(500)
                .collect();
            self.commands.insert(
                name,
                Command {
                    about,
                    skill,
                    path,
                    manual: matches!(
                        field(meta, "disable-model-invocation")
                            .to_lowercase()
                            .as_str(),
                        "yes" | "true" | "1"
                    ),
                },
            );
        }
        Ok(())
    }
    pub fn expand(&self, text: &str) -> Result<Option<String>> {
        let (name, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let args = args.trim();
        let template = match name {
            "/init" => Some(concat!(
                "Inspect this repository and create or improve AGENTS.md at its root. ",
                "Document verified build and test commands, code layout and project conventions. ",
                "Keep existing useful guidance.\n\n$ARGUMENTS"
            ).to_string()),
            "/review" => Some(concat!(
                "Review unstaged, staged and untracked changes. Do not edit files. ",
                "Prioritize correctness and missing tests. Give file:line and evidence for each finding.\n\n$ARGUMENTS"
            ).to_string()),
            _ => match self.commands.get(name) {
                Some(c) if !c.skill => {
                    let source=read(&c.path,40000)?.context("command unavailable")?;
                    Some(crate::bash::redact_output(split(&source).1))
                }
                _=>None,
            }
        };
        if let Some(body) = template {
            let message = if body.contains("$ARGUMENTS") {
                body.replace("$ARGUMENTS", args)
            } else {
                format!("{body}\n\n{args}")
            };
            ensure!(!message.trim().is_empty(), "empty command");
            return Ok(Some(message.trim().into()));
        }
        if text.starts_with('/') && !self.commands.contains_key(name) {
            return Ok(None);
        }
        let mut notes = vec![];
        let mut used = vec![];
        let mut fence = false;
        for line in text.lines() {
            if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
                fence = !fence;
                continue;
            }
            if fence {
                continue;
            }
            for word in line.split('`').step_by(2).flat_map(str::split_whitespace) {
                let name = word.trim_end_matches([',', ';', '，', '。', '!', ':']);
                if let Some(c) = self.commands.get(name)
                    && c.skill
                    && !used.contains(&name)
                {
                    let body = read(&c.path, 40000)?.context("skill unavailable")?;
                    notes.push(format!(
                        "<skill path={:?}>\n{}\n</skill>",
                        c.path,
                        crate::bash::redact_output(split(&body).1)
                    ));
                    used.push(name);
                }
            }
        }
        Ok((!notes.is_empty()).then(|| format!("{text}\n\n{}", notes.join("\n"))))
    }
}

// Used before interpreting a typed reference. Fences and unfinished inline
// examples must not trigger file attachments or skill suggestions.
pub fn in_prose(text: &str) -> bool {
    let mut fence = None;
    let mut inline = 0;
    for line in text.split('\n') {
        let t = line.trim_start();
        if let Some(marker) = fence {
            if t.starts_with(marker) && t.trim_start_matches(marker).trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if let Some(marker) = ["```", "~~~"].into_iter().find(|m| t.starts_with(m)) {
            fence = Some(marker);
            inline = 0;
            continue;
        }
        let mut rest = line;
        while let Some((_, tail)) = rest.split_once('`') {
            rest = tail.trim_start_matches('`');
            let n = 1 + tail.len() - rest.len();
            if inline == 0 {
                inline = n;
            } else if inline == n {
                inline = 0;
            }
        }
    }
    fence.is_none() && inline == 0
}
