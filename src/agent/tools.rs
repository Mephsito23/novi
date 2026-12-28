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
            for field in ["language", "pattern", "path", "glob"] {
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
            Self::Edit { path, .. } | Self::Write { path, .. } => Some(path),
            _ => None,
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
    tokio::task::spawn_blocking(move || {
        let result = request.prepare(image_limit, &skills, || send.is_closed());
        let _ = send.send(result);
    });
    let result = tokio::time::timeout(Duration::from_secs(120), recv)
        .await
        .context("native tool timed out")?;
    let mut output = result.context("native worker stopped")??;
    if let Some(change) = output.change.take() {
        change.commit(versions)?;
    }
    output.text.push_str(&output.notes);
    Ok(output)
}

pub(crate) async fn worker(
    raw: &str,
    image_limit: usize,
    version: Option<[u8; 32]>,
) -> Result<Output> {
    let request: Request = serde_json::from_str(raw)?;
    let mut versions = Versions::new();
    if let (Some(path), Some(hash)) = (request.write_path(), version) {
        versions.insert(env::current_dir()?.canonicalize()?.join(path), hash);
    }
    native(request, image_limit, Default::default(), &versions).await
}

impl Agent {
    pub(super) async fn run_tools(
        &mut self,
        turn: &mut Turn,
        mut cache: Option<Cache>,
        steered: &[usize],
    ) -> Result<()> {
        self.session.checkpoint(&turn.items, None)?;
        crate::tui::consume_steered(steered, &mut self.turn_skills);
        let mut images = Vec::new();
        for &index in &turn.calls {
            let call = &turn.items[index];
            events::tool_start(call, &self.model)?;
            let display = ToolDisplay::new(call, self.model.config.key.as_deref());
            let output = self
                .invoke(call, &display, &mut cache, &mut images, &turn.items)
                .await?;
            let output = self.model.redact(output);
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
            events::tool_end(&output)?;
            let mut result = json!({
                "type": "function_call_output",
                "call_id": call["call_id"],
                "output": output
            });
            if let Some(name) = file {
                result["output_file"] = name.into();
            }
            turn.items.push(result);
            self.session.checkpoint(&turn.items, None)?;
        }
        // Keep all tool results adjacent, including for Chat and Anthropic.
        turn.items.extend(images);
        Ok(())
    }

    async fn invoke(
        &mut self,
        call: &Value,
        display: &ToolDisplay,
        cache: &mut Option<Cache>,
        images: &mut Vec<Value>,
        batch: &[Value],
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
        if !self.yes {
            ensure!(
                self.terminal,
                "{label} requires terminal confirmation or --yes; nothing was run"
            );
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
                return Ok(format!(
                    "pre_bash rejected or failed; command not run · {why}"
                ));
            }
        }
        // Only this call can have side effects if the batch is interrupted.
        self.session.checkpoint(batch, call["call_id"].as_str())?;
        let commands = if name == "bash" {
            bash::command_names(&command, cfg.key.as_deref())
        } else {
            Vec::new()
        };
        self.session.info.tool_calls = self.session.info.tool_calls.saturating_add(1);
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
            self.ui
                .activity(display.activity())
                .wait(Cache::during(cache, model, &mut self.session, run))
                .await
                .unwrap_or_else(|e| {
                    (
                        format!("bash: {e}; check for partial effects before retrying"),
                        None,
                    )
                })
        } else {
            let run = async {
                if let Some(workspace) = remote {
                    let version = request.write_path().and_then(|path| {
                        self.versions
                            .get(&PathBuf::from(&workspace.cwd).join(path))
                            .copied()
                    });
                    let job = crate::remote::Job::Native {
                        request: encoded,
                        image_limit: cfg.image_limit,
                        version,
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
                    self.versions.extend(result.versions);
                    if let Some(url) = result.image {
                        images.push(json!({"type":"message","role":"user","source":"view_image","content":[
                            {"type":"input_text","text":format!("[harness] view_image result for {}",call["call_id"])},
                            {"type":"input_image","image_url":url}
                        ]}));
                    }
                    (result.text, 0)
                }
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
        if !cfg.hooks.post_bash.is_empty() {
            payload["event"] = json!("post_bash");
            payload["status"] = json!(output.lines().last());
            payload["exit_code"] = json!(exit_code);
            payload["duration_s"] = json!(started.elapsed().as_secs_f64());
            crate::extensions::notify(&cfg.hooks.post_bash, payload).await;
        }
        Ok(output)
    }
}
