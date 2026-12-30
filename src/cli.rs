mod automation;
mod event_log;
pub(crate) mod events;
mod goal;
mod pipe;
use serde_json::json;
pub(crate) mod interactive;
use crate::{
    agent::Agent,
    config::{Config, Overrides},
    read_input,
    remote::{Target, Workspace},
    session::{self, Session},
    style::{Theme, Ui, clean},
    tui,
    ui::Footer,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use std::{
    env,
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

#[derive(Parser)]
#[command(
    version,
    about = "Start a conversation or use -p for one task. Tools, including unsandboxed Bash, run automatically by default.",
    after_help = "Config: ~/.novi/config.json\nEnvironment: OPENAI_API_KEY, OPENAI_BASE_URL, NOVI_HOME, NOVI_MODEL, NOVI_MAX_TURNS\nType /help in a conversation for local commands."
)]
struct Cli {
    /// Require terminal confirmation before each tool call, including Bash
    #[arg(long)]
    ask: bool,
    /// Run one non-interactive task (use -p - to read stdin)
    #[arg(short = 'p', long)]
    print: bool,
    /// Emit schema 2 newline-delimited JSON events instead of plain answers
    #[arg(long = "json", requires = "print")]
    task_json: bool,
    #[command(flatten)]
    automation: automation::Options,
    /// Local tool allowlist and native write rules (JSON)
    #[arg(long,requires="print",conflicts_with_all=["ask","remote"])]
    policy: Option<PathBuf>,
    /// Limit model steps for this invocation
    #[arg(long, requires = "print")]
    max_turns: Option<std::num::NonZeroUsize>,
    /// Additional cost ceiling for this invocation, in USD
    #[arg(long, requires = "print")]
    max_cost_usd: Option<f64>,
    /// Load this repository's instructions and command templates
    #[arg(long)]
    trust_project: bool,
    /// Run tools over SSH (OpenSSH alias or '[user@]host [-p PORT] [-i KEY] [-J JUMP]')
    #[arg(long, value_name = "HOST")]
    remote: Option<String>,
    /// Initial directory on the SSH host (default: remote home or saved directory)
    #[arg(long, requires = "remote", value_name = "PATH")]
    remote_dir: Option<String>,
    /// Override the configured model for this process
    #[arg(long)]
    model: Option<String>,
    #[command(flatten)]
    overrides: Overrides,
    /// Continue here (interactive: prefer this tab's session, skip busy ones without a task or --fork)
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    cont: bool,
    /// Resume a unique ID or prefix, or pick from this directory
    #[arg(long, value_name = "ID")]
    resume: Option<Option<String>>,
    /// Continue in a copy of the selected session
    #[arg(long, visible_alias = "fork-session")]
    fork: bool,
    #[command(subcommand)]
    command: Option<Command>,
    /// Task text; use -- before literal options
    task: Vec<String>,
}

