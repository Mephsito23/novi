//! The model sees the same tools on every wire protocol. Only this loop authorizes calls.
mod files;
mod grammar;
mod search;
mod symbols;

use super::Agent;
use crate::{
    bash,
    cli::events,
    model::{Turn, cache::Cache},
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env,
    path::PathBuf,
    sync::LazyLock,
    time::{Duration, Instant},
};

pub type Versions = std::collections::HashMap<PathBuf, [u8; 32]>;

#[derive(Debug)]
pub(crate) enum Denied {
    Policy,
    Disabled(String),
}
impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Policy => f.write_str("tool denied by policy; nothing was run"),
            Self::Disabled(label) => write!(
                f,
                "{label} requires terminal confirmation with --ask; nothing was run"
            ),
        }
    }
}
impl std::error::Error for Denied {}

pub fn specs() -> &'static Value {
    static TOOLS: LazyLock<Value> = LazyLock::new(|| {
        let spec = |name: &str, description: &str, properties: Value, required: &[&str]| {
            json!({
                "type":"function", "name":name, "description":description, "strict":false,
                "parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
            })
        };
        let string = json!({"type":"string"});
        let language = json!({"type":"string","enum":["rust","javascript","typescript","tsx","python","go","java","c","cpp","csharp","lua","css","html","json","bash","swift","gdscript"]});
        let limit = json!({"type":"integer","minimum":1,"maximum":1000});
        let change = json!({"type":"object","properties":{"old":string,"new":string},"required":["old","new"],"additionalProperties":false});
        json!([
            bash::spec(),
            spec(
                "search",
                "Search UTF-8 files in-process instead of running rg or grep. Use ripgrep regex or literal text, optional path, glob and context. Return matching lines, file paths or counts (default limit 100).",
                json!({
                    "pattern":string,"path":string,"glob":string,"literal":{"type":"boolean"},"context":{"type":"integer","minimum":0,"maximum":50},"limit":limit,
                    "mode":{"type":"string","enum":["content","files","count"]}
                }),
                &["pattern"]
            ),
            spec(
                "glob",
                "Find files by name or path instead of find, ls or rg --files. Use **/*.rs or a basename under path (default project root). Respects .gitignore.",
                json!({"pattern":string,"path":string,"limit":limit}),
                &["pattern"]
            ),
            spec(
                "ast_search",
                "Match syntax with ast-grep instead of complex regexes, e.g. $X.unwrap() or console.log($$$ARGS) across lines. Specify language and optional path. Escape uppercase GDScript node paths like \\$HUD.",
                json!({
                    "pattern":string,"language":language,"path":string,"glob":string,"limit":limit
                }),
                &["language", "pattern"]
            ),
            spec(
                "symbols",
                "Start here to explore a large unfamiliar file without reading it all. Get nested declarations and inclusive line ranges for read. Language inferred from extension. offset is a 1-based symbol index; default limit 200.",
                json!({"path":string,"language":language,"offset":{"type":"integer","minimum":1},"limit":limit}),
                &["path"]
            ),
            spec(
                "read",
                "Read numbered UTF-8 lines instead of cat, head, tail or sed -n. Supply path or files (up to 16 paths). offset starts at 1; default limit 200 lines per file. Required before editing or overwriting; nread does not count.",
                json!({
                    "path":string,"files":{"type":"array","items":string,"minItems":1,"maxItems":16},"offset":{"type":"integer","minimum":1},"limit":limit
                }),
                &[]
            ),
            spec(
                "edit",
                "After a direct read, make precise changes instead of sed -i or a full rewrite. Supply old and new or ordered edits. Each match must be unique; all edits must succeed before saving.",
                json!({
                    "path":string,"old":string,"new":string,"edits":{"type":"array","items":change,"minItems":1,"maxItems":100}
                }),
                &["path"]
            ),
            spec(
                "write",
                "Create a UTF-8 file in an existing directory. For intentional full replacement, call read directly first and set overwrite=true. Use edit for partial changes.",
                json!({
                    "path":string,"content":string,"overwrite":{"type":"boolean"}
                }),
                &["path", "content"]
            ),
            spec(
                "mkdir",
                "Create one project directory in an existing parent.",
                json!({"path":string}),
                &["path"]
            ),
            spec(
                "move",
                "Move a file or small directory without replacing a destination. Read every file first. Re-read moved directory contents before editing.",
                json!({"path":string,"to":string}),
                &["path", "to"]
            ),
            spec(
                "delete",
                "Delete a previously read file or an empty directory. Never recursive.",
                json!({"path":string}),
                &["path"]
            ),
            spec(
                "view_image",
                "Inspect a project image or screenshot by attaching a PNG, JPEG, GIF or WebP to the next model request.",
                json!({"path":string}),
                &["path"]
            )
        ])
    });
    &TOOLS
}

