use crate::{
    agent::Agent,
    config::Config,
    read_input,
    session::{self, Session},
    style::{Theme, Ui, clean},
    tui,
    ui::Footer,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use std::{
    env,
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

#[derive(Parser)]
#[command(
    version,
    about = "Run a task, read one from stdin, or start a conversation.",
    after_help = "Config: ~/.novi/config.json\nEnvironment: OPENAI_API_KEY, OPENAI_BASE_URL, NOVI_MODEL, NOVI_MAX_TURNS\nType /help in a conversation for local commands."
)]
struct Cli {
    /// Allow Bash commands without confirmation (no sandbox)
    #[arg(long)]
    yes: bool,
    /// Run one non-interactive task
    #[arg(short = 'p', long)]
    print: bool,
    /// Emit newline-delimited JSON events instead of plain answers
    #[arg(long, requires = "print")]
    json: bool,
    /// Load this repository's instructions, skills and command templates
    #[arg(long)]
    trust_project: bool,
    /// Override the configured model for this process
    #[arg(long)]
    model: Option<String>,
    /// Continue the latest session in this directory
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    cont: bool,
    /// Resume a unique ID or prefix, or pick from this directory
    #[arg(long, value_name = "ID")]
    resume: Option<Option<String>>,
    /// Continue in a copy of the selected session
    #[arg(long)]
    fork: bool,
    #[command(subcommand)]
    command: Option<Command>,
    #[arg(trailing_var_arg = true)]
    task: Vec<String>,
}