#[derive(Subcommand)]
enum Command {
    #[command(hide = true)]
    SshWorker {
        #[arg(long, required = true)]
        allow_tools: bool,
    },
    /// Configure or select a connection in a terminal
    Login(crate::account::Login),
    /// Disconnect a saved account in a terminal
    Logout {
        /// Remove one locally saved API credential by its variable name
        #[arg(long,conflicts_with_all=["service","profile"])]
        key_env: Option<String>,
        service: Option<String>,
        profile: Option<String>,
    },
    /// Show local connection and credential sources without making a request
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Describe CLI automation and tools without calling a model
    Capabilities {
        #[arg(long)]
        json: bool,
    },
    /// Run a persistent single-session goal, inspect progress or send controls
    Goal(goal::Options),
    /// List or manage saved sessions locally, without calling a model
    Sessions(Sessions),
    /// Serve trusted ACP clients over stdio with tools, unsandboxed Bash and client MCP servers by default
    Acp {
        /// Local allowlist, excluding client-supplied MCP servers
        #[arg(long)]
        policy: Option<PathBuf>,
    },
    /// Run a read-only native tool locally without starting a session
    Tool(crate::agent::tools::Tool),
    /// Manage MCP servers, inspect tools or make one call
    Mcp(crate::extensions::Mcp),
    /// List available skills locally, without contacting a model
    Skills {
        #[arg(long)]
        json: bool,
    },
    /// List models from the configured service
    Models {
        #[arg(long, conflicts_with = "sync")]
        json: bool,
        /// Refresh public capabilities and prices, without sending credentials
        #[arg(long,conflicts_with_all=["provider","api_base","api_key_env","effort"])]
        sync: bool,
        #[arg(long, requires = "sync")]
        catalog_url: Option<String>,
        #[command(flatten)]
        overrides: Overrides,
    },
    /// Verify a model and tool round trip (two potentially billable calls; no shell execution)
    Check {
        /// Optional service preset (for example deepseek)
        service: Option<String>,
        /// Only fetch the remote model list, without inference
        #[arg(long)]
        list_only: bool,
        /// Probe this model instead of the default
        #[arg(long, conflicts_with = "list_only")]
        model: Option<String>,
        #[command(flatten)]
        overrides: Overrides,
    },
    /// Inspect opt-in redacted request records
    Trace {
        /// Default to the latest session in this directory
        id: Option<String>,
        #[arg(long)]
        request: Option<usize>,
        /// Check recorded digests of redacted requests
        #[arg(long, conflicts_with = "request")]
        verify: bool,
        #[arg(short, long, requires = "request")]
        output: Option<PathBuf>,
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
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Sum usage for this folder, or all sessions
    Stats {
        #[arg(long)]
        all: bool,
        /// Restrict to a rolling number of days (fractions allowed)
        #[arg(long)]
        days: Option<f64>,
        #[arg(long)]
        by_model: bool,
        /// Rank built-in tool calls and command names in Bash scripts
        #[arg(long)]
        tools: bool,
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
    /// Use JSON for session queries and errors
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
    /// Read current state without opening the conversation
    Status { id: String },
    /// Check whether a local session can be resumed without interaction
    Check {
        id: String,
        #[arg(long)]
        max_cost_usd: Option<f64>,
    },
    /// Replay a recorded run's JSON lines after a sequence number
    Events {
        id: String,
        #[arg(long)]
        run_id: String,
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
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
        /// Skip the session deletion confirmation
        #[arg(short = 'y')]
        skip_confirmation: bool,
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

pub(crate) fn write_new(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let path = if let Ok(rest) = path.strip_prefix("~") {
        crate::platform::home()?.join(rest)
    } else {
        path.to_owned()
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.persist_noclobber(&path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    tui::line!("exported {}", crate::style::single(&path.to_string_lossy()));
    Ok(())
}

fn export(session: &Session, path: Option<PathBuf>, html: bool) -> Result<()> {
    let content = if html
        || path
            .as_ref()
            .and_then(|p| p.extension())
            .is_some_and(|s| s.eq_ignore_ascii_case("html") || s.eq_ignore_ascii_case("htm"))
    {
        session.html()?
    } else {
        session.markdown()?
    };
    if let Some(path) = path {
        write_new(&path, content.as_bytes())?;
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
                    let entries = rows
                        .iter()
                        .map(|info| session::metadata(info, self.trash))
                        .collect::<Result<Vec<_>>>()?;
                    println!("{}", serde_json::to_string(&entries)?);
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
            Action::Status { id } => println!("{}", session::status(&id)?),
            Action::Events { id, run_id, after } => session::replay(&id, &run_id, after)?,
            Action::Check { id, max_cost_usd } => {
                let check = async {
                    let mut s = Session::open(&id)?;
                    ensure!(
                        s.info.ssh().is_none(),
                        "resuming an SSH workspace requires --remote"
                    );
                    let cfg = Config::for_session(&s, None).await?;
                    s.check_recovery()?;
                    s.info.run_cost = crate::agent::RunCost::new(max_cost_usd)?;
                    s.info.check_cost(cfg.max_cost_usd)
                }
                .await;
                let reason = check.as_ref().err().map(automation::error_code);
                println!(
                    "{}",
                    json!({"resumable":check.is_ok(),"reason":reason,"requires_interaction":matches!(reason,Some("AUTH_REQUIRED"|"CONNECTION_CONFIRMATION"|"INTERACTION_REQUIRED"))})
                );
                check?;
            }
            Action::Show { id } => println!(
                "{}",
                serde_json::to_string_pretty(&session::metadata(
                    &Session::open(&id)?.info,
                    false
                )?)?
            ),
            Action::Export { id, output, html } => export(&Session::open(&id)?, output, html)?,
            Action::Rename { id, title } => Session::open(&id)?.rename(&title.join(" "))?,
            Action::Fork { id } => println!("{}", Session::open(&id)?.fork(None)?.info.id),
            Action::Rm {
                id,
                skip_confirmation,
            } => {
                let session = Session::open(&id)?;
                let id = &session.info.id;
                if !skip_confirmation {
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

fn candidates(all: bool, current: Option<&str>) -> Result<Vec<session::Info>> {
    let mut rows = session::list(all, false)?;
    rows.retain(|row| Some(row.id.as_str()) != current && (all || row.interactive != Some(false)));
    Ok(rows)
}

async fn pick(ui: Ui, current: Option<&str>) -> Result<Option<String>> {
    let mut all = false;
    if tui::active() {
        loop {
            let rows = candidates(all, current)?;
            if current.is_none() && !all && rows.is_empty() {
                ui.notice("No earlier session in this directory; starting a new one.");
                return Ok(None);
            }
            let Some(line) = tui::read(ui, Footer::idle(""), Some(&rows)).await? else {
                return Ok(None);
            };
            let action = line.text;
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
            return Ok(Some(action));
        }
    }
    let rows = candidates(false, current)?;
    if rows.is_empty() {
        ui.notice("No earlier sessions here; try novi sessions --all");
        return Ok(None);
    }
    for (i, row) in rows.iter().enumerate() {
        tui::line!("{:3}  {}", i + 1, row.label());
    }
    eprint!("Session number or ID (Enter cancels): ");
    let line = read_input(false).await?;
    let value = line.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if let Ok(n) = value.parse::<usize>()
        && let Some(row) = n.checked_sub(1).and_then(|i| rows.get(i))
    {
        return Ok(Some(row.id.clone()));
    }
    Ok(Some(value.to_owned()))
}

struct Console {
    interactive: bool,
    ui: Ui,
    ask: bool,
    terminal: bool,
    max_turns: usize,
    max_cost_usd: Option<f64>,
    active: Option<Agent>,
    #[cfg(unix)]
    broker: crate::extensions::mcp::acp::Broker,
    pending: Option<Session>,
    project: crate::project::Project,
    initial_model: Option<String>,
    overrides: Overrides,
    model: Option<String>,
    effort: Option<Option<String>>,
}

impl Console {
    async fn change_account(&mut self, arg: &str, login: bool) -> Result<()> {
        let before = crate::config::connection()?.map(|s| s.account());
        crate::account::change(arg, login).await?;
        if before != crate::config::connection()?.map(|s| s.account()) {
            self.model = self.initial_model.clone();
            self.effort = None;
            if let Some(agent) = &self.active {
                if agent.session.info.turns > 0 || !agent.session.transcript.items().is_empty() {
                    self.ui
                        .notice("Current conversation keeps its connection · /new to switch");
                    return Ok(());
                }
                self.new_session()?;
                if tui::active() {
                    return Ok(());
                }
            }
            tui::reset_image_budget(self.model.as_deref())?;
            self.ui
                .notice(&self.overrides.label(self.model.as_deref())?);
            tui::refresh_footer();
        }
        Ok(())
    }
    async fn submit_interactive(&mut self, task: &str, draft: tui::Draft) -> Result<()> {
        if let Err(err) = self.agent() {
            let missing = err.is::<crate::config::MissingCredential>();
            tui::failed(self.ui, &err);
            tui::refill(draft);
            if missing && let Err(e) = self.change_account("", true).await {
                self.ui.notice(&e.to_string());
            }
            self.ui
                .notice("Message not sent · check settings and press Enter to retry");
            return Ok(());
        }
        if let Err(err) = tui::work(false, Box::pin(self.send(task, draft))).await {
            if let Some(a) = &mut self.active {
                a.finish_turn("interrupted").await?;
            }
            self.failed(&err)?;
            if err
                .downcast_ref::<crate::model::ApiError>()
                .is_some_and(|api| matches!(api.status, Some(401 | 403)))
            {
                self.ui
                    .notice("Check credentials with /status or /login · use /new to reload");
            }
        }
        Ok(())
    }
    fn failed(&mut self, err: &anyhow::Error) -> Result<()> {
        if let Some(active) = &mut self.active {
            active.session.recover()?;
            active.keep_interrupted()?;
            let note = if err.to_string().starts_with("Interrupted") {
                "Interrupted".into()
            } else {
                let reason = active
                    .model
                    .redact(crate::bash::redact_output(&err.to_string()));
                format!(
                    "Turn failed · {}",
                    crate::style::fit(&crate::style::single(&reason), 256)
                )
            };
            active.session.event("receipt", &note);
        }
        tui::failed(self.ui, err);
        Ok(())
    }
    fn switch(&mut self, mut session: Session, mut config: Config) -> Result<()> {
        session.info.run_cost = crate::agent::RunCost::new(self.max_cost_usd)?;
        config.progress_updates.get_or_insert(self.interactive);
        #[cfg(unix)]
        let broker = crate::extensions::mcp::acp::Broker::default().with_globals(&session.info)?;
        self.active = Some(Agent::new(
            session,
            config,
            self.ask,
            self.terminal,
            self.max_turns,
            self.ui,
            &self.project,
        )?);
        #[cfg(unix)]
        {
            self.broker = broker;
        }
        self.pending = None;
        Ok(())
    }

    fn current(&mut self) -> Result<&mut Session> {
        if let Some(agent) = &mut self.active {
            return Ok(&mut agent.session);
        }
        if self.pending.is_none() {
            self.pending = Some(Session::reserve(self.interactive)?);
        }
        let session = self.pending.as_mut().context("no session")?;
        session.initialize()?;
        Ok(session)
    }

    fn new_session(&mut self) -> Result<()> {
        let mut pending = Session::reserve(self.interactive)?;
        pending.info.remote = self.workspace().filter(|w| w.active).cloned();
        let connection = tui::active()
            .then(|| self.overrides.label(self.initial_model.as_deref()))
            .transpose()?;
        tui::reset_image_budget(self.initial_model.as_deref())?;
        self.active = None;
        self.model = self.initial_model.clone();
        self.effort = None;
        tui::clear();
        if let Some(connection) = connection {
            self.ui.banner(self.ask, &connection);
        } else {
            self.ui.notice(&format!(
                "New session {} · empty context; previous session kept",
                pending.info.id
            ));
        }
        self.pending = Some(pending);
        Ok(())
    }

    fn show_history(&self, source: Option<&str>) {
        if !self.terminal {
            return;
        }
        tui::clear();
        if let Some(agent) = &self.active {
            tui::session_status(&agent.session.info, &agent.model.config);
            self.ui.resume(&agent.session, &agent.footer());
            if agent.session.info.cwd.is_none() {
                self.ui
                    .notice("Legacy session: the next message binds it to this directory");
            }
        } else if let Some(session) = &self.pending {
            self.ui.resume(session, &Footer::idle("not connected"));
        }
        if let Some(id) = source {
            self.ui.notice(&format!("Branched from {id}"));
        }
        if tui::active() {
            tui::line!();
        }
    }

    async fn resume(&mut self, session: Session, fork: bool) -> Result<()> {
        let source = session.info.id.clone();
        if self.interactive
            && session.info.interactive == Some(true)
            && session.info.selection.is_none()
            && session.info.turns == 0
            && session.transcript.items().is_empty()
        {
            session.check_cwd()?;
            self.pending = Some(if fork { session.fork(None)? } else { session });
            self.active = None;
        } else {
            if self.overrides.connection() {
                self.ui
                    .notice("Ignoring connection overrides for a resumed session");
            }
            let mut config = Config::for_session(&session, self.initial_model.as_deref()).await?;
            config.override_effort(self.overrides.effort.as_deref())?;
            let session = if fork {
                session.fork(Some(&config))?
            } else {
                session
            };
            self.switch(session, config)?;
        }
        self.model = self.initial_model.clone();
        self.effort = None;
        self.show_history(fork.then_some(&source));
        Ok(())
    }

    fn workspace(&self) -> Option<&Workspace> {
        self.active
            .as_ref()
            .map(|a| &a.session)
            .or(self.pending.as_ref())?
            .info
            .remote
            .as_ref()
    }

    fn workspace_status(&self) {
        match self.workspace() {
            Some(w) if w.active => {
                let mode = if w.portable {
                    " · portable (Python)"
                } else {
                    ""
                };
                self.ui
                    .notice(&format!("{} · tools run remotely{mode}", w.label()));
            }
            Some(w) => self
                .ui
                .notice(&format!("Local tools · disconnected from {}", w.label())),
            None => self
                .ui
                .notice("Local tools · /remote ssh [user@]host [-p PORT] [-i KEY] [-J JUMP]"),
        }
    }

    fn set_workspace(&mut self, workspace: Workspace) -> Result<()> {
        if !self.interactive && self.active.is_none() && self.pending.is_none() {
            let mut session = Session::reserve(false)?;
            session.info.remote = Some(workspace);
            self.pending = Some(session);
            self.workspace_status();
            return Ok(());
        }
        let session = self.current()?;
        let previous = session.info.remote.replace(workspace);
        if let Err(error) = session.save_info() {
            session.info.remote = previous;
            return Err(error);
        }
        if let Some(agent) = &mut self.active {
            agent.workspace_changed();
        }
        self.workspace_status();
        Ok(())
    }

    async fn remote(&mut self, arg: &str) -> Result<()> {
        let (action, args) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
        let args = args.trim();
        let saved = self.workspace();
        let connected = || {
            saved
                .filter(|w| w.active)
                .context("SSH disconnected; use /remote ssh HOST")
        };
        if arg == "status" || (arg.is_empty() && saved.is_none()) {
            self.workspace_status();
            return Ok(());
        }
        let workspace = match action {
            "ssh" => Target::parse_ssh(args)?.connect("~").await?,
            "cd" if !args.is_empty() => {
                let words = shlex::split(args).context("invalid path quoting")?;
                ensure!(
                    words.len() == 1 && !words[0].is_empty(),
                    "usage: /remote cd PATH (quote spaces)"
                );
                connected()?.cd(&words[0]).await?
            }
            "" | "reconnect" | "reload" if args.is_empty() => {
                let w = saved.context("no saved SSH workspace; use /remote ssh HOST")?;
                w.target.clone().connect(&w.cwd).await?
            }
            "disconnect" if args.is_empty() => Workspace {
                active: false,
                ..connected()?.clone()
            },
            "exec" if !args.is_empty() => {
                connected()?;
                return self.shell(&format!("!!{args}")).await;
            }
            _ => bail!(
                "usage: /remote ssh HOST [-p PORT] [-i KEY] [-J JUMP] | cd PATH | exec COMMAND | status | reconnect | disconnect"
            ),
        };
        self.set_workspace(workspace)
    }

    async fn local(&mut self, line: &str) -> Result<()> {
        let (cmd, arg) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let arg = arg.trim();
        match cmd {
            "/help" => tui::help(self.ui),
            "/goal" => Box::pin(goal::interactive(self, arg)).await?,
            "/mcp" => interactive::mcp(arg).await?,
            "/remote" => tui::work(true, self.remote(arg)).await?,
            "/login" | "/logout" => {
                self.change_account(arg, cmd == "/login").await?;
            }
            "/thinking" => tui::thinking(arg).await?,
            "/effort" => self.effort(arg).await?,
            "/model" => self.choose_model(arg).await?,
            "/copy" => {
                let replies = self
                    .active
                    .as_ref()
                    .map(|a| session::replies(&a.session.info))
                    .transpose()?
                    .unwrap_or_default();
                interactive::copy(arg, &replies).await?;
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
                    "untrusted · restart with --trust-project for instructions and command templates"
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
                if cmd == "/status" && self.workspace().is_some() {
                    self.workspace_status();
                }
                let usage = cmd == "/usage";
                if self.active.is_none() && usage {
                    if let Some(s) = &self.pending {
                        tui::line!("  Session ID    {}", s.info.id);
                    }
                    self.ui.notice("This session · 0 model calls · 0 in · 0 cached · 0 out · $0.00");
                    return Ok(());
                }
                let idle;
                let (cfg, footer, info) = if let Some(agent) = &self.active {
                    (&agent.model.config, agent.footer(), Some(&agent.session.info))
                } else {
                    idle = self.current_config().inspect_err(|_| {
                        if let Ok(accounts) = crate::config::account_status() {
                            tui::line!("  Accounts      {accounts}");
                        }
                    })?;
                    let mut footer = Footer::idle(&crate::config::model_label(
                        &idle.model,
                        idle.reasoning_effort.as_deref(),
                    ));
                    footer.window = idle.context_window;
                    (&idle, footer, self.pending.as_ref().map(|s| &s.info))
                };
                let mut status = crate::ui::Status::new(cfg, &self.project);
                if !usage && cfg.chatgpt {
                    status.identity = Some(crate::account::chatgpt::identity(&cfg.profile)?);
                }
                status.show(self.ui, &footer, info, usage)?;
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
                if let Some(ui) = interactive::theme(arg).await? {
                    self.ui = ui;
                    if let Some(agent) = &mut self.active {
                        agent.ui = ui;
                    }
                }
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
            "/new" | "/clear" if arg.is_empty() => self.new_session()?,
            "/resume" => {
                let current = self
                    .active
                    .as_ref()
                    .map(|a| &a.session)
                    .or(self.pending.as_ref());
                let id = if arg.is_empty() {
                    pick(self.ui, current.map(|s| s.info.id.as_str())).await?
                } else {
                    Some(arg.to_owned())
                };
                if let Some(id) = id {
                    if current.is_some_and(|s| s.info.id == id) {
                        self.ui.notice("Already in this session");
                    } else {
                        let was_remote = self.workspace().is_some_and(|w| w.active);
                        self.resume(Session::open(&id)?, false).await?;
                        if was_remote || self.workspace().is_some() {
                            self.workspace_status();
                        }
                    }
                }
            }
            "/fork" | "/branch" => {
                let source = self.current()?.info.id.clone();
                if let Some(agent) = &self.active {
                    let config = agent.model.config.clone();
                    let branch = agent.session.fork(Some(&config))?;
                    self.switch(branch, config)?;
                } else {
                    self.pending = Some(self.current()?.fork(None)?);
                }
                self.show_history(Some(&source));
                let id = self.current()?.info.id.clone();
                self.ui.notice(&format!("Forked into session {id}"));
            }
            "/rename" => self.current()?.rename(arg)?,
            "/export" => {
                let session = self.current()?;
                let target = match arg {
                    "" if tui::active() => Some(format!("novi-{}.html", session.info.id).into()),
                    "" | "-" => None,
                    _ => Some(arg.into()),
                };
                let html = target.as_ref().is_some_and(|path: &PathBuf| {
                    !path.extension().is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
                    })
                });
                export(session, target, html)?;
            }
            "/context" if tui::active() && arg.is_empty() => {
                let session = self.current()?;
                let path = session.transcript.path();
                // Reject missing files and symlinks before handing a path to the editor.
                session::read(&path)?.context("missing transcript.json")?;
                let result = tui::edit(&path).await;
                let changed = session.transcript.refresh()?;
                if changed {
                    if let Some(agent) = &mut self.active {
                        agent.estimate_context(false, true)?;
                    } else if let Some(session) = &mut self.pending
                        && let Some((before, after)) = session.transcript.take_edit()
                    {
                        let note = format!(
                            "You edited context · {} → {} items",
                            before.items, after.items
                        );
                        session.record_edit(&note)?;
                        self.ui.notice(&note);
                    }
                }
                result?;
                self.ui.notice(if changed {
                    "Your edits are sent with the next message."
                } else {
                    "The context is unchanged."
                });
            }
            "/context" if arg.is_empty() || arg == "show" => {
                let context = self.active.as_ref().map(|agent| agent.footer().context_label());
                let current = self.current()?;
                tui::line!(
                    "{}\n{}",
                    current.info.label(),
                    current.transcript.path().display()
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
                let count = current.transcript.items().len();
                if let Some(context) = context {
                    tui::line!("Context · {count} items · {context}");
                } else {
                    tui::line!("Context · {count} items");
                }
                tui::line!(
                    "Session total · {} input ({} cached) · {} output tokens",
                    current.info.input_tokens,
                    current.info.cached_tokens,
                    current.info.output_tokens
                );
            }
            "/delete" if arg.is_empty() => {
                let id = self.current()?.info.id.clone();
                confirm_delete(&id, self.terminal).await?;
                self.current()?.trash()?;
                self.active = None;
                self.pending = None;
                tui::clear();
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
        let remote = self.workspace().filter(|w| w.active);
        if self.ask {
            ensure!(
                crate::bash::confirm(cmd, 120, !private, remote).await?,
                "Bash denied; command not run"
            );
        }
        if private {
            let output = self
                .ui
                .activity("Running Bash")
                .wait(crate::bash::execute(cmd, None, 120, None, remote))
                .await?;
            tui::shell_output(output);
            return Ok(());
        }
        self.agent()?;
        let task = self.active.as_mut().context("missing agent")?.shell(cmd);
        #[cfg(unix)]
        let task = Box::pin(self.broker.during(task));
        task.await
    }
    fn agent(&mut self) -> Result<&mut Agent> {
        if self.active.is_none() {
            let config = self.current_config()?;
            // Keep the SSH selection if agent initialization fails at the prompt.
            let session = if self.interactive && self.workspace().is_some_and(|w| w.active) {
                self.current()?.reopen()?
            } else if let Some(session) = self.pending.take() {
                session
            } else {
                Session::reserve(self.interactive)?
            };
            self.switch(session, config)?;
        }
        self.active.as_mut().context("no active session")
    }
    async fn send(&mut self, task: &str, mut draft: tui::Draft) -> Result<()> {
        let ui = self.ui;
        self.agent()?;
        let agent = self.active.as_mut().context("missing agent")?;
        let mut task = task.to_owned();
        loop {
            let turn = agent.submit(draft.submission(&task));
            #[cfg(unix)]
            let turn = Box::pin(self.broker.during(turn));
            turn.await?;
            let queued = tui::queued();
            if queued.is_empty() {
                return Ok(());
            }
            let display = queued
                .iter()
                .map(tui::Queued::display)
                .collect::<Vec<_>>()
                .join("\n\n");
            draft = tui::Draft::default();
            let mut lines = vec![];
            for item in queued {
                lines.push(item.message);
                draft.append(item.draft);
            }
            draft.queued = true;
            task = lines.join("\n\n");
            ui.user(&display);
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

async fn interruptible(handle_term: bool, task: impl Future<Output = Result<()>>) -> Result<()> {
    let term = async {
        #[cfg(unix)]
        if handle_term {
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?
                .recv()
                .await;
            return Err(io::Error::new(io::ErrorKind::Interrupted, "terminated").into());
        }
        #[cfg(windows)]
        let _ = handle_term;
        std::future::pending::<Result<()>>().await
    };
    // Drop the active task before reporting cancellation or emitting the final result.
    tokio::select! {
        biased;
        stopped = term => stopped,
        _ = tokio::signal::ctrl_c() => Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted").into()),
        result = task => result,
    }
}

pub async fn run() -> Result<()> {
    // In print mode every positional word belongs to the task, even if it
    // is also a subcommand. Let clap parse the flags on either side of it.
    let print = env::args_os()
        .skip(1)
        .take_while(|s| s != "--")
        .any(|s| s == "-p" || s == "--print");
    let matches = Cli::command()
        .args_conflicts_with_subcommands(print)
        .get_matches();
    let mut args = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    let goal_stream = matches!(&args.command,Some(Command::Goal(g)) if g.stream());
    let json = goal_stream || args.command.is_none() && args.print && args.task_json;
    // The task stream and sessions check have their own terminal error records.
    let query_json = matches!(
        &args.command,
        Some(
            Command::Status { json: true }
                | Command::Doctor { json: true }
                | Command::Models { json: true, .. }
                | Command::Skills { json: true }
                | Command::Sessions(Sessions {
                    json: true,
                    action: None
                        | Some(
                            Action::List
                                | Action::Show { .. }
                                | Action::Status { .. }
                                | Action::Events { .. }
                        ),
                    ..
                })
        )
    );
    let mut options = std::mem::take(&mut args.automation);
    let task_frame = options.control && (args.task.is_empty() || args.task == ["-"]);
    options.task_frame = task_frame;
    if let Some(Command::Goal(g)) = &args.command
        && goal_stream
    {
        options.control = g.control;
    }
    let handle_term = print
        || matches!(args.command, Some(Command::Goal(_)))
        || (args.command.is_none() && !io::stdin().is_terminal());
    // Don't carry the entire conversation future through the JSON event wrapper.
    let task = interruptible(
        handle_term,
        Box::pin(async move {
            if task_frame {
                args.automation.task_frame = true;
                args.task = vec![automation::first_task().await?];
            }
            execute(args).await?;
            if json {
                automation::release_snapshot();
                automation::drain().await?;
            }
            Ok(())
        }),
    );
    if json {
        automation::run(task, options).await
    } else {
        task.await.inspect_err(|err| {
            if query_json {
                let code = automation::error_code(err);
                let _ = writeln!(io::stdout().lock(), "{}", json!({"type":"error","ok":false,"error_code":code,"retryable":code=="SESSION_BUSY"}));
            }
        })
    }
}

async fn execute(args: Cli) -> Result<()> {
    let terminal = !args.print && io::stdin().is_terminal() && io::stderr().is_terminal();
    if let Some(command) = args.command {
        ensure!(
            !args.print
                && !args.ask
                && !args.fork
                && !args.cont
                && args.resume.is_none()
                && args.remote.is_none()
                && (!args.trust_project || matches!(command, Command::Skills { .. }))
                && args.model.is_none()
                && !args.overrides.connection()
                && args.overrides.effort.is_none(),
            "task options cannot be used with subcommands"
        );
        match command {
            Command::SshWorker { allow_tools } => {
                ensure!(
                    allow_tools && !io::stdin().is_terminal(),
                    "expected an SSH tool channel"
                );
                return crate::remote::worker().await;
            }
            Command::Login(options) => return options.run(true, terminal).await,
            Command::Logout {
                service,
                profile,
                key_env,
            } => {
                return crate::account::Login::logout(service, profile, key_env, terminal).await;
            }
            Command::Capabilities { .. } => println!(
                "{}",
                json!({
                    "name":"novi","version":env!("CARGO_PKG_VERSION"),"event_schemas":[2],
                    "features":{"non_interactive":true,"resume":true,"fork":true,"streaming":true,
                                "acp":true,"tool_permissions":true,"tool_output_streaming":true,
                                "graceful_sigterm":cfg!(unix),"events":true,"control":true,"heartbeat":true,"run_limits":true,
                                "control_ack":true,"goals":true,"goal_trash":true,"goal_controls":["status","steer","review","pause","resume","cancel"],"event_log_limits":true,"text_replace":true},
                    "tools":crate::agent::tools::specs().as_array().into_iter().flatten().map(|v|&v["name"]).collect::<Vec<_>>()
                })
            ),
            Command::Status { json: true } => println!(
                "{}",
                json!({"connection":Overrides::default().label(None)?,"accounts":crate::config::account_status()?})
            ),
            Command::Status { json: false } => {
                println!(
                    "New sessions · {}",
                    crate::style::single(&Overrides::default().label(None)?)
                );
                println!("Accounts · {}", crate::config::account_status()?);
            }
            Command::Skills { json } => {
                let project = crate::project::Project::load(args.trust_project)?;
                if json {
                    println!("{}", project.skill_json());
                } else {
                    print!("{}", project.skill_list());
                }
            }
            Command::Goal(options) => return Box::pin(options.run()).await,
            Command::Sessions(sessions) => return sessions.run(terminal).await,
            Command::Acp { policy } => {
                if let Some(path) = policy {
                    crate::policy::load(&path).context("invalid policy")?;
                }
                return crate::acp::run(max_turns()?).await;
            }
            Command::Tool(tool) => return tool.run(),
            Command::Mcp(mcp) => return mcp.run().await,
            Command::Models {
                json,
                sync,
                catalog_url,
                overrides,
            } => {
                if sync {
                    let url = catalog_url
                        .or(crate::config::catalog_url()?)
                        .unwrap_or_default();
                    if url.is_empty() {
                        println!("Model catalog sync disabled");
                        return Ok(());
                    }
                    let count = crate::model::catalog::sync(&url).await?;
                    println!("Synced {count} public model entries");
                    return Ok(());
                }
                ensure!(
                    overrides.effort.is_none(),
                    "--effort applies to inference, not model lists"
                );
                let cfg = overrides.load()?;
                let models = if let Some(c) = cfg.service.as_ref().filter(|s| !s.models.is_empty())
                {
                    c.models.clone()
                } else {
                    crate::model::catalog(&cfg).await?
                };
                if json {
                    println!("{}", json!(models));
                    return Ok(());
                }
                for model in models {
                    println!("{model}");
                }
            }
            Command::Check {
                service,
                list_only,
                model,
                mut overrides,
            } => {
                let preset = service
                    .as_deref()
                    .map(|n| overrides.check_service(n))
                    .transpose()?
                    .flatten();
                let model = model.or(preset);
                let mut cfg = overrides.load()?;
                if list_only {
                    println!("OK · {} models", crate::model::catalog(&cfg).await?.len());
                    return Ok(());
                }
                if let Some(name) = model.as_deref() {
                    cfg.select(name)?;
                }
                eprintln!(
                    "Checking {} at {} · two model calls may incur charges · no shell commands",
                    crate::style::single(&cfg.model),
                    cfg.endpoint.origin().ascii_serialization()
                );
                match crate::model::catalog(&cfg).await {
                    Ok(models) => {
                        eprintln!("{} models listed", models.len());
                        cfg.select(&cfg.model.clone())?;
                    }
                    Err(e) => eprintln!(
                        "Model list unavailable · {}",
                        crate::style::single(&e.to_string())
                    ),
                }
                cfg.override_effort(overrides.effort.as_deref())?;
                crate::model::check(cfg, max_turns()?).await?;
            }
            Command::Trace {
                id,
                request,
                verify,
                output,
            } => return crate::trace::show(id.as_deref(), request, verify, output.as_deref()),
            Command::Gc { days, apply, .. } => return session::gc(days, apply),
            Command::Update { rev } => return update(rev, terminal).await,
            Command::Doctor { json } => {
                let cfg = Config::load()?;
                let bash = crate::platform::bash().is_file();
                ensure!(bash, "missing bash");
                if json {
                    println!(
                        "{}",
                        json!({"ok":bash,"bash":bash,"model":cfg.model,"origin":cfg.endpoint.origin().ascii_serialization(),"credential_configured":cfg.key.is_some(),"mcp_servers":crate::config::servers()?.len()})
                    );
                    return Ok(());
                }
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
            Command::Stats {
                all,
                days,
                by_model,
                tools,
            } => return session::stats(all, days, by_model, tools),
        }
        return Ok(());
    }
    ensure!(
        !args.fork || args.cont || args.resume.is_some(),
        "--fork requires --resume or -c"
    );
    if let Some(path) = &args.policy {
        crate::policy::load(path).context("invalid policy")?;
    }
    let max_turns = match args.max_turns {
        Some(n) => n.get(),
        None => max_turns()?,
    };
    let (theme, label) = args
        .overrides
        .appearance()
        .unwrap_or_else(|_| (Default::default(), "configure ~/.novi/config.json".into()));
    let ui = Ui::new(theme);
    ensure!(
        !args.print || !args.task.is_empty() || !io::stdin().is_terminal(),
        "-p needs a task or piped input"
    );
    let interactive = terminal && (args.task.is_empty() || io::stdout().is_terminal());
    let app = conversation(args, terminal, max_turns, ui, &label);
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
        let connection = if args.cont || args.resume.is_some() {
            Overrides::default().label(args.model.as_deref())?
        } else {
            args.overrides.label(args.model.as_deref())?
        };
        ui.banner(args.ask, &connection);
        if connection.ends_with(" · no key")
            && io::stdout().is_terminal()
            && args.task.is_empty()
            && let Err(err) = crate::account::change("", true).await
        {
            ui.notice(&err.to_string());
        }
    }
    let project = crate::project::Project::load(args.trust_project)?;
    tui::project(&project);
    let mut console = Console {
        #[cfg(unix)]
        broker: Default::default(),
        interactive: tui::active() || terminal && args.task.is_empty(),
        project,
        initial_model: args.model.clone(),
        overrides: args.overrides,
        model: args.model,
        effort: None,
        ui,
        ask: args.ask,
        terminal,
        max_turns,
        max_cost_usd: args.max_cost_usd,
        active: None,
        pending: None,
    };
    if let Some(model) = &console.model {
        tui::reset_image_budget(Some(model))?;
    }
    let mut tab = None;
    if console.interactive {
        match session::terminal_history() {
            Ok(history) => tab = history,
            Err(e) => ui.notice(&format!("Tab history unavailable: {e}")),
        }
    }
    let selected = if let Some(id) = args.resume {
        let id = match id {
            Some(id) => Some(id),
            None => {
                ensure!(terminal, "--resume requires an ID without a terminal");
                pick(ui, None).await?
            }
        };
        id.as_deref().map(Session::open).transpose()?
    } else if args.cont {
        let preferred = tab.as_ref().and_then(|(_, last)| last.as_deref());
        let skip_busy = console.interactive && args.task.is_empty() && !args.fork;
        let (latest, skipped) = Session::latest(console.interactive, preferred, skip_busy)?;
        if latest.is_some() {
            if skipped {
                ui.notice("Skipped busy sessions; resumed the most recent available session.");
            }
        } else {
            ensure!(!args.fork, "no previous session in this directory to fork");
            ui.notice(if skipped {
                "All sessions here are in use; starting a new one."
            } else {
                "No earlier session in this directory; starting a new one."
            });
        }
        latest
    } else {
        None
    };
    // Validate the workspace before resume can recover a session or persist a fork.
    let saved = selected.as_ref().and_then(|s| s.info.remote.as_ref());
    let workspace = if let Some(host) = args.remote {
        if let Some(session) = &selected {
            session.check_cwd()?;
        }
        let target = Target::parse_ssh(&host)?;
        let saved = saved.filter(|w| w.target == target);
        let cwd = args
            .remote_dir
            .as_deref()
            .or_else(|| saved.map(|w| w.cwd.as_str()))
            .unwrap_or("~");
        Some(tui::work(true, target.connect(cwd)).await?)
    } else {
        ensure!(
            terminal || !saved.is_some_and(|w| w.active),
            "resuming an SSH workspace without a terminal requires --remote HOST"
        );
        None
    };
    if let Some(session) = selected {
        console.resume(session, args.fork).await?;
    } else if console.interactive {
        console.pending = Some(Session::reserve(true)?);
    }
    if let Some(workspace) = workspace {
        console.set_workspace(workspace)?;
    } else if console.workspace().is_some_and(|w| w.active) {
        console.workspace_status();
    }
    if !tui::active() && (!args.task.is_empty() || !terminal) {
        let task = if args.print && !args.automation.task_frame && args.task == ["-"] {
            read_input(true).await?.trim().to_owned()
        } else if args.task.is_empty() {
            read_input(true).await?
        } else {
            args.task.join(" ")
        };
        ensure!(!task.trim().is_empty(), "no task given; see novi --help");
        let mut draft = tui::Draft::default();
        let task = console
            .project
            .expand(&task, &mut draft.skill_refs)?
            .unwrap_or(task);
        return console.send(&task, draft).await;
    }
    let mut warmed = std::collections::HashSet::new();
    let mut first = (!args.task.is_empty()).then(|| args.task.join(" "));
    loop {
        let current = match &mut console.active {
            Some(agent) => Some((&mut agent.session, Some(&agent.model.config.hooks))),
            None => console.pending.as_mut().map(|s| (s, None)),
        };
        if let Some((session, hooks)) = current {
            if let Some((path, last)) = &mut tab
                && !session.reserved()
                && last.as_ref() != Some(&session.info.id)
            {
                if let Err(e) = session::write(path, session.info.id.as_bytes()) {
                    ui.notice(&format!("Remembering session for this tab: {e}"));
                }
                *last = Some(session.info.id.clone());
            }
            session.notify_start(hooks).await?;
        }
        if let Some(ui) = tui::take_theme() {
            console.ui = ui;
            if let Some(agent) = &mut console.active {
                agent.ui = ui;
            }
        }
        if tui::active() {
            if let Err(e) = console.project.refresh() {
                console.ui.notice(&format!("Skill discovery: {e}"));
            }
            tui::project(&console.project);
        }
        let ui = console.ui;
        let mut draft = if let Some(input) = first.take() {
            match tui::first_message(input) {
                Ok(line) => {
                    if let Err(e) = session::remember_input(&line.history_text()) {
                        ui.notice(&format!("Input history: {e}"));
                    }
                    line
                }
                Err(e) => {
                    ui.notice(&format!("{e:#}"));
                    continue;
                }
            }
        } else if tui::active() {
            let footer = if let Some(agent) = &console.active {
                tui::session_status(&agent.session.info, &agent.model.config);
                agent.footer()
            } else {
                let (_, model, configured, bar) = console
                    .overrides
                    .idle_model(console.model.as_deref())
                    .unwrap_or_else(|_| {
                        (Default::default(), label.into(), None, Default::default())
                    });
                let effort = console.effort.as_ref().unwrap_or(&configured).as_deref();
                if let Some(session) = &console.pending {
                    tui::pending_session(&session.info, &model, effort);
                }
                Footer {
                    bar,
                    ..Footer::idle(&crate::config::model_label(&model, effort))
                }
            };
            let warm = match &console.active {
                Some(agent) => Some(agent.model.config.clone()),
                None if console.overrides.connection() => None,
                None => Config::for_prefetch().ok().flatten().and_then(|mut cfg| {
                    if let Some(name) = &console.model {
                        cfg.select(name).ok()?;
                    }
                    Some(cfg)
                }),
            }
            .filter(|cfg| {
                cfg.prefetch
                    && warmed.insert(cfg.catalog_scope.clone())
                    && crate::model::catalog::cached(cfg).is_none()
            });
            let read = async {
                let input = tui::read(ui, footer, None);
                tokio::pin!(input);
                if let Some(cfg) = warm {
                    tokio::select! {biased;line=&mut input=>return line,_=crate::model::catalog(&cfg)=>{}}
                }
                input.await
            };
            tokio::pin!(read);
            let draft = if let Some(agent) = &mut console.active {
                tokio::select! {biased;line=&mut read=>line?,_=Box::pin(agent.title_while_idle())=>read.await?}
            } else {
                read.await?
            };
            let Some(line) = draft else {
                break;
            };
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
        let slash = draft.command().is_some();
        let task = line.trim();
        let shell = task.starts_with('!') && draft.text.starts_with('!');
        let exit = slash && matches!(task, "/exit" | "/quit");
        if !exit && !shell && task.contains('/') {
            if let Err(err) = console.project.refresh() {
                ui.notice(&err.to_string());
                tui::refill(draft);
                continue;
            }
            tui::project(&console.project);
        }
        let expanded = match console.project.message(&mut draft) {
            Ok(x) => x,
            Err(e) => {
                tui::line!("{}", clean(&format!("{e:#}")));
                tui::refill(draft);
                continue;
            }
        };
        if tui::active() && !draft.text.trim().is_empty() {
            let custom = expanded
                .as_deref()
                .filter(|_| console.project.custom_command(&draft));
            if draft.text.trim_start().starts_with("/login ") {
                ui.user("/login");
            } else if slash && custom.is_none() {
                ui.slash_command(&draft.text);
            } else {
                ui.user(custom.unwrap_or(&draft.text));
                for label in draft.labels() {
                    ui.notice(&label);
                }
            }
        }
        if exit {
            break;
        }
        if task.is_empty() {
            continue;
        }
        if shell {
            if let Err(err) = tui::work(true, console.shell(task)).await {
                tui::failed(ui, &err);
            }
            continue;
        }
        if expanded.is_none() {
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
                tui::notice(&format!("novi: {err:#}"), crate::style::Tone::Error);
            }
        } else {
            let task = expanded.as_deref().unwrap_or_else(|| literal_task(task));
            if tui::active() {
                console.submit_interactive(task, draft).await?;
            } else if let Err(err) = console.send(task, draft).await {
                console.failed(&err)?;
            }
        }
    }
    if tui::active()
        && let Some(agent) = &console.active
    {
        let info = &agent.session.info;
        let cost = info
            .cost_usd
            .map(|n| format!(" · ${n:.4}"))
            .unwrap_or_default();
        tui::exit_notice(&format!(
            "Session saved · {} in · {} out{cost} · novi -c resumes it here (or --resume {})",
            info.input_tokens, info.output_tokens, info.id
        ))?;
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
    let mut child = crate::bash::ProcessGroup::spawn(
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
            .kill_on_drop(true),
    )?;
    let status = tokio::time::timeout(std::time::Duration::from_secs(900), child.0.wait())
        .await
        .context("update timed out; check the installed version")??;
    ensure!(status.success(), "cargo install failed: {status}");
    Ok(())
}
