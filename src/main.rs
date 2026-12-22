mod agent;
mod bash;
mod cli;
mod config;
mod model;
mod session;
mod transcript;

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
    tokio::select! {
        biased;
        _ = tokio::signal::ctrl_c() => {
            eprintln!("novi: interrupted. Earlier commands may have changed files. Check the working tree.");
            ExitCode::from(130)
        }
        result = cli::run() => match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => { eprintln!("novi: {e:#}"); ExitCode::FAILURE }
        }
    }
}
