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
#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillMode {
    #[default]
    Inline,
    Reference,
}
// Later entries win within a directory. A nearer directory wins over its parents.
const PROJECT_SKILLS: &[&str] = &[
    "skills",
    ".github/skills",
    ".cursor/skills",
    ".codex/skills",
    ".claude/skills",
    ".agents/skills",
    ".novi/skills",
];

#[derive(Default, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub trusted: bool,
    pub commands: BTreeMap<String, Command>,
    skill_dirs: Vec<PathBuf>,
    command_dirs: Vec<PathBuf>,
    instructions: Vec<(PathBuf, &'static str)>,
    skill_mode: SkillMode,
    pub(crate) servers: Vec<String>,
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
// Only a user skill may point to its namesake in Magpie's library. Keep the
// resolved directory so read() still rejects linked files and later redirects.
fn magpie_skill(link: &Path) -> Option<PathBuf> {
    let config = match env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => dir.canonicalize().ok()?,
        _ => crate::platform::home()
            .ok()?
            .canonicalize()
            .ok()?
            .join(".config"),
    };
    let expected = config.join("magpie/library/skills").join(link.file_name()?);
    (link.canonicalize().ok()? == expected).then_some(expected)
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
        let home = crate::session::home()?;
        let git = cwd.ancestors().find(|p| p.join(".git").exists());
        let root = git.unwrap_or(&cwd);
        let (trusted, project_skills) = crate::config::project_settings(root)?;
        let mut project = Self {
            root: root.into(),
            trusted: trust || trusted,
            skill_dirs: vec![home.join("skills")],
            command_dirs: vec![home.join("commands")],
            instructions: vec![(home, "user")],
            ..Default::default()
        };
        let dirs: Vec<_> = cwd
            .ancestors()
            .take_while(|p| p.starts_with(root))
            .collect();
        if let Some(extensions) = crate::policy::extensions()
            && !extensions.skills
        {
            project.skill_dirs.clear();
        }
        for dir in dirs.into_iter().rev() {
            if project_skills && crate::policy::extensions().is_none_or(|e| e.project_skills) {
                project
                    .skill_dirs
                    .extend(PROJECT_SKILLS.iter().map(|suffix| dir.join(suffix)));
            }
            if project.trusted {
                project.instructions.push((dir.to_owned(), "project"));
                if dir == root || dir == cwd {
                    project.command_dirs.push(dir.join(".novi/commands"));
                }
            }
        }
        if crate::policy::active() {
            project.command_dirs.clear();
        }
        project.refresh()?;
        Ok(project)
    }
    // Only rescan the directories allowed at startup. Changes to project files
    // cannot extend the trust boundary of an already open session.
    pub fn refresh(&mut self) -> Result<()> {
        let mut found = BTreeMap::new();
        for dir in &self.skill_dirs {
            self.scan(&mut found, dir, true)?;
        }
        for dir in &self.command_dirs {
            self.scan(&mut found, dir, false)?;
        }
        let (mode, servers) = crate::config::project_extensions()?;
        self.skill_mode = mode;
        self.commands = found;
        self.servers = servers;
        Ok(())
    }

    pub fn skill_paths(&self) -> std::sync::Arc<[PathBuf]> {
        self.commands
            .values()
            .filter(|c| c.skill && !c.manual)
            .map(|c| c.path.clone())
            .collect()
    }

    // Like FreeHand, freeze the project background into the first user message.
    pub fn context_block(&self) -> Result<String> {
        let cwd = env::current_dir()?.canonicalize()?;
        let shell = env::var("SHELL").unwrap_or_else(|_| "sh".into());
        let mut context = format!(
            "<context>\n<environment>\ncwd: {}\nos: {} ({})\nshell: {} (commands run in bash -c)\ndate: {}",
            cwd.display(),
            env::consts::OS,
            env::consts::ARCH,
            Path::new(&shell)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            chrono::Utc::now().date_naive()
        );
        if self.root.join(".git").exists() {
            context += &format!("\ngit repository: {}", self.root.display());
        }
        context += "\n</environment>";
        for (dir, kind) in &self.instructions {
            for file in ["AGENTS.md", "CLAUDE.md"] {
                let path = dir.join(file);
                if let Some(text) = read(&path, 40000)? {
                    context += &format!(
                        "\n<{kind}_instructions path={:?}>\n{}\n</{kind}_instructions>",
                        path,
                        crate::bash::redact_output(&text)
                    );
                    break;
                }
            }
        }
        let mut skills = self
            .commands
            .iter()
            .filter(|(_, c)| c.skill && !c.manual)
            .peekable();
        if skills.peek().is_some() {
            context += "\n<skills>\nWhen the task matches a skill, use the direct read tool with its exact SKILL.md path.";
            for (name, c) in skills {
                context += &format!("\n- {name}: {} ({})", c.about, c.path.display());
            }
            context += "\n</skills>";
        }
        if !self.servers.is_empty() {
            context += &self.mcp_note();
        }
        context += "\n</context>\n\n";
        Ok(context)
    }
    pub fn mcp_note(&self) -> String {
        if self.servers.is_empty() {
            return "No MCP servers.".into();
        }
        format!(
            "\n<mcp_servers>\n{:?}. Use \"$NOVI_BIN\" mcp tools SERVER [TOOL] or \"$NOVI_BIN\" mcp call SERVER TOOL '{{}}' via Bash.\n</mcp_servers>",
            self.servers
        )
    }
    pub fn skill_json(&self) -> serde_json::Value {
        self.commands.iter().filter(|(_,c)|c.skill).map(|(name,c)|serde_json::json!({"name":name,"description":c.about,"path":c.path,"manual":c.manual})).collect()
    }
    pub fn skill_list(&self) -> String {
        let mut lines = String::new();
        for (name, skill) in &self.commands {
            if skill.skill {
                lines += &format!(
                    "{name}  {}\n    {}\n",
                    skill.about,
                    single(&skill.path.to_string_lossy())
                );
            }
        }
        if lines.is_empty() {
            lines += "No skills. Looked for SKILL.md in:\n";
            for dir in &self.skill_dirs {
                lines += &format!("  {}\n", single(&dir.to_string_lossy()));
            }
        }
        lines
    }
    pub fn custom_command(&self, draft: &crate::tui::Draft) -> bool {
        draft
            .command()
            .and_then(|name| self.commands.get(&name.to_ascii_lowercase()))
            .is_some_and(|command| !command.skill)
    }
    pub fn message(&self, draft: &mut crate::tui::Draft) -> Result<Option<String>> {
        draft.skill_refs.clear();
        let expanded = draft.expanded();
        let task = expanded.trim();
        if draft.text.starts_with('!') {
            return Ok(None);
        }
        if task.starts_with('/') && !draft.text.starts_with('/') {
            return Ok(Some(task.to_owned()));
        }
        if let Some(text) = self.expand(task, &mut draft.skill_refs)? {
            return Ok(Some(text));
        }
        if draft.command().is_some() {
            return Ok(None);
        }
        Ok(Some(crate::cli::literal_task(task).to_owned()))
    }
    fn scan(
        &self,
        commands: &mut BTreeMap<String, Command>,
        dir: &Path,
        skill: bool,
    ) -> Result<()> {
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
            let path = if !skill {
                p.clone()
            } else if p.is_symlink() {
                if dir != self.skill_dirs[0] {
                    continue;
                }
                let Some(folder) = magpie_skill(&p) else {
                    continue;
                };
                folder.join("SKILL.md")
            } else {
                p.join("SKILL.md")
            };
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
            commands.insert(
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
    pub fn expand(&self, text: &str, refs: &mut Vec<PathBuf>) -> Result<Option<String>> {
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
            _ => match self.commands.get(&name.to_ascii_lowercase()) {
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
        if text.starts_with('/') && !self.commands.contains_key(&name.to_ascii_lowercase()) {
            return Ok(None);
        }
        let mut notes = vec![];
        for name in inline_names(text) {
            if let Some(c) = self.commands.get(&name)
                && c.skill
            {
                let meta = c.path.symlink_metadata()?;
                ensure!(
                    meta.is_file() && c.path.canonicalize()? == c.path,
                    "skill unavailable"
                );
                if matches!(self.skill_mode, SkillMode::Reference) || meta.len() > 40000 {
                    refs.push(c.path.clone());
                    notes.push(format!(
                        "Use the `{}` skill: read {:?} first and follow it.",
                        &name[1..],
                        c.path
                    ));
                } else {
                    let body = read(&c.path, 40000)?.context("skill unavailable")?;
                    notes.push(format!(
                        "<skill path={:?}>\n{}\n</skill>",
                        c.path,
                        crate::bash::redact_output(split(&body).1)
                    ));
                }
            }
        }
        Ok((!notes.is_empty()).then(|| format!("{text}\n\n{}", notes.join("\n"))))
    }
}

// Completion and expansion share the same Markdown boundaries. An unfinished
// code span hides following lines until a delimiter of exactly its length.
fn prose(text: &str, mut visit: impl FnMut(&str, bool)) -> bool {
    let mut fence: Option<&str> = None;
    let mut inline = 0;
    for line in text.split('\n') {
        let t = line.trim_start();
        if let Some(marker) = fence {
            if t.starts_with(marker) && t.trim_end().bytes().all(|b| b == marker.as_bytes()[0]) {
                fence = None;
            }
            continue;
        }
        if t.starts_with("```") || t.starts_with("~~~") {
            let len = t.bytes().take_while(|&c| c == t.as_bytes()[0]).count();
            fence = Some(&t[..len]);
            inline = 0;
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find('`') {
            if inline == 0 {
                visit(&rest[..at], rest.len() == line.len());
            }
            let tail = &rest[at..];
            rest = tail.trim_start_matches('`');
            let n = tail.len() - rest.len();
            if inline == 0 {
                inline = n;
            } else if inline == n {
                inline = 0;
            }
        }
        if inline == 0 {
            visit(rest, rest.len() == line.len());
        }
    }
    inline == 0 && fence.is_none()
}
pub fn in_prose(text: &str) -> bool {
    prose(text, |_, _| {})
}
pub fn inline_names(text: &str) -> Vec<String> {
    let mut names = vec![];
    let mut seen = std::collections::HashSet::new();
    prose(text, |part, line_start| {
        for (at, _) in part.match_indices('/') {
            if !(at == 0 && line_start || part[..at].ends_with(char::is_whitespace)) {
                continue;
            }
            let tail = &part[at + 1..];
            let len = tail
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                .count();
            if !valid(&tail[..len])
                || tail[len..].starts_with(|c: char| {
                    c.is_alphanumeric() || matches!(c, '.' | '/' | '_' | '-')
                })
            {
                continue;
            }
            let name = part[at..at + 1 + len].to_ascii_lowercase();
            if seen.insert(name.clone()) {
                names.push(name);
            }
        }
    });
    names
}

pub(crate) fn safe_name(name: &str) -> bool {
    allowed_component(name)
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "target" | "dist" | "build" | "node_modules" | "vendor"
        )
}

// Build outputs are omitted from discovery, but an explicit project path can name one.
pub(crate) fn allowed_component(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    !matches!(
        n.as_str(),
        ".git"
            | ".novi"
            | ".ssh"
            | ".aws"
            | ".gnupg"
            | ".netrc"
            | ".npmrc"
            | "id_dsa"
            | "id_ecdsa"
            | "id_rsa"
            | "id_ed25519"
            | "credentials.json"
            | ".."
            | "."
    ) && !n.starts_with(".env")
        && !n.ends_with(".pem")
        && !n.ends_with(".key")
        && !n.contains('\\')
        && !(cfg!(windows) && (n.contains(':') || n.ends_with([' ', '.'])))
        && !n.chars().any(char::is_control)
}