pub fn definition(name: &str) -> Option<&'static Value> {
    specs().as_array()?.iter().find(|spec| spec["name"] == name)
}

// Carry the actual tool identity through live output and replay. In particular,
// a shell command starting with `read` is not the native read tool.
#[derive(Clone)]
pub struct ToolDisplay {
    pub name: &'static str,
    pub command: String,
    pub description: String,
    pub count: usize,
}

impl ToolDisplay {
    pub fn new(call: &Value, key: Option<&str>) -> Self {
        let args: Value = serde_json::from_str(call["arguments"].as_str().unwrap_or_default())
            .unwrap_or_default();
        let name = definition(call["name"].as_str().unwrap_or_default())
            .and_then(|spec| spec["name"].as_str())
            .unwrap_or("unknown");
        let mut command = String::new();
        let mut description = String::new();
        let mut count = 1;
        if name == "bash" {
            command = args["command"]
                .as_str()
                .unwrap_or("[invalid tool request]")
                .to_owned();
            description = args["description"].as_str().unwrap_or_default().to_owned();
        } else {
            // Never copy edit bodies or file contents into the preview.
            command.push_str(name);
            for field in ["language", "pattern", "path", "to", "glob"] {
                if let Some(value) = args[field].as_str() {
                    command.push_str(&format!(" {value:?}"));
                }
            }
            if name == "read"
                && let Some(files) = args["files"].as_array()
            {
                count = files.len().max(1);
                for path in files.iter().take(16).filter_map(Value::as_str) {
                    command.push_str(&format!(" {path:?}"));
                }
            }
        }
        let redact = |s: &str| {
            let safe = bash::redact_output(s);
            match key {
                Some(key) => safe.replace(key, "[redacted]"),
                None => safe,
            }
        };
        Self {
            name,
            command: crate::style::clean(&redact(&command)),
            description: crate::style::single(&redact(&description)),
            count,
        }
    }

    pub fn activity(&self) -> &'static str {
        match self.name {
            "bash" => "Running Bash",
            "read" if self.count > 1 => "Reading files",
            "read" => "Reading file",
            "search" => "Searching text",
            "ast_search" => "Searching syntax trees",
            "glob" => "Finding files",
            "symbols" => "Outlining code",
            "edit" => "Editing file",
            "write" => "Writing file",
            "mkdir" => "Creating directory",
            "move" => "Moving path",
            "delete" => "Deleting path",
            "view_image" => "Viewing image",
            _ => "Unknown tool",
        }
    }

    // The transcript retains the original result for model and JSON compatibility.
    pub fn status<'a>(&self, line: &'a str) -> std::borrow::Cow<'a, str> {
        if self.name != "bash" {
            for (prefix, label) in [("[exit 0, ", "Done"), ("[exit 1, ", "Failed")] {
                if let Some(elapsed) = line.strip_prefix(prefix).and_then(|s| s.strip_suffix(']')) {
                    return format!("{label} · {elapsed}").into();
                }
            }
        }
        line.into()
    }

    pub fn prompt(&self, ui: crate::style::Ui) -> String {
        use crate::style::Tone;
        if self.name == "bash" {
            ui.paint(Tone::Shell, "$ ")
        } else {
            ui.paint(Tone::Code, "› ")
        }
    }
}

#[derive(clap::Args)]
pub(crate) struct Tool {
    #[command(subcommand)]
    request: Request,
}

