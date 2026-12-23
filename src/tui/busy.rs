//! Local actions during a turn never borrow the active agent or read its stdin.
use super::line;

use super::*;
use crate::cli::interactive;
use tokio::sync::mpsc;

tokio::task_local! {static SIDE_SHELL: ();}

pub(super) fn preview(text: &str) -> bool {
    SIDE_SHELL
        .try_with(|_| {
            with(|v| {
                v.side_tail = clean(text)
                    .lines()
                    .rev()
                    .take(4)
                    .map(str::to_owned)
                    .collect();
                v.screen.dirty = true;
            })
        })
        .is_ok()
}

// Finish an already authorized command even if the final model event arrives
// first. Console::send drains shared results before deciding whether to stop.
pub async fn during(
    yes: bool,
    key: Option<String>,
    turn: impl Future<Output = Result<()>>,
) -> Result<()> {
    if !active() {
        return turn.await;
    }
    let (tx, mut rx) = mpsc::channel(1);
    with(|v| v.side = Some(tx));
    tokio::pin!(turn);
    let result = loop {
        let task = tokio::select! {
            biased;
            task=rx.recv()=>task.context("command channel closed")?,
            result=&mut turn=>break result,
        };
        let mut action = Box::pin(run(task, yes, key.as_deref()));
        tokio::select! {
            biased;
            _=&mut action=>{},
            result=&mut turn=>{
                with(|v|v.side=None);
                action.await;
                break result;
            }
        }
    };
    with(|v| v.side = None);
    result
}
async fn run(task: String, yes: bool, key: Option<&str>) {
    let result = dispatch(&task, yes, key).await;
    with(|v| {
        v.side_tail.clear();
        v.side_stop = None;
    });
    if let Err(err) = result {
        line!("  {}", single(&format!("{err:#}")));
    }
}
async fn dispatch(task: &str, yes: bool, key: Option<&str>) -> Result<()> {
    let (name, arg) = task.split_once(char::is_whitespace).unwrap_or((task, ""));
    let arg = arg.trim();
    match name {
        "/theme" => {
            if let Some(ui) = interactive::theme(arg).await? {
                with(|v| {
                    v.ui = ui;
                    v.screen.theme(ui);
                    v.changed_theme = Some(ui);
                });
            }
        }
        "/mouse" => line!("  Mouse {}", if mouse(arg)? { "on" } else { "off" }),
        "/vim" => line!("  Vim {}", if vim(arg)? { "on" } else { "off" }),
        "/thinking" => thinking(arg).await?,
        "/copy" => {
            let info = with(|v| v.info.clone())
                .flatten()
                .context("no active session")?;
            interactive::copy(arg, &crate::session::replies(&info)?).await?;
        }
        "/status" | "/usage" => {
            let (ui, info, provider, credential) = with(|v| {
                (
                    v.ui,
                    v.info.clone(),
                    v.status["provider"].as_str().unwrap_or_default().to_owned(),
                    v.credential.clone(),
                )
            })
            .context("missing TUI")?;
            if let Some(info) = info {
                let footer = with(|v| v.footer.clone()).context("missing footer")?;
                ui.status(&footer, &info, &provider);
                if name == "/status" {
                    ui.notice(&credential);
                }
            }
        }
        "/help" => {
            if let Some(ui) = with(|v| v.ui) {
                help(ui);
            }
        }
        "/skills" => {
            let skills = with(|v| {
                v.commands
                    .iter()
                    .filter(|(_, c)| c.skill)
                    .map(|(n, c)| format!("  {n}  {}", single(&c.about)))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
            line!("  {} skills", skills.len());
            for skill in skills {
                line!("{skill}");
            }
        }
        _ if task.starts_with('!') => {
            let private = task.starts_with("!!");
            let cmd = task[if private { 2 } else { 1 }..].trim();
            ensure!(!cmd.is_empty(), "expected a shell command");
            ensure!(
                yes || crate::bash::confirm(cmd, 120, !private).await?,
                "Bash denied; command not run"
            );
            let (tx, rx) = oneshot::channel();
            with(|v| v.side_stop = Some(tx));
            let output = tokio::select! {
                biased;
                _=rx=>anyhow::bail!("Shell stopped · check for partial changes"),
                output=SIDE_SHELL.scope((),crate::bash::execute(cmd,None,120,key))=>crate::bash::for_model(output?),
            };
            line!("{}", clean(&output));
            if !private {
                let mut msg = format!("I ran this command myself:\n$ {cmd}\n{output}");
                if let Some(k) = key {
                    msg = msg.replace(k, "[redacted]");
                }
                with(|v| v.queue.push(clean(&msg).into()));
                line!("  Shared at the next step");
            }
        }
        _ => anyhow::bail!("unknown local command"),
    }
    Ok(())
}
