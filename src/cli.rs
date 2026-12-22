use crate::{
    agent::Agent,
    config::Config,
    read_input,
    session::{self, Session},
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use std::{
    env,
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

const CHAT_HELP: &str = "/new or /clear   Start fresh (keep old history)
/sessions        List sessions in this directory
/resume [ID]     Switch to a session or choose one
/fork            Continue in a copy
/rename TITLE    Change the current title
/context         Show the current context and usage
/export [FILE]   Export Markdown (default: stdout)
/delete          Move this session to trash
/help, /exit";

#[derive(Parser)]
#[command(
    version,
    about = "Run a task, read one from stdin, or start a conversation.",
    after_help = "Config: ~/.novi/config.json (OpenAI Responses API)\nEnvironment: OPENAI_API_KEY, OPENAI_BASE_URL, NOVI_MODEL, NOVI_MAX_TURNS\nType /help in a conversation for local commands."
)]
struct Cli {
    /// Allow Bash commands without confirmation (no sandbox)
    #[arg(long)]
    yes: bool,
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
    /// Save the conversation as Markdown; never overwrite a file
    Export {
        id: String,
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
    eprint!("Move session {id} to trash? [y/N] ");
    ensure!(
        read_input(false).await?.trim().eq_ignore_ascii_case("y"),
        "cancelled"
    );
    Ok(())
}

fn export(session: &Session, path: Option<PathBuf>) -> Result<()> {
    let content = session.markdown()?;
    if let Some(path) = path {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(content.as_bytes())?;
        tmp.persist_noclobber(&path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        eprintln!("exported {}", path.display());
    } else {
        print!("{content}");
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
            Action::Export { id, output } => export(&Session::open(&id)?, output)?,
            Action::Rename { id, title } => Session::open(&id)?.rename(&title.join(" "))?,
            Action::Fork { id } => println!("{}", Session::open(&id)?.fork()?.info.id),
            Action::Rm { id, yes } => {
                let session = Session::open(&id)?;
                let id = &session.info.id;
                if !yes {
                    eprintln!("{}", session.info.label());
                    confirm_delete(id, terminal).await?;
                }
                session.trash()?;
                eprintln!("moved to trash; restore with novi sessions restore {id}");
            }
            Action::Restore { id } => session::restore(&id)?,
        }
        Ok(())
    }
}

async fn pick() -> Result<String> {
    let rows = session::list(false, false)?;
    ensure!(
        !rows.is_empty(),
        "no sessions here; try novi sessions --all"
    );
    for (i, row) in rows.iter().enumerate() {
        eprintln!("{:3}  {}", i + 1, row.label());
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
    yes: bool,
    terminal: bool,
    max_turns: usize,
    active: Option<Agent>,
}

impl Console {
    fn switch(&mut self, session: Session, config: Config) -> Result<()> {
        self.active = Some(Agent::new(
            session,
            config,
            self.yes,
            self.terminal,
            self.max_turns,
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
        let session = Session::open(id)?;
        session.check_cwd()?;
        let config = Config::load()?;
        if session.info.cwd.is_none() {
            eprintln!("legacy session: next message binds it to this directory");
        }
        if self.terminal {
            session.preview();
        }
        self.switch(if fork { session.fork()? } else { session }, config)
    }

    async fn local(&mut self, line: &str) -> Result<()> {
        let (cmd, arg) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let arg = arg.trim();
        match cmd {
            "/help" => eprintln!("{CHAT_HELP}"),
            "/sessions" => {
                let rows = session::list(arg == "--all", false)?;
                if rows.is_empty() {
                    eprintln!(
                        "No sessions here. Use /sessions --all to include other directories."
                    );
                }
                for row in rows {
                    eprintln!("{}", row.label());
                }
            }
            "/new" | "/clear" if arg.is_empty() => {
                self.active = None;
                eprintln!("empty context; previous session kept");
            }
            "/resume" => {
                let id = if arg.is_empty() {
                    pick().await?
                } else {
                    arg.to_owned()
                };
                self.resume(&id, false)?;
            }
            "/fork" => {
                let branch = self.current()?.fork()?;
                self.switch(branch, Config::load()?)?;
            }
            "/rename" => self.current()?.rename(arg)?,
            "/export" => export(self.current()?, (!arg.is_empty()).then(|| arg.into()))?,
            "/context" => {
                let current = self.current()?;
                eprintln!(
                    "{}\n{}",
                    current.info.label(),
                    current.transcript.path().display()
                );
                eprintln!(
                    "{} items · {} input ({} cached) · {} output tokens",
                    current.transcript.items().len(),
                    current.info.input_tokens,
                    current.info.cached_tokens,
                    current.info.output_tokens
                );
                let visible: Vec<_> = current
                    .transcript
                    .items()
                    .iter()
                    .filter(|i| i["type"] != "reasoning")
                    .collect();
                eprintln!("{}", serde_json::to_string_pretty(&visible)?);
            }
            "/delete" if arg.is_empty() => {
                let id = self.current()?.info.id.clone();
                confirm_delete(&id, self.terminal).await?;
                self.current()?.trash()?;
                self.active = None;
                eprintln!("moved to trash; restore with novi sessions restore {id}");
            }
            _ => bail!("unknown command or arguments: {cmd}; use /help or // for literal text"),
        }
        Ok(())
    }

    async fn send(&mut self, task: &str) -> Result<()> {
        if self.active.is_none() {
            let config = Config::load()?;
            self.switch(Session::new()?, config)?;
        }
        let agent = self.active.as_mut().context("no active session")?;
        println!("{}", agent.submit(task).await?);
        Ok(())
    }
}

pub async fn run() -> Result<()> {
    let args = Cli::parse();
    let terminal = io::stdin().is_terminal() && io::stderr().is_terminal();
    if let Some(Command::Sessions(sessions)) = args.command {
        ensure!(
            !args.yes && !args.fork && !args.cont && args.resume.is_none(),
            "use session options after 'sessions'"
        );
        return sessions.run(terminal).await;
    }
    ensure!(
        !args.fork || args.cont || args.resume.is_some(),
        "--fork requires --resume or -c"
    );
    let max_turns = match env::var("NOVI_MAX_TURNS") {
        Ok(n) => n.parse::<usize>().context("invalid NOVI_MAX_TURNS")?,
        Err(env::VarError::NotPresent) => 1000,
        Err(e) => return Err(e.into()),
    };
    ensure!(max_turns > 0, "NOVI_MAX_TURNS must be positive");
    let mut console = Console {
        yes: args.yes,
        terminal,
        max_turns,
        active: None,
    };
    if let Some(id) = args.resume {
        let id = match id {
            Some(id) => id,
            None => {
                ensure!(terminal, "--resume requires an ID without a terminal");
                pick().await?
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
        return console.send(&task).await;
    }
    loop {
        eprint!("novi> ");
        let line = read_input(false).await?;
        if line.is_empty() || line.trim() == "/exit" {
            break;
        }
        let task = line.trim();
        if task.is_empty() {
            continue;
        }
        if task.starts_with('/') && !task.starts_with("//") {
            if let Err(err) = console.local(task).await {
                eprintln!("novi: {err:#}");
            }
        } else {
            console
                .send(if task.starts_with("//") {
                    &task[1..]
                } else {
                    task
                })
                .await?;
        }
    }
    Ok(())
}