#[derive(Deserialize, clap::Subcommand)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[command(rename_all = "snake_case")]
enum Request {
    #[command(skip)]
    Bash {
        command: String,
        #[serde(rename = "description")]
        _description: Option<String>,
        timeout_s: Option<u64>,
    },
    /// Search lines using a regular expression or literal text
    Search {
        pattern: String,
        path: Option<String>,
        #[arg(long)]
        glob: Option<String>,
        #[arg(long)]
        #[serde(default)]
        literal: bool,
        #[arg(long, default_value_t = 0)]
        #[serde(default)]
        context: usize,
        #[arg(long, value_enum, default_value = "content")]
        #[serde(default)]
        mode: search::Mode,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// List matching project paths
    Glob {
        pattern: String,
        path: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Search syntax trees with an ast-grep pattern
    AstSearch {
        language: grammar::Grammar,
        pattern: String,
        path: Option<String>,
        #[arg(long)]
        glob: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Outline declarations and their line ranges
    Symbols {
        path: String,
        #[arg(long)]
        language: Option<grammar::Grammar>,
        #[arg(long)]
        offset: Option<usize>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Read numbered lines from up to 16 files
    Read {
        #[arg(skip)]
        path: Option<String>,
        #[arg(required = true, num_args = 1..=16, value_name = "PATH")]
        files: Option<Vec<String>>,
        #[arg(long)]
        offset: Option<usize>,
        #[arg(long)]
        limit: Option<usize>,
    },
    #[command(skip)]
    Edit {
        path: String,
        old: Option<String>,
        new: Option<String>,
        edits: Option<Vec<files::Edit>>,
    },
    #[command(skip)]
    Write {
        path: String,
        content: String,
        #[serde(default)]
        overwrite: bool,
    },
    #[command(skip)]
    ViewImage { path: String },
    #[command(skip)]
    Mkdir { path: String },
    #[command(skip)]
    Move { path: String, to: String },
    #[command(skip)]
    Delete { path: String },
}

#[derive(Default, serde::Serialize, Deserialize)]
pub(crate) struct Output {
    text: String,
    // Keep search diagnostics out of stdout when piping paths to another program.
    notes: String,
    image: Option<String>,
    versions: Versions,
    #[serde(skip)]
    change: Option<files::Change>,
}

impl Request {
    fn write_path(&self) -> Option<&str> {
        match self {
            Self::Edit { path, .. }
            | Self::Write { path, .. }
            | Self::Mkdir { path }
            | Self::Move { path, .. }
            | Self::Delete { path } => Some(path),
            _ => None,
        }
    }

    fn versions_for(&self, root: &std::path::Path, known: &Versions) -> Versions {
        let Some(path) = self.write_path() else {
            return Versions::new();
        };
        let source = root.join(path);
        if matches!(self, Self::Move { .. }) {
            known
                .iter()
                .filter(|(p, _)| p.starts_with(&source))
                .map(|(p, h)| (p.clone(), *h))
                .collect()
        } else {
            known
                .get(&source)
                .map(|hash| Versions::from([(source, *hash)]))
                .unwrap_or_default()
        }
    }
    fn prepare(
        self,
        image_limit: usize,
        skills: &[PathBuf],
        stopped: impl Fn() -> bool,
    ) -> Result<Output> {
        let root = env::current_dir()?.canonicalize()?;
        match self {
            Self::Symbols {
                path,
                language,
                offset,
                limit,
            } => Ok(Output {
                text: symbols::outline(
                    &root,
                    &path,
                    language,
                    offset.unwrap_or(1),
                    limit.unwrap_or(200),
                    stopped,
                )?,
                ..Output::default()
            }),
            Self::Read {
                path,
                files,
                offset,
                limit,
            } => files::read(
                &root,
                skills,
                path,
                files,
                offset.unwrap_or(1),
                limit.unwrap_or(200),
            ),
            Self::Mkdir { path } => files::manage(&root, &path, None, true),
            Self::Move { path, to } => files::manage(&root, &path, Some(&to), false),
            Self::Delete { path } => files::manage(&root, &path, None, false),
            Self::ViewImage { path } => {
                let target = files::target(&root, &path)?;
                let url = crate::tui::project_image(&target, image_limit)?;
                Ok(Output {
                    text: format!("{path} · {}", crate::attachments::describe(&url)),
                    image: Some(url),
                    ..Output::default()
                })
            }
            Self::Edit {
                path,
                old,
                new,
                edits,
            } => {
                let edits = match (old, new, edits) {
                    (Some(old), Some(new), None) => vec![files::Edit { old, new }],
                    (None, None, Some(edits)) => edits,
                    _ => anyhow::bail!("provide old and new or edits"),
                };
                files::prepare(&root, &path, true, |original| {
                    files::replace(original, edits)
                })
            }
            Self::Write {
                path,
                content,
                overwrite,
            } => files::prepare(&root, &path, overwrite, |_| Ok(content)),
            Self::Glob {
                pattern,
                path,
                limit,
            } => search::run(
                &root,
                path,
                Some(pattern),
                limit,
                search::Query::Paths,
                stopped,
            ),
            Self::Search {
                pattern,
                path,
                glob,
                literal,
                context,
                mode,
                limit,
            } => search::run(
                &root,
                path,
                glob,
                limit,
                search::Query::text(pattern, literal, context, mode)?,
                stopped,
            ),
            Self::AstSearch {
                pattern,
                language,
                path,
                glob,
                limit,
            } => search::run(
                &root,
                path,
                glob,
                limit,
                search::Query::ast(pattern, language)?,
                stopped,
            ),
            Self::Bash { .. } => anyhow::bail!("expected a native tool"),
        }
    }
}

impl Tool {
    pub(crate) fn run(self) -> Result<()> {
        use std::io::{self, IsTerminal, Write};
        // Only read-only variants are exposed by clap. Never commit or export session state.
        let output = self.request.prepare(0, &[], || false)?;
        eprint!("{}", output.notes);
        let mut text = bash::redact_output(&output.text);
        let mut stdout = io::stdout().lock();
        if stdout.is_terminal() {
            text = crate::style::clean(&text);
        }
        if let Err(err) = stdout.write_all(text.as_bytes())
            && err.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(err.into());
        }
        Ok(())
    }
}

async fn native(
    request: Request,
    image_limit: usize,
    skills: std::sync::Arc<[PathBuf]>,
    versions: &Versions,
) -> Result<Output> {
    // Dropping the receiver stops long walks. Only this task can commit a staged change.
    let (send, recv) = tokio::sync::oneshot::channel();
    let versions = request.versions_for(&env::current_dir()?, versions);
    std::thread::Builder::new()
        .name("novi-native".into())
        .spawn(move || {
            let stopped = || send.is_closed();
            let result = request
                .prepare(image_limit, &skills, stopped)
                .and_then(|mut output| {
                    let change = output.change.take();
                    if let Some(files::Change::Manage {
                        path, to: Some(to), ..
                    }) = &change
                        && let Some(hash) = versions.get(path)
                    {
                        output.versions.insert(to.clone(), *hash);
                    }
                    let plan = change.map(|c| c.verify(&versions, stopped)).transpose()?;
                    Ok((output, plan))
                });
            let _ = send.send(result);
        })?;
    let result = tokio::time::timeout(Duration::from_secs(120), recv)
        .await
        .inspect_err(|_| events::tool_timeout())
        .context("native tool timed out")?;
    let (mut output, plan) = result.context("native worker stopped")??;
    if let Some(plan) = plan {
        tokio::task::yield_now().await;
        plan.commit()?;
    }
    output.text.push_str(&output.notes);
    Ok(output)
}

pub(crate) async fn worker(raw: &str, image_limit: usize, versions: Versions) -> Result<Output> {
    let request: Request = serde_json::from_str(raw)?;
    native(request, image_limit, Default::default(), &versions).await
}

#[derive(Default)]
struct ToolCompletion {
    post_hook: Option<Value>,
    unknown: bool,
}

impl Agent {
    pub(super) async fn run_tools(
        &mut self,
        turn: &mut Turn,
        mut cache: Option<Cache>,
        steered: &[usize],
        remaining: &mut usize,
    ) -> Result<Option<super::goal::Signal>> {
        let signal = self
            .goal
            .as_ref()
            .and_then(|goal| goal.signal(turn, &self.model));
        self.session.checkpoint(&turn.items, &[], None)?;
        self.acknowledge_steering(steered);
        if let Some(signal) = signal {
            return Ok(Some(signal));
        }
        let mut images = Vec::new();
        let mut warning = None;
        for (pos, &index) in turn.calls.iter().enumerate() {
            if let Some(goal) = &self.goal
                && (warning.is_some() || goal.pending()?)
            {
                let reason = if warning.is_some() {
                    "[not run; previous Bash outcome unknown]"
                } else {
                    "[not run; goal control pending]"
                };
                for &i in &turn.calls[pos..] {
                    turn.items.push(json!({"type":"function_call_output","call_id":turn.items[i]["call_id"],"output":reason}));
                }
                self.session.checkpoint(&turn.items, &images, None)?;
                break;
            }
            let call = &turn.items[index];
            events::boundary().await?;
            events::tool_start(call, &self.model)?;
            events::boundary().await?;
            let display = ToolDisplay::new(call, self.model.config.key.as_deref());
            let mut completion = ToolCompletion::default();
            let output = self
                .invoke(
                    call,
                    &display,
                    (&mut cache, remaining),
                    &mut images,
                    &turn.items,
                    &mut completion,
                )
                .await?;
            let output = self.model.redact(output);
            if self.goal.is_some() && completion.unknown {
                use crate::style::{fit, single};
                let command = fit(&single(&display.command), 120);
                let detail = fit(&single(output.lines().last().unwrap_or_default()), 160);
                warning = Some(format!(
                    "Goal continues · Bash outcome unknown · {command} · {detail}"
                ));
            }
            if crate::tui::active() {
                crate::tui::tool(display, &output);
            } else {
                self.ui.result(&output, Some(&display));
            }
            let file = bash::archive(&self.session.transcript.dir, &output);
            let output = bash::truncate_middle(
                output,
                self.model.config.tool_output_max_chars,
                file.as_deref(),
            );
            let mut result = json!({
                "type": "function_call_output",
                "call_id": call["call_id"],
                "output": output
            });
            if let Some(name) = file {
                result["output_file"] = name.into();
            }
            turn.items.push(result);
            // Commit the result before publishing it. A lost reader must not turn
            // a completed side effect into an unknown one on resume.
            self.session.checkpoint(&turn.items, &images, None)?;
            let delivery = events::tool_end(&output);
            if let Some(payload) = completion.post_hook {
                crate::extensions::notify(&self.model.config.hooks.post_bash, payload).await;
            }
            delivery?;
        }
        // Keep all tool results adjacent, including for Chat and Anthropic.
        turn.items
            .extend(images.into_iter().map(crate::session::image_message));
        if let Some(warning) = warning {
            crate::tui::notice(&warning, crate::style::Tone::Warn);
            turn.items.push(crate::transcript::message(
                "developer",
                "[harness] Bash outcome unknown. Inspect partial effects and continue safely. Do not assume success and do not replay the command.",
            ));
        }
        Ok(None)
    }

    async fn invoke(
        &mut self,
        call: &Value,
        display: &ToolDisplay,
        cache: (&mut Option<Cache>, &mut usize),
        images: &mut Vec<(String, String)>,
        batch: &[Value],
        completion: &mut ToolCompletion,
    ) -> Result<String> {
        let name = call["name"].as_str().unwrap_or_default();
        if definition(name).is_none() {
            return Ok("Unknown tool; nothing was run.".into());
        }
        let raw = call["arguments"].as_str().unwrap_or_default();
        // Decode directly into the enum so duplicate fields are rejected. Only registered
        // names can reach this point and positional arrays are never valid tool arguments.
        let encoded = format!(r#"{{"{name}":{raw}}}"#);
        let request = match serde_json::from_str::<Request>(&encoded) {
            Ok(request) if raw.trim_start().starts_with('{') => request,
            _ => return Ok(format!("{name}: invalid arguments; nothing was run")),
        };
        if !crate::policy::allows(name)
            || request
                .write_path()
                .is_some_and(|path| !crate::policy::writable(path))
            || matches!(&request,Request::Move{to,..} if !crate::policy::writable(to))
            || matches!(&request,Request::Bash{command,..} if !crate::policy::command_allowed(command))
        {
            if self.goal.is_some() {
                events::tool_denied();
                return Ok(Denied::Policy.to_string());
            }
            return Err(Denied::Policy.into());
        }
        let (command, timeout) = match &request {
            Request::Bash {
                command, timeout_s, ..
            } => {
                let timeout = timeout_s.unwrap_or(120);
                if !(1..=86400).contains(&timeout)
                    || command.trim().is_empty()
                    || command.contains('\0')
                {
                    return Ok(
                        "bash: expected a command and timeout_s in 1..86400; nothing was run"
                            .into(),
                    );
                }
                (command.clone(), timeout)
            }
            Request::ViewImage { .. } if images.len() >= 8 => {
                return Ok("view_image: at most 8 images per step".into());
            }
            _ => (format!("{name} {raw}"), 120),
        };
        let model = &self.model;
        let cfg = &model.config;
        let mut remote = self.session.info.ssh().cloned();
        // Decide before confirmation and hooks so they show the actual workspace.
        if remote.is_some()
            && let Request::Read { path, files, .. } = &request
        {
            let mut names = path.iter().chain(files.iter().flatten());
            let is_skill = |name: &String| {
                self.skill_paths
                    .iter()
                    .chain(&self.turn_skills)
                    .any(|p| p.as_os_str() == name.as_str())
            };
            if names.clone().any(is_skill) {
                if !names.all(is_skill) {
                    return Ok("read: use separate calls for local skills and SSH files".into());
                }
                remote = None;
            }
        }
        let cwd = match &remote {
            Some(workspace) => workspace.label(),
            None => env::current_dir()?.display().to_string(),
        };
        let label = if name == "bash" { "Bash" } else { name };
        if !crate::tui::active() && !crate::cli::events::active() {
            if self.ui.live {
                self.ui.command(display, timeout);
            } else if !display.description.is_empty() {
                eprintln!("bash: {:?}", display.description);
            }
        }
        if self.ask {
            ensure!(self.terminal, Denied::Disabled(label.to_owned()));
            let allowed = if name == "bash" {
                bash::confirm(&command, timeout, true, remote.as_ref()).await?
            } else {
                bash::confirm_message(format!("cwd: {cwd:?} · {timeout}s\n{command:?}\nRun native tool and send output to the model? [y/N]")).await?
            };
            ensure!(allowed, "{label} denied; command not run");
        }
        // Existing blocking policies inspect the full approved operation, never the short preview.
        let mut payload = if cfg.hooks.pre_bash.is_empty() && cfg.hooks.post_bash.is_empty() {
            Value::Null
        } else {
            json!({"event":"pre_bash","session":self.session.info.id,"cwd":cwd,"command":command,"timeout_s":timeout,"tool":name})
        };
        for hook in &cfg.hooks.pre_bash {
            if let Err(err) = hook.run(&payload).await {
                let why = model.redact(crate::style::single(&err.to_string()));
                events::tool_denied();
                return Ok(format!(
                    "pre_bash rejected or failed; command not run · {why}"
                ));
            }
        }
        // Only this call can have side effects if the batch is interrupted.
        {
            let guard = self.goal.as_ref().map(|goal| goal.admit()).transpose()?;
            if matches!(guard, Some(None)) {
                events::tool_cancelled();
                return Ok("[not run; goal control pending]".into());
            }
            self.session
                .checkpoint(batch, images, call["call_id"].as_str())?;
        }
        events::tool_executing();
        let mut change = match &request {
            Request::Mkdir { .. } => Some("directories_created"),
            Request::Move { .. } => Some("moved"),
            Request::Delete { .. } => Some("deleted"),
            Request::Write {
                overwrite: false, ..
            } => Some("created"),
            Request::Write { .. } | Request::Edit { .. } => Some("modified"),
            _ => None,
        };
        let commands = if name == "bash" {
            bash::command_names(&command, cfg.key.as_deref())
        } else {
            Vec::new()
        };
        self.session.info.tool_calls = self.session.info.tool_calls.saturating_add(1);
        if events::run_id().is_some() {
            self.session.save_info()?;
        }
        crate::tui::session_status(&self.session.info, cfg);
        crate::cli::events::usage(&self.session.info);
        if let Err(e) = self.session.info.record_tool(&cfg.model, name, commands) {
            crate::tui::line!("novi: could not save tool usage: {e}");
        }
        crate::tui::start_tool(display);
        let started = Instant::now();
        let (output, exit_code) = if let Request::Bash { .. } = request {
            let dir = self.session.transcript.dir.clone();
            let run = bash::run_command(
                &command,
                Some(&dir),
                timeout,
                cfg.key.as_deref(),
                remote.as_ref(),
            );
            match self
                .ui
                .activity(display.activity())
                .wait(Cache::during(cache, model, &mut self.session, run))
                .await
            {
                Ok((text, code, timed_out)) => {
                    completion.unknown = timed_out || code.is_none();
                    if timed_out {
                        events::tool_timeout();
                    }
                    (text, code)
                }
                Err(e) => {
                    completion.unknown = true;
                    (
                        format!("bash: {e}; check for partial effects before retrying"),
                        None,
                    )
                }
            }
        } else {
            let run = async {
                if let Some(workspace) = remote {
                    let versions =
                        request.versions_for(std::path::Path::new(&workspace.cwd), &self.versions);
                    let job = crate::remote::Job::Native {
                        request: encoded,
                        image_limit: cfg.image_limit,
                        versions,
                    };
                    let output: Output = workspace.run(job, timeout).await?;
                    if let Some(url) = &output.image {
                        ensure!(
                            name == "view_image"
                                && crate::attachments::image_info(url).is_some_and(
                                    |(size, dimensions)| {
                                        size <= cfg.image_limit
                                            && dimensions.is_some_and(|(w, h)| {
                                                u64::from(w) * u64::from(h) <= 40_000_000
                                            })
                                    }
                                ),
                            "invalid SSH image"
                        );
                    }
                    return Ok(output);
                }
                let skills = if name == "read" && !self.turn_skills.is_empty() {
                    self.skill_paths
                        .iter()
                        .chain(&self.turn_skills)
                        .cloned()
                        .collect()
                } else {
                    self.skill_paths.clone()
                };
                native(request, cfg.image_limit, skills, &self.versions).await
            };
            let result = self
                .ui
                .activity(display.activity())
                .wait(Cache::during(cache, model, &mut self.session, run))
                .await;
            let (text, code) = match result {
                Ok(result) => {
                    if change == Some("modified")
                        && !result.versions.is_empty()
                        && result
                            .versions
                            .iter()
                            .all(|(path, version)| self.versions.get(path) == Some(version))
                    {
                        change = None;
                    }
                    self.versions.extend(result.versions);
                    if let Some(url) = result.image {
                        images.push((
                            call["call_id"]
                                .as_str()
                                .context("missing image call ID")?
                                .to_owned(),
                            url,
                        ));
                    }
                    (result.text, 0)
                }
                // Local native timeouts happen before plan.commit(), so no change was applied.
                Err(err) => (format!("{name}: {err:#}"), 1),
            };
            let safe = bash::redact_output(&text);
            (
                format!(
                    "{}\n{}",
                    safe.trim_end(),
                    bash::exit_status(code, started.elapsed())
                ),
                Some(code),
            )
        };
        events::tool_completed(exit_code, change);
        if !cfg.hooks.post_bash.is_empty() {
            payload["event"] = json!("post_bash");
            payload["status"] = json!(output.lines().last());
            payload["exit_code"] = json!(exit_code);
            payload["duration_s"] = json!(started.elapsed().as_secs_f64());
            completion.post_hook = Some(payload);
        }
        Ok(output)
    }
}
