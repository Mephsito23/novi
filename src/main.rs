mod account;
mod acp;
mod agent;
mod attachments;
mod bash;
mod cli;
mod compaction;
mod config;
mod context;
mod extensions;
mod markdown;
mod model;
mod platform;
mod project;
mod session;
mod style;
mod trace;
mod transcript;
mod tui;
mod ui;

use anyhow::Result;
use std::{
    io::{self, Read},
    process::ExitCode,
};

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

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    // Drop the active editor or spinner before printing the interruption notice.
    let result = tokio::select! {
        biased;
        _ = tokio::signal::ctrl_c() => None,
        result = cli::run() => Some(result),
    };
    match result {
        None => {
            eprintln!(
                "novi: interrupted. Earlier commands may have changed files. Check the working tree."
            );
            ExitCode::from(130)
        }
        Some(Ok(())) => ExitCode::SUCCESS,
        Some(Err(e))
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted) =>
        {
            eprintln!("novi: interrupted");
            ExitCode::from(130)
        }
        Some(Err(e)) => {
            eprintln!("novi: {}", style::clean(&format!("{e:#}")));
            ExitCode::FAILURE
        }
    }
}
