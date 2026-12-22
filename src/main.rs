mod agent;
mod bash;
mod config;
mod model;
mod transcript;

use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    io::{self, IsTerminal, Read},
    process::ExitCode,
};

const HELP: &str = "novi [--yes] [--] [TASK]

Run one task, read it from a pipe, or start a conversation on a terminal.
  --yes      Allow all Bash commands without confirmation (no sandbox)
  -h, --help Show this help

Config: ~/.novi/config.json (OpenAI Responses API)
Environment: OPENAI_API_KEY, OPENAI_BASE_URL, NOVI_MODEL, NOVI_MAX_TURNS";

// A blocking terminal read must not keep the Tokio runtime alive after Ctrl-C.
async fn read_input(all: bool) -> Result<String> {
    let (send, recv) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut input = String::new();
        let result = if all {
            io::stdin().read_to_string(&mut input)
        } else {
            io::stdin().read_line(&mut input)
        };
        let _ = send.send(result.map(|_| input));
    });
    Ok(recv.await??)
}

async fn run() -> Result<()> {
    let mut args = env::args().skip(1).peekable();
    let mut yes = false;
    while let Some(arg) = args.peek() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            "--yes" => yes = true,
            "--" => {
                args.next();
                break;
            }
            flag if flag.starts_with('-') => bail!("unknown option {flag}\n{HELP}"),
            _ => break,
        }
        args.next();
    }
    let mut task = args.collect::<Vec<_>>().join(" ");
    let terminal = io::stdin().is_terminal() && io::stderr().is_terminal();
    let chat = task.is_empty() && terminal;
    if task.is_empty() && !chat {
        task = read_input(true).await?;
    }
    ensure!(chat || !task.trim().is_empty(), "no task given\n{HELP}");
    let max_turns = match env::var("NOVI_MAX_TURNS") {
        Ok(n) => n.parse::<usize>().context("invalid NOVI_MAX_TURNS")?,
        Err(env::VarError::NotPresent) => 1000,
        Err(e) => return Err(e.into()),
    };
    ensure!(max_turns > 0, "NOVI_MAX_TURNS must be positive");
    let mut agent = agent::Agent::new(yes, terminal, max_turns)?;
    loop {
        if chat {
            eprint!("novi> ");
            task = read_input(false).await?;
            if task.is_empty() || task.trim() == "/exit" {
                break;
            }
            if task.trim().is_empty() {
                continue;
            }
        }
        println!("{}", agent.submit(&task).await?);
        if !chat {
            break;
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    tokio::select! {
        biased;
        _ = tokio::signal::ctrl_c() => {
            eprintln!("novi: interrupted. Earlier commands may have changed files. Check the working tree.");
            ExitCode::from(130)
        }
        result = run() => match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => { eprintln!("novi: {e:#}"); ExitCode::FAILURE }
        }
    }
}