#[derive(Subcommand)]
enum Command {
    /// List or manage saved sessions locally, without calling a model
    Sessions(Sessions),
    /// Serve one ACP v1 text session over stdio in this directory
    Acp {
        #[arg(long)]
        yes: bool,
    },
    /// List configured stdio servers, inspect tools or make one call
    #[command(subcommand)]
    Mcp(crate::extensions::Mcp),
    /// List models from the configured service
    Models,
    /// Verify connectivity by listing models
    Check,
    /// Inspect opt-in redacted request records
    Trace {
        id: String,
        #[arg(long)]
        request: Option<usize>,
    },
    /// Preview aged trash, tool outputs and model cache; --apply permanently removes them
    Gc {
        #[arg(long, default_value_t = 30)]
        days: u32,
        #[arg(long, conflicts_with = "dry_run")]
        apply: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Show source update instructions or install a reviewed full Git revision
    Update {
        #[arg(long)]
        rev: Option<String>,
    },
    /// Validate local configuration without contacting the service
    Doctor,
    /// Sum usage for this folder, or all sessions
    Stats {
        #[arg(long)]
        all: bool,
    },
}

#[derive(Args)]
struct Sessions {
    #[command(subcommand)]
    action: Option<Action>,
    /// Include all projects and legacy sessions
    #[arg(long, global = true)]
    all: bool,
    /// List sessions in trash instead
    #[arg(long, global = true)]
    trash: bool,
    /// Print the list as JSON
    #[arg(long, global = true)]
    json: bool,
    #[arg(long, global = true, default_value_t = 30)]
    limit: usize,
}

#[derive(Subcommand)]
enum Action {
    /// List sessions, most recently active first
    List,
    /// Print session metadata
    Show { id: String },
    /// Export Markdown or self-contained HTML; never overwrite a file
    Export {
        id: String,
        #[arg(long)]
        html: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Set a local title without asking the model
    Rename {
        id: String,
        #[arg(required = true)]
        title: Vec<String>,
    },
    /// Create an independent copy and print its ID
    Fork { id: String },
    /// Move a session to trash
    #[command(alias = "delete")]
    Rm {
        id: String,
        #[arg(short, long)]
        yes: bool,
    },
    /// Return a trashed session to the active list
    Restore { id: String },
}

async fn confirm_delete(id: &str, terminal: bool) -> Result<()> {
    ensure!(
        terminal,
        "deletion requires a terminal or sessions rm ID -y"
    );
    let question = format!("Move session {id} to trash? [y/N]");
    let yes = if tui::active() {
        tui::confirm(question).await?
    } else {
        eprint!("{question} ");
        read_input(false).await?.trim().eq_ignore_ascii_case("y")
    };
    ensure!(yes, "cancelled");
    Ok(())
}

fn export(session: &Session, path: Option<PathBuf>, html: bool) -> Result<()> {
    let content = if html
        || path
            .as_ref()
            .and_then(|p| p.extension())
            .is_some_and(|s| s.eq_ignore_ascii_case("html"))
    {
        session.html()?
    } else {
        session.markdown()?
    };
    if let Some(path) = path {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(content.as_bytes())?;
        tmp.persist_noclobber(&path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        tui::line!("exported {}", path.display());
    } else {
        if tui::active() && io::stdout().is_terminal() {
            tui::line!("{}", clean(&content));
        } else {
            print!("{content}");
        }
    }
    Ok(())
}

impl Sessions {
    async fn run(self, terminal: bool) -> Result<()> {
        match self.action.unwrap_or(Action::List) {
            Action::List => {
                let mut rows = session::list(self.all || self.trash, self.trash)?;
                rows.truncate(self.limit);
                if self.json {
                    println!("{}", serde_json::to_string(&rows)?);
                } else if rows.is_empty() {
                    println!("No sessions. Try novi sessions --all.");
                } else {
                    for row in rows {
                        print!("{}", row.label());
                        if self.all || self.trash {
                            print!(
                                "  {}",
                                row.cwd
                                    .as_ref()
                                    .map_or("[legacy]".into(), |p| p.display().to_string())
                            );
                        }
                        println!();
                    }
                }
            }
            Action::Show { id } => println!(
                "{}",
                serde_json::to_string_pretty(&Session::open(&id)?.info)?
            ),
            Action::Export { id, output, html } => export(&Session::open(&id)?, output, html)?,
            Action::Rename { id, title } => Session::open(&id)?.rename(&title.join(" "))?,
            Action::Fork { id } => println!("{}", Session::open(&id)?.fork()?.info.id),
            Action::Rm { id, yes } => {
                let session = Session::open(&id)?;
                let id = &session.info.id;
                if !yes {
                    tui::line!("{}", session.info.label());
                    confirm_delete(id, terminal).await?;
                }
                session.trash()?;
                tui::line!("moved to trash; restore with novi sessions restore {id}");
            }
            Action::Restore { id } => session::restore(&id)?,
        }
        Ok(())
    }
}

async fn pick(ui: Ui) -> Result<String> {
    let mut all = false;
    if tui::active() {
        loop {
            let rows = session::list(all, false)?;
            ensure!(
                !rows.is_empty(),
                "no sessions here; try novi sessions --all"
            );
            let action = tui::read(ui, Footer::idle(""), Some(&rows))
                .await?
                .context("cancelled")?
                .text;
            if action == "toggle-all" {
                all = !all;
                continue;
            }
            if let Some(id) = action.strip_prefix("trash ") {
                let session = Session::open(id)?;
                confirm_delete(id, true).await?;
                session.trash()?;
                continue;
            }
            if let Some((id, title)) = action
                .strip_prefix("rename ")
                .and_then(|s| s.split_once(' '))
            {
                Session::open(id)?.rename(title)?;
                continue;
            }
            return Ok(action);
        }
    }
    let rows = session::list(false, false)?;
    ensure!(
        !rows.is_empty(),
        "no sessions here; try novi sessions --all"
    );
    for (i, row) in rows.iter().enumerate() {
        tui::line!("{:3}  {}", i + 1, row.label());
    }
    eprint!("Session number or ID (Enter cancels): ");
    let line = read_input(false).await?;
    let value = line.trim();
    ensure!(!value.is_empty(), "cancelled");
    if let Ok(n) = value.parse::<usize>()
        && let Some(row) = n.checked_sub(1).and_then(|i| rows.get(i))
    {
        return Ok(row.id.clone());
    }
    Ok(value.to_owned())
}

struct Console {
    ui: Ui,
    yes: bool,
    terminal: bool,
    max_turns: usize,
    active: Option<Agent>,
    project: crate::project::Project,
    model: Option<String>,
    effort: Option<Option<String>>,
}

impl Console {
    fn switch(&mut self, session: Session, mut config: Config) -> Result<()> {
        if let Some(model) = &self.model {
            config.select(model)?;
        }
        if let Some(effort) = &self.effort {
            config.reasoning_effort = effort.clone();
        }
        self.active = Some(Agent::new(
            session,
            config,
            self.yes,
            self.terminal,
            self.max_turns,
            self.ui,
            &self.project.context,
        )?);
        Ok(())
    }

    fn current(&mut self) -> Result<&mut Session> {
        self.active
            .as_mut()
            .map(|a| &mut a.session)
            .context("no session; send a message or use /resume")
    }

    fn resume(&mut self, id: &str, fork: bool) -> Result<()> {
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.session.info.id == id)
            && !fork
        {
            self.ui.notice("Already in this session");
            return Ok(());
        }
        let session = Session::open(id)?;
        session.check_cwd()?;
        let config = Config::load()?;
        if session.info.cwd.is_none() {
            tui::line!("legacy session: next message binds it to this directory");
        }
        if self.terminal {
            tui::clear();
            self.ui.resume(&session);
        }
        self.switch(if fork { session.fork()? } else { session }, config)
    }

    async fn local(&mut self, line: &str) -> Result<()> {
        let (cmd, arg) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let arg = arg.trim();
        match cmd {
            "/help" => tui::help(self.ui),
            "/mcp" => {
                use crate::extensions::Mcp;
                let args = arg.split_whitespace().collect::<Vec<_>>();
                let action = match args.as_slice() {
                    [] => Mcp::List,
                    [server, ..] if args.len() <= 2 => Mcp::Tools {
                        server: server.to_string(),
                        tool: args.get(1).map(|s| s.to_string()),
                    },
                    _ => bail!("usage: /mcp [server [tool]]"),
                };
                tui::work(true, async {
                    tui::line!("{}", serde_json::to_string_pretty(&action.run().await?)?);
                    Ok(())
                })
                .await?;
            }
            "/login" | "/logout" => crate::account::change(arg, cmd == "/login").await?,
            "/thinking" => tui::thinking(arg)?,
            "/effort" => {
                ensure!(
                    matches!(
                        arg,
                        "minimal" | "low" | "medium" | "high" | "xhigh" | "none" | "default"
                    ),
                    "usage: /effort default|none|minimal|low|medium|high|xhigh"
                );
                let effort = (arg != "default").then(|| arg.to_owned());
                if let Some(agent) = &mut self.active {
                    agent.model.config.reasoning_effort = effort.clone();
                }
                self.effort = Some(effort);
                self.ui.notice(&format!("Effort: {arg}"));
            }
            "/model" => {
                if arg.is_empty() {
                    let cfg = Config::load()?;
                    tui::work(true, async {
                        tui::phase("Loading models");
                        let models = crate::model::catalog(&cfg).await?;
                        tui::models(models);
                        Ok(())
                    })
                    .await?;
                    return Ok(());
                }
                if let Some(agent) = &mut self.active {
                    agent.switch_model(arg)?;
                } else {
                    Config::load()?.select(arg)?;
                }
                self.model = Some(arg.to_owned());
                tui::image_budget(arg)?;
                self.ui.notice(&format!("Model: {arg}"));
            }
            "/copy" => {
                let mut replies = vec![];
                self.current()?.visit_history(|item| {
                    if item["role"] == "assistant" {
                        let text = session::content_text(&item["content"]);
                        if !text.trim().is_empty() {
                            replies.push(text);
                        }
                    }
                })?;
                let code = arg == "code" || arg.starts_with("code ");
                let n = arg.strip_prefix("code").unwrap_or(arg).trim();
                let index = if n.is_empty() {
                    0
                } else {
                    n.parse::<usize>()?
                        .checked_sub(1)
                        .context("numbering starts at 1")?
                };
                let text = if code {
                    let blocks = crate::markdown::blocks(replies.last().context("no replies")?);
                    if blocks.len() > 1 && n.is_empty() {
                        for (i, b) in blocks.iter().enumerate() {
                            tui::line!(
                                "  /copy code {}   {}",
                                i + 1,
                                crate::style::fit(&crate::style::single(b), 50)
                            );
                        }
                        return Ok(());
                    }
                    blocks
                        .into_iter()
                        .nth(index)
                        .context("no such code block")?
                } else {
                    replies
                        .into_iter()
                        .rev()
                        .nth(index)
                        .context("no such reply")?
                };
                tui::copy(clean(&text))?;
                self.ui.notice("Copied");
            }
            "/vim" => self
                .ui
                .notice(if tui::vim(arg)? { "Vim on" } else { "Vim off" }),
            "/trust" => self.ui.notice(&format!(
                "{} · {}",
                self.project.root.display(),
                if self.project.trusted {
                    "trusted"
                } else {
                    "untrusted · restart with --trust-project to enable project files"
                }
            )),
            "/skills" => {
                let mut count = 0;
                for (name, c) in &self.project.commands {
                    if c.skill {
                        tui::line!("  {name}  {}", c.about);
                        count += 1;
                    }
                }
                self.ui.notice(&format!("{count} skills"));
            }
            "/status" | "/usage" => {
                if self.active.is_none() && cmd == "/status" {
                    let cfg = Config::load()?;
                    self.ui.notice(&format!(
                        "{} · {} · {} · credential {} · {} extensions",
                        self.model.as_ref().unwrap_or(&cfg.model),
                        cfg.provider.name(),
                        cfg.endpoint.origin().ascii_serialization(),
                        if cfg.key.is_some() {
                            "configured"
                        } else {
                            "none"
                        },
                        self.project.commands.len()
                    ));
                    return Ok(());
                }
                let agent = self
                    .active
                    .as_ref()
                    .context("no session; send a message or use /resume")?;
                self.ui.status(
                    &agent.footer(),
                    &agent.session.info,
                    agent.model.config.provider.name(),
                );
                if cmd == "/status" {
                    let cfg = &agent.model.config;
                    tui::line!(
                        "  Gateway       {} · credential {} · {} extensions",
                        cfg.endpoint.origin().ascii_serialization(),
                        if cfg.key.is_some() {
                            "configured"
                        } else {
                            "none"
                        },
                        self.project.commands.len()
                    );
                }
            }
            "/mouse" => {
                let enabled = tui::mouse(arg)?;
                self.ui.notice(if enabled {
                    "Mouse on · wheel scrolls the conversation"
                } else {
                    "Mouse off · use the terminal to select text"
                });
            }
            "/theme" => {
                if arg.is_empty() && tui::active() {
                    tui::pick_theme();
                    return Ok(());
                }
                let theme = match arg {
                    "light" => Theme::Light,
                    "dark" => Theme::Dark,
                    "auto" => Theme::Auto,
                    _ => bail!("usage: /theme auto|dark|light"),
                };
                crate::config::save_preference("theme", arg.into())?;
                self.ui = Ui::new(theme);
                if let Some(agent) = &mut self.active {
                    agent.ui = self.ui;
                }
                self.ui.notice(&format!("Theme: {arg} · saved"));
            }
            "/sessions" => {
                let rows = session::list(arg == "--all", false)?;
                if rows.is_empty() {
                    tui::line!(
                        "No sessions here. Use /sessions --all to include other directories."
                    );
                }
                for row in rows {
                    tui::line!("{}", row.label());
                }
            }
            "/new" | "/clear" if arg.is_empty() => {
                self.active = None;
                tui::clear();
                self.ui.notice("empty context; previous session kept");
            }
            "/resume" => {
                let id = if arg.is_empty() {
                    pick(self.ui).await?
                } else {
                    arg.to_owned()
                };
                self.resume(&id, false)?;
            }
            "/fork" | "/branch" => {
                let branch = self.current()?.fork()?;
                self.switch(branch, Config::load()?)?;
            }
            "/rename" => self.current()?.rename(arg)?,
            "/export" => export(
                self.current()?,
                (!arg.is_empty()).then(|| arg.into()),
                false,
            )?,
            "/context" if tui::active() && arg.is_empty() => {
                let agent = self
                    .active
                    .as_mut()
                    .context("no session; send a message or use /resume")?;
                let path = agent.session.transcript.path();
                // Reject missing files and symlinks before handing a path to the editor.
                session::read(&path)?.context("missing transcript.json")?;
                let result = tui::edit(&path).await;
                let changed = agent.session.transcript.refresh()?;
                if changed {
                    agent.estimate_context(false);
                }
                result?;
                self.ui.notice(if changed {
                    "Your edits are sent with the next message."
                } else {
                    "The context is unchanged."
                });
            }
            "/context" if arg.is_empty() || arg == "show" => {
                let current = self.current()?;
                tui::line!(
                    "{}\n{}",
                    current.info.label(),
                    current.transcript.path().display()
                );
                tui::line!(
                    "{} items · {} input ({} cached) · {} output tokens",
                    current.transcript.items().len(),
                    current.info.input_tokens,
                    current.info.cached_tokens,
                    current.info.output_tokens
                );
                let mut visible: Vec<_> = current
                    .transcript
                    .items()
                    .iter()
                    .filter(|i| i["type"] != "reasoning")
                    .cloned()
                    .collect();
                for item in &mut visible {
                    if let Some(parts) = item["content"].as_array_mut() {
                        for part in parts {
                            if part["type"] == "input_image" {
                                part["image_url"] = serde_json::json!("[image]");
                            }
                        }
                    }
                }
                tui::line!("{}", serde_json::to_string_pretty(&visible)?);
            }
            "/delete" if arg.is_empty() => {
                let id = self.current()?.info.id.clone();
                confirm_delete(&id, self.terminal).await?;
                self.current()?.trash()?;
                self.active = None;
                tui::line!("moved to trash; restore with novi sessions restore {id}");
            }
            _ => bail!(
                "unknown command or arguments: {cmd}.{} Use /help or // for literal text.",
                tui::suggest(cmd)
            ),
        }
        Ok(())
    }

    async fn shell(&mut self, task: &str) -> Result<()> {
        let private = task.starts_with("!!");
        let cmd = task[if private { 2 } else { 1 }..].trim();
        ensure!(!cmd.is_empty(), "expected a shell command");
        if !self.yes {
            ensure!(
                crate::bash::confirm(cmd, 120, !private).await?,
                "Bash denied; command not run"
            );
        }
        if private {
            let output = self
                .ui
                .activity("Running Bash")
                .wait(crate::bash::execute(cmd, None, 120, None))
                .await?;
            tui::line!("{}", clean(&crate::bash::for_model(output)));
            return Ok(());
        }
        self.agent()?.shell(cmd).await
    }
    fn agent(&mut self) -> Result<&mut Agent> {
        if self.active.is_none() {
            let config = Config::load()?;
            self.switch(Session::new()?, config)?;
        }
        self.active.as_mut().context("no active session")
    }
    async fn send(&mut self, task: &str, mut draft: tui::Draft) -> Result<()> {
        let ui = self.ui;
        let agent = self.agent()?;
        let mut task = task.to_owned();
        loop {
            agent.submit(&task, &draft).await?;
            let queued = tui::queued();
            if queued.is_empty() {
                return Ok(());
            }
            draft = tui::Draft::default();
            let mut lines = vec![];
            for line in queued {
                lines.push(literal_task(line.expanded().trim()).to_owned());
                draft.append(line);
            }
            task = lines.join("\n\n");
            ui.user(&draft.text);
            for label in draft.labels() {
                ui.notice(&label);
            }
        }
    }
}

pub fn literal_task(text: &str) -> &str {
    if text.starts_with("//") {
        &text[1..]
    } else {
        text
    }
}

pub async fn run() -> Result<()> {
    let args = Cli::parse();
    let terminal = !args.print && io::stdin().is_terminal() && io::stderr().is_terminal();
    if let Some(command) = args.command {
        ensure!(
            !args.print
                && !args.yes
                && !args.fork
                && !args.cont
                && args.resume.is_none()
                && !args.trust_project
                && args.model.is_none(),
            "task options cannot be used with subcommands"
        );
        match command {
            Command::Sessions(sessions) => return sessions.run(terminal).await,
            Command::Acp { yes } => return crate::acp::run(yes, max_turns()?).await,
            Command::Mcp(mcp) => println!("{}", serde_json::to_string_pretty(&mcp.run().await?)?),
            Command::Models | Command::Check => {
                let models = crate::model::catalog(&Config::load()?).await?;
                if matches!(command, Command::Check) {
                    println!("OK · {} models", models.len());
                } else {
                    for model in models {
                        println!("{model}");
                    }
                }
            }
            Command::Trace { id, request } => return crate::trace::show(&id, request),
            Command::Gc { days, apply, .. } => return session::gc(days, apply),
            Command::Update { rev } => return update(rev, terminal).await,
            Command::Doctor => {
                let cfg = Config::load()?;
                ensure!(std::path::Path::new("/bin/bash").is_file(), "missing bash");
                println!(
                    "OK · Bash · {} · {} · credential {} · {} MCP servers",
                    crate::style::single(&cfg.model),
                    cfg.endpoint.origin().ascii_serialization(),
                    if cfg.key.is_some() {
                        "configured"
                    } else {
                        "not set"
                    },
                    crate::config::servers()?.len()
                );
            }
            Command::Stats { all } => {
                let rows = session::list(all, false)?;
                println!(
                    "{} sessions · {} input · {} cached · {} output",
                    rows.len(),
                    rows.iter().map(|r| r.input_tokens as u128).sum::<u128>(),
                    rows.iter().map(|r| r.cached_tokens as u128).sum::<u128>(),
                    rows.iter().map(|r| r.output_tokens as u128).sum::<u128>()
                );
            }
        }
        return Ok(());
    }
    ensure!(
        !args.fork || args.cont || args.resume.is_some(),
        "--fork requires --resume or -c"
    );
    let max_turns = max_turns()?;
    let (theme, label) = crate::config::appearance()
        .unwrap_or_else(|_| (Default::default(), "configure ~/.novi/config.json".into()));
    let ui = Ui::new(theme);
    ensure!(
        !args.print || !args.task.is_empty() || !io::stdin().is_terminal(),
        "-p needs a task or piped input"
    );
    let json = args.json;
    let interactive = args.task.is_empty() && terminal;
    let app = conversation(args, terminal, max_turns, ui, &label);
    if json {
        return EVENTS
            .scope((), async {
                let result = app.await;
                if let Err(err) = &result {
                    emit(serde_json::json!({
                        "type": "result", "status": "error", "error": clean(&err.to_string())
                    }))?;
                }
                result
            })
            .await;
    }
    if ui.live && interactive {
        tui::run(ui, &label, app).await
    } else {
        app.await
    }
}

async fn conversation(
    args: Cli,
    terminal: bool,
    max_turns: usize,
    ui: Ui,
    label: &str,
) -> Result<()> {
    if tui::active() {
        ui.banner(args.yes);
        ui.notice(&crate::config::connection_label(args.model.as_deref())?);
    }
    let project = crate::project::Project::load(args.trust_project)?;
    tui::project(&project);
    let mut console = Console {
        project,
        model: args.model,
        effort: None,
        ui,
        yes: args.yes,
        terminal,
        max_turns,
        active: None,
    };
    if let Some(model) = &console.model {
        tui::image_budget(model)?;
    }
    if let Some(id) = args.resume {
        let id = match id {
            Some(id) => id,
            None => {
                ensure!(terminal, "--resume requires an ID without a terminal");
                pick(ui).await?
            }
        };
        console.resume(&id, args.fork)?;
    } else if args.cont {
        let latest = session::list(false, false)?
            .into_iter()
            .next()
            .context("no previous session in this directory")?;
        console.resume(&latest.id, args.fork)?;
    }
    if !args.task.is_empty() || !terminal {
        let task = if args.task.is_empty() {
            read_input(true).await?
        } else {
            args.task.join(" ")
        };
        ensure!(!task.trim().is_empty(), "no task given; see novi --help");
        let task = console.project.expand(&task)?.unwrap_or(task);
        return console.send(&task, tui::Draft::default()).await;
    }

    loop {
        let ui = console.ui;
        let draft = if tui::active() {
            if let Some(a) = &console.active {
                tui::session_status(&a.session.info, &a.model.config);
            }
            let footer = console
                .active
                .as_ref()
                .map(Agent::footer)
                .unwrap_or_else(|| {
                    if let Some(name) = console.model.as_deref() {
                        Footer::idle(&crate::config::model_label(
                            name,
                            console.effort.as_ref().and_then(|s| s.as_deref()),
                        ))
                    } else {
                        Footer::idle(label)
                    }
                });
            let Some(line) = tui::read(ui, footer, None).await? else {
                break;
            };
            if !line.text.trim().is_empty() {
                if line.text.trim_start().starts_with("/login ") {
                    ui.user("/login");
                } else {
                    ui.user(&line.text);
                    for label in line.labels() {
                        ui.notice(&label);
                    }
                }
            }
            line
        } else {
            eprint!("novi> ");
            let line = read_input(false).await?;
            if line.is_empty() {
                break;
            }
            line.into()
        };
        let line = draft.expanded();
        let slash = draft.text.starts_with('/')
            && (draft.images().next().is_none() || draft.text.contains(char::is_whitespace));
        if slash && matches!(line.trim(), "/exit" | "/quit") {
            break;
        }
        let task = line.trim();
        if task.is_empty() {
            continue;
        }
        if task.starts_with('!') && draft.text.starts_with('!') {
            if let Err(err) = tui::work(true, console.shell(task)).await {
                tui::failed(ui, &err);
            }
            continue;
        }
        let expanded = match if task.starts_with('/') && !slash {
            Ok(None)
        } else {
            console.project.expand(task)
        } {
            Ok(x) => x,
            Err(e) => {
                tui::line!("{}", clean(&format!("{e:#}")));
                tui::refill(draft);
                continue;
            }
        };
        if slash && expanded.is_none() && task.starts_with('/') && !task.starts_with("//") {
            if !tui::builtin(task.split_whitespace().next().unwrap_or_default()) {
                tui::refill(draft);
            }
            if let Err(err) = console.local(task).await {
                if err
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted)
                {
                    return Err(err);
                }
                tui::line!(
                    "{}",
                    ui.paint(crate::style::Tone::Error, &clean(&format!("novi: {err:#}")))
                );
            }
        } else {
            let task = expanded.as_deref().unwrap_or_else(|| literal_task(task));
            if let Err(err) = tui::work(false, console.send(task, draft)).await {
                if let Some(active) = &mut console.active {
                    active.session.recover()?;
                    active.keep_interrupted()?;
                }
                tui::failed(ui, &err);
            }
        }
    }
    if tui::active()
        && let Some(agent) = &console.active
    {
        ui.notice(&format!(
            "Session saved · novi -c resumes it here (or --resume {})",
            agent.session.info.id
        ));
    }
    Ok(())
}

tokio::task_local! {static EVENTS:();}
pub fn events() -> bool {
    EVENTS.try_with(|_| ()).is_ok() || crate::acp::active()
}
pub fn emit(value: serde_json::Value) -> io::Result<()> {
    if crate::acp::active() {
        return crate::acp::event(&value);
    }
    if events() {
        let mut out = io::stdout().lock();
        writeln!(out, "{value}")?;
        out.flush()?;
    }
    Ok(())
}

fn max_turns() -> Result<usize> {
    let max_turns = match env::var("NOVI_MAX_TURNS") {
        Ok(n) => n.parse::<usize>().context("invalid NOVI_MAX_TURNS")?,
        Err(env::VarError::NotPresent) => 1000,
        Err(e) => return Err(e.into()),
    };
    ensure!(max_turns > 0, "NOVI_MAX_TURNS must be positive");
    Ok(max_turns)
}

async fn update(rev: Option<String>, terminal: bool) -> Result<()> {
    let Some(rev) = rev else {
        println!(
            "novi {} · source checkout: review updates, then cargo build --locked. For a Cargo installation use novi update --rev <reviewed 40-digit commit>.",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    };
    ensure!(
        rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected a full 40-digit Git commit"
    );
    ensure!(terminal, "update requires interactive confirmation");
    let repo = "https://github.com/Mephsito23/novi.git";
    let dir = crate::session::home()?;
    eprint!(
        "From {:?}, download {repo} at {rev}, run its Cargo build scripts and replace the Cargo-installed novi (not this checkout)? [y/N] ",
        dir
    );
    ensure!(
        read_input(false).await?.trim().eq_ignore_ascii_case("y"),
        "cancelled"
    );
    let mut child = crate::bash::ProcessGroup(
        tokio::process::Command::new("cargo")
            .args([
                "install", "--locked", "--force", "--git", repo, "--rev", &rev, "novi",
            ])
            .current_dir(dir)
            .env_clear()
            .envs(env::vars_os().filter(|(k, _)| {
                matches!(
                    k.to_str(),
                    Some("HOME" | "PATH" | "CARGO_HOME" | "RUSTUP_HOME" | "TMPDIR" | "LANG")
                )
            }))
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .process_group(0)
            .spawn()?,
    );
    let status = tokio::time::timeout(std::time::Duration::from_secs(900), child.0.wait())
        .await
        .context("update timed out; check the installed version")??;
    ensure!(status.success(), "cargo install failed: {status}");
    Ok(())
}
