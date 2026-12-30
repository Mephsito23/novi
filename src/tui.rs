//! One task owns the terminal for the whole conversation. Model calls and tools
//! only publish output; the event loop is the sole reader of terminal input.
mod appearance;
mod busy;
pub use busy::during;
mod editing;
#[cfg(unix)]
mod events;
pub(crate) mod goal;
mod meter;
mod picker;
pub use picker::secret;
pub use picker::{ask, fixed_pick, model_picker, pick};
mod remote;
mod replay;
mod screen;
pub use replay::replay;
mod select;
mod summary;
use summary::show_summary;
mod tools;
use crate::agent::tools::ToolDisplay;
use crate::style::{Tone::*, Ui, clean, fit, single, size};
use crate::ui::Footer;
use anyhow::{Context, Result, ensure};
use crossterm::event::{self, Event, KeyCode as Key, KeyEventKind, KeyModifiers as Mod};
#[cfg(windows)]
use futures_util::StreamExt;
use screen::Screen;
pub(crate) use screen::wrap;
use std::{cell::RefCell, time::Instant};
use std::{
    io::{self, Write},
    time::Duration,
};
use tokio::sync::oneshot;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const FPS: f64 = 60.;
const COMMANDS: &[(&str, &str)] = &[
    ("/help", "Show commands and shortcuts"),
    ("/new", "Start a fresh conversation"),
    (
        "/goal",
        "Run one persistent goal · Esc interrupts · steer/pause from another terminal",
    ),
    ("/sessions", "List sessions · --all for every folder"),
    ("/resume", "Choose a session or enter its ID"),
    ("/fork", "Continue in a copy"),
    ("/branch", "Alias for /fork"),
    ("/rename", "Set the session title"),
    ("/context", "Open transcript in editor · show to inspect"),
    (
        "/export",
        "Save HTML · notes.md for Markdown · - for stdout",
    ),
    ("/delete", "Move this session to trash"),
    ("/clear", "Start fresh, keep history"),
    ("/status", "Model, context and session usage"),
    ("/mouse", "Toggle mouse wheel scrolling"),
    ("/theme", "Set colors · auto, dark or light"),
    ("/copy", "Copy last reply · N or code [N]"),
    ("/thinking", "Reasoning summaries · titles, full or off"),
    ("/mcp", "List MCP servers · /mcp SERVER [TOOL]"),
    (
        "/remote",
        "SSH workspace · ssh HOST, cd, status, exec, reconnect, disconnect",
    ),
    ("/login", "Sign in · ChatGPT, Copilot, API keys or gateway"),
    ("/logout", "Sign out or remove a saved API key"),
    ("/model", "Choose a model · Alt+P"),
    ("/effort", "Set reasoning effort · default to reset"),
    ("/usage", "Session cost, tokens and tool counts"),
    ("/vim", "Toggle Vim input mode"),
    ("/skills", "List available skills"),
    ("/trust", "Show project trust and root"),
    ("/init", "Ask the model to write AGENTS.md"),
    ("/review", "Review uncommitted changes"),
    ("/quit", "Quit novi"),
    ("/exit", "Quit novi"),
];

pub fn builtin(cmd: &str) -> bool {
    COMMANDS.iter().any(|(c, _)| cmd == *c)
}
pub fn reset_image_budget(name: Option<&str>) -> Result<()> {
    if active() {
        let limit = crate::config::image_limit(name)?;
        with(|v| v.image_limit = limit);
    }
    Ok(())
}
pub fn project(p: &crate::project::Project) {
    with(|v| v.project = p.clone());
}
pub fn first_message(text: String) -> Result<Draft> {
    let mut draft = Draft::from(clean(&text));
    if let Some(Err(err)) = with(|v| draft.prepare_images(&v.project, v.image_limit)) {
        refill(draft);
        return Err(err);
    }
    Ok(draft)
}
pub fn refill(draft: Draft) {
    with(|v| v.editor.draft = draft);
}
pub fn distance(cmd: &str, name: &str) -> usize {
    if cmd.len() > 256 || name.len() > 256 {
        return usize::MAX;
    }
    let mut row: Vec<_> = (0..=name.len()).collect();
    for (i, c) in cmd.bytes().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, b) in name.bytes().enumerate() {
            let old = row[j + 1];
            row[j + 1] = (prev + usize::from(b != c)).min(old.min(row[j]) + 1);
            prev = old;
        }
    }
    row[name.len()]
}
pub fn suggest(cmd: &str) -> String {
    let mut names: Vec<_> = COMMANDS.iter().map(|r| r.0.to_owned()).collect();
    with(|v| names.extend(v.project.commands.keys().cloned()));
    if let Some((1..=2, name)) = names.iter().map(|name| (distance(cmd, name), name)).min() {
        format!(" Did you mean {name}?")
    } else {
        String::new()
    }
}
pub fn help(ui: Ui) {
    for group in ["Conversation", "Session", "Model", "Setup"] {
        line!("{}", ui.paint(Bold, &format!("   {group}")));
        for &(cmd, about) in COMMANDS {
            let category = match cmd {
                "/fork" | "/branch" | "/context" | "/copy" | "/thinking" | "/export"
                | "/review" | "/init" | "/goal" => "Conversation",
                "/sessions" | "/new" | "/clear" | "/resume" | "/status" | "/delete" | "/rename"
                | "/exit" | "/quit" => "Session",
                "/model" | "/effort" | "/usage" => "Model",
                _ => "Setup",
            };
            if category == group {
                line!("    {}  {about}", ui.paint(Accent, &format!("{cmd:<10}")));
            }
        }
    }
    crate::tui::line!("   !cmd  share output next turn · !!cmd  keep private");
    if ui.live {
        for row in appearance::shortcuts(ui, size().0, false) {
            line!("{row}");
        }
        line!("   Ctrl+U  clear · \\ Enter  new line · ?  shortcuts");
    }
    crate::tui::line!("   //   send a message beginning with /");
}

mod input;
pub use input::{Draft, fit_image, project_image};
tokio::task_local! { static VIEW: RefCell<View>; }

// Calls outside the interactive task keep the ordinary CLI output paths.
fn with<T>(f: impl FnOnce(&mut View) -> T) -> Option<T> {
    VIEW.try_with(|v| f(&mut v.borrow_mut())).ok()
}
pub fn copy(s: String) -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    if std::env::var_os("SSH_CONNECTION").is_none() || !active() {
        match arboard::Clipboard::new().and_then(|mut c| c.set_text(s.as_str())) {
            Ok(()) => return Ok(()),
            Err(err) if !active() => return Err(err.into()),
            _ => {}
        }
    }
    ensure!(s.len() <= 100_000, "selection too large for OSC 52");
    let mut out = io::stderr().lock();
    write!(out, "\x1b]52;c;{}\x07", STANDARD.encode(s))?;
    out.flush()?;
    Ok(())
}
pub fn active() -> bool {
    VIEW.try_with(|_| ()).is_ok()
}
pub(crate) const PROMPT_GUIDE: &str = " │ ";

pub fn prompt(rendered: String, user: bool) {
    if active() {
        with(|v| v.screen.prompt(rendered, user));
    } else {
        line!("{rendered}");
    }
}
pub fn exit_notice(text: &str) -> io::Result<()> {
    VIEW.with(|v| v.borrow_mut().screen.leave())?;
    writeln!(io::stderr(), " ◇ {}", single(text))
}
pub fn write(text: &str) -> io::Result<()> {
    if with(|v| v.screen.append(text)).is_none() {
        io::stderr().write_all(text.as_bytes())?;
    }
    Ok(())
}
macro_rules! line {
    () => { $crate::tui::line!("") };
    ($($arg:tt)*) => {{let _ = $crate::tui::write(&format!("{}\n", format_args!($($arg)*)));}};
}
pub(crate) use line;

// Keep command feedback in the conversation gutter, including hard and soft wraps.
pub(crate) fn notice(text: &str, tone: crate::style::Tone) {
    let text = clean(text);
    if !active() {
        line!("{text}");
        return;
    }
    with(|v| {
        let first = if matches!(tone, Error) {
            " ╰─ "
        } else {
            " ├─ "
        };
        let rows = text
            .lines()
            .enumerate()
            .map(|(i, line)| {
                let guide = if i == 0 { first } else { " │  " };
                v.ui.paint(Rule, guide) + &v.ui.paint(tone, line)
            })
            .collect::<Vec<_>>();
        v.screen.notice(rows.join("\n"));
        if matches!(tone, Error) {
            v.screen.append("\n");
        }
    });
}

pub fn shell_command(command: &str, key: Option<&str>) {
    with(|v| {
        let output = if v.side_stop.is_some() {
            &mut v.screen.side_output
        } else {
            &mut v.screen.live_tool
        };
        let mut safe = crate::bash::redact_output(command);
        if let Some(key) = key {
            safe = safe.replace(key, "[redacted]");
        }
        output.command = clean(&safe);
    });
}

pub fn shell_output(output: String) {
    let output = crate::bash::for_model(output);
    if !active() {
        line!("{}", clean(&output));
        return;
    }
    let (body, time) = tools::split_exit(&output);
    with(|v| v.screen.shell_result(body, time, v.side_stop.is_some()));
}

pub fn vim(arg: &str) -> Result<bool> {
    VIEW.try_with(|v| {
        let mut v = v.borrow_mut();
        let enabled = match arg {
            "" => !v.editor.vim,
            "on" => true,
            "off" => false,
            _ => anyhow::bail!("usage: /vim [on|off]"),
        };
        crate::config::save_preference(
            "editor_mode",
            serde_json::json!(if enabled { "vim" } else { "emacs" }),
        )?;
        v.editor.vim = enabled;
        v.editor.normal = false;
        v.editor.anchor = None;
        Ok(v.editor.vim)
    })
    .context("requires TUI")?
}
pub fn mouse(arg: &str) -> Result<bool> {
    VIEW.try_with(|v| {
        let mut view = v.borrow_mut();
        let enabled = match arg {
            "on" => true,
            "off" => false,
            "" => !view.screen.mouse,
            _ => anyhow::bail!("usage: /mouse [on|off]"),
        };
        crate::config::save_preference("mouse", enabled.into())?;
        view.screen.mouse(enabled)?;
        Ok(enabled)
    })
    .map_err(|_| anyhow::anyhow!("mouse capture requires an interactive terminal"))?
}

pub fn phase(label: &'static str) -> bool {
    with(|v| {
        if label == "Thinking" {
            v.summary.clear();
            v.title.clear();
            v.partial.clear();
            v.summaries.clear();
        }
        v.phase = label;
        v.phase_time = Instant::now();
    })
    .is_some()
}
pub fn streamed(delta: &str) {
    with(|v| {
        v.partial.push_str(delta);
        v.screen.preview(delta);
        v.phase = "Writing";
        v.chars += delta.chars().count();
    });
}
pub(super) fn discard_attempt() {
    with(|v| {
        v.chars = v.chars.saturating_sub(v.partial.chars().count());
        v.partial.clear();
        v.summary.clear();
        v.summaries.clear();
        v.screen.finish_preview(false);
    });
}
pub fn committed() {
    with(|v| v.partial.clear());
}
pub fn interrupted() -> String {
    with(|v| std::mem::take(&mut v.stopped)).unwrap_or_default()
}
pub async fn thinking(arg: &str) -> Result<()> {
    let current = with(|v| v.thinking).context("requires TUI")?;
    let choice;
    let arg = if arg.is_empty() {
        choice = fixed_pick(
            "Reasoning summaries",
            "Saved for future sessions",
            vec![
                ("titles".into(), "current step in the activity line".into()),
                (
                    "full".into(),
                    "show the full summary in the conversation".into(),
                ),
                ("off".into(), "hide summaries".into()),
            ],
            current,
        )
        .await?;
        let Some(name) = choice.as_deref() else {
            return Ok(());
        };
        name
    } else {
        arg
    };
    let mode = with(|v| v.save_thinking(arg)).context("requires TUI")??;
    line!("  Thinking · {mode}");
    Ok(())
}
pub fn wants_summary() -> bool {
    with(|v| v.thinking != "off").unwrap_or(false)
}
pub fn summary(delta: &str, done: bool) {
    with(|v| {
        if v.thinking == "off" || v.phase != "Thinking" {
            return;
        }
        v.summary.push_str(delta);
        if !v.summary.is_empty() {
            if v.title.is_empty() {
                v.title = summary::live(&v.summary);
            }
            if done {
                v.title.clear();
                let text = std::mem::take(&mut v.summary);
                if v.thinking == "full" {
                    v.screen.summary_preview += &summary::render(v.ui, &text);
                    v.screen.dirty = true;
                }
                v.summaries.push(text);
            }
        }
    });
}
pub fn final_summary(items: &[serde_json::Value]) {
    with(|v| {
        let preview = std::mem::take(&mut v.screen.summary_preview);
        if !preview.is_empty() && v.thinking == "full" {
            v.screen.append(&preview);
        }
        if v.thinking == "off" {
            return;
        }
        let mut parts: Vec<_> = items
            .iter()
            .filter(|i| i["type"] == "reasoning")
            .flat_map(|i| i["summary"].as_array().into_iter().flatten())
            .filter_map(|p| p["text"].as_str())
            .map(str::to_owned)
            .collect();
        if parts.is_empty() && !v.summary.is_empty() {
            parts.push(std::mem::take(&mut v.summary));
        }
        if v.summaries.is_empty() {
            for text in parts {
                if v.thinking == "full" {
                    show_summary(&mut v.screen, v.ui, &text);
                }
                v.summaries.push(text);
            }
        }
    });
}
pub fn take_summaries() -> Vec<String> {
    with(|v| std::mem::take(&mut v.summaries)).unwrap_or_default()
}
pub fn usage(mut footer: Footer) {
    with(|v| {
        // The Goal row shows cumulative spend instead of a second, per-session price.
        if v.goal.is_some() {
            footer.cost = None;
        }
        v.footer = footer;
    });
}
pub fn end_preview(keep: bool) {
    with(|v| v.screen.finish_preview(keep));
}
pub fn reply(text: &str) {
    with(|v| v.screen.reply(text.to_owned()));
}
pub fn tool(display: ToolDisplay, output: &str) {
    with(|v| v.screen.tool(display, output, None));
}
pub fn login_url(url: String, hint: &str) {
    with(|v| {
        v.login_hint = Some(format!("{hint} · Ctrl+Y copy link · Esc cancel\n{url}"));
        v.login_url = Some(url);
    });
}
pub fn login_hint(hint: String) {
    with(|v| v.login_hint = Some(hint));
}
pub fn start_tool(display: &ToolDisplay) {
    with(|v| v.screen.start_tool(display));
}
pub fn live_tool(text: &str, replace_last: bool, clear: bool) {
    if busy::preview(text, replace_last, clear) {
        return;
    }
    with(|v| v.screen.update_live(text, replace_last, clear));
}
pub fn retry(note: String) {
    with(|v| {
        v.phase = "Retrying";
        v.title = single(&note);
    });
}
pub fn take_theme() -> Option<Ui> {
    with(|v| v.changed_theme.take()).flatten()
}
pub fn pending_session(info: &crate::session::Info, model: &str, effort: Option<&str>) {
    with(|v| {
        v.info = Some(info.clone());
        v.status = serde_json::json!({"session":info.id,"model":model,"effort":effort,"model_calls":0,"tool_calls":0,"context_edits":info.context_edits,"input_tokens":0,"output_tokens":0,"cost_usd":0.});
    });
}
pub fn session_status(info: &crate::session::Info, cfg: &crate::config::Config) {
    with(|v| {
        v.image_limit = cfg.image_limit;
        if let Some(goal) = &mut v.goal {
            goal.cost = info.cost_usd;
            goal.requests = info.turns;
        }
        v.info = Some(info.clone());
        v.connection = Some(crate::ui::Status::new(cfg, &v.project));
        v.server = cfg.endpoint.host_str().unwrap_or_default().to_string();
        v.status = serde_json::json!({"model_calls":info.calls(),"tool_calls":info.tool_calls,"context_edits":info.context_edits,"model":cfg.model,"provider":cfg.provider.name(),"effort":cfg.reasoning_effort,
        "last_context_tokens":info.last_context_tokens,"session":info.id,"input_tokens":info.input_tokens,"output_tokens":info.output_tokens,"cost_usd":info.cost_usd})
    });
}
pub fn context_change(before: u64, after: u64, window: u64, by_model: bool, images: i64) -> bool {
    if window == 0 || before == 0 {
        return false;
    }
    let a = (before as f64 / window as f64).min(1.);
    let b = (after as f64 / window as f64).min(1.);
    with(|v| {
        let note = meter::edit_note(before, after, images);
        let result = meter::result(v.ui, by_model, &note);
        if (a - b).abs() > 0.005 && v.slam.is_none() && !v.screen.scrolled() {
            v.screen.hold(true);
            v.slam = Some(meter::Slam::new(a, b, by_model, note));
        }
        v.screen.append(&format!("{result}\n"));
    })
    .is_some()
}
pub fn clear() {
    refresh_footer();
    with(|v| {
        v.slam = None;
        v.info = None;
        v.connection = None;
    });
    with(|v| v.status = serde_json::json!({}));
    with(|v| v.screen.clear());
}
pub fn steer() -> Option<(usize, String)> {
    with(|v| {
        let draft = v.queue.get(v.steering)?;
        if draft.draft.images().next().is_some() {
            return None;
        }
        v.steering += 1;
        Some((v.steering - 1, draft.message.clone()))
    })
    .flatten()
}
pub fn consume_steered(indices: &[usize], skills: &mut Vec<std::path::PathBuf>) {
    with(|v| {
        for &index in indices {
            if let Some(item) = v.queue.get(index).filter(|item| item.custom) {
                v.screen.prompt(v.ui.user_text(item.display()), true);
            }
        }
        // Locked positions cannot be withdrawn. A rejected entry may precede an accepted one.
        for &index in indices.iter().rev() {
            if index < v.queue.len() {
                skills.extend(v.queue.remove(index).draft.skill_refs);
            }
        }
        v.steering = 0;
    });
}
pub struct Queued {
    pub draft: Draft,
    pub message: String,
    // Keep the original draft for withdrawal even if the template changes while queued.
    custom: bool,
}
impl Queued {
    pub fn display(&self) -> &str {
        if self.custom {
            &self.message
        } else if self.draft.shared_shell {
            // The output already has a window. Only echo the command when queued.
            tools::shared_shell(&self.draft.text).0
        } else {
            &self.draft.text
        }
    }
}
pub fn queued() -> Vec<Queued> {
    with(|v| std::mem::take(&mut v.queue)).unwrap_or_else(|| {
        crate::cli::events::queued()
            .into_iter()
            .map(|message| Queued {
                draft: message.clone().into(),
                message,
                custom: false,
            })
            .collect()
    })
}

static REFRESH: tokio::sync::Notify = tokio::sync::Notify::const_new();
pub fn refresh_footer() {
    REFRESH.notify_one();
}
async fn refresh_status() {
    loop {
        let script = crate::config::status_line().ok().flatten();
        let refresh = script
            .as_ref()
            .map_or(Duration::from_secs(2), |s| s.refresh());
        let payload = VIEW.with(|v| {
            let v = v.borrow();
            let mut data = v.status.clone();
            data["cwd"] = serde_json::json!(std::env::current_dir().ok());
            data["busy"] = v.cancel.is_some().into();
            data["phase"] = v.phase.into();
            data["status"] = v
                .info
                .as_ref()
                .and_then(|i| i.status.as_deref())
                .unwrap_or("idle")
                .into();
            data["elapsed_s"] = serde_json::json!(v.info.as_ref().map(|i| {
                (chrono::Utc::now() - i.created_at)
                    .num_milliseconds()
                    .max(0) as f64
                    / 1000.
            }));
            if data["model"].is_null() {
                data["model"] = v.footer.model.clone().into();
            }
            data["context_tokens"] = v.footer.context.into();
            data["context_window"] = v.footer.window.into();
            data
        });
        let text = match &script {
            Some(script) => script.run(&payload).await.unwrap_or_default(),
            None => String::new(),
        };
        with(|v| {
            v.custom_status = text;
            v.screen.dirty = true;
        });
        let deadline = tokio::time::Instant::now() + refresh;
        loop {
            tokio::select! {
                _=REFRESH.notified()=>break,
                _=tokio::time::sleep_until(deadline)=>break,
                _=tokio::time::sleep(Duration::from_secs(2))=>if crate::config::status_line().ok().flatten()!=script{break;}
            }
        }
    }
}
pub async fn run_account(ui: Ui, app: impl Future<Output = Result<()>>) -> Result<()> {
    run(ui, "Account", async {
        let result = app.await;
        let output = VIEW.with(|v| v.borrow_mut().screen.finish_account());
        result.and(output.map_err(Into::into))
    })
    .await
}
pub async fn run(ui: Ui, label: &str, app: impl Future<Output = Result<()>>) -> Result<()> {
    let mut view = View::new(ui, label)?;
    view.set_thinking(&crate::config::thinking()?)?;
    VIEW.scope(RefCell::new(view), async {
        #[cfg(windows)] let mut events = event::EventStream::new();
        #[cfg(unix)] let mut events=events::Events::new()?;
        let mut tick = tokio::time::interval(Duration::from_secs_f64(1. / FPS));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let status_task = refresh_status();
        tokio::pin!(app, status_task);
        type Editing = std::pin::Pin<Box<dyn Future<Output = Result<()>>>>;
        let mut external: Option<Editing> = None;
        loop {
            // Poll the application first so the editor mode changes before the next keystroke.
            tokio::select! {
                biased;
                result = &mut app => return result,
                _ = &mut status_task => {},
                result = async {
                    match external.as_mut() {
                        Some(editor) => editor.await,
                        None => std::future::pending().await,
                    }
                } => {
                    external = None;
                    if let Err(err) = result {with(|v| v.flash(&single(&format!("{err:#}"))));}
                },
                // The app may have just handed the terminal to an editor. Test
                // this when polled, after the app, not in a select! precondition.
                event = async {
                    if VIEW.with(|v|v.borrow().screen.suspended) {std::future::pending::<()>().await;}
                    #[cfg(unix)] {events.next().await.transpose()}
                    #[cfg(windows)] {events.next().await}
                } => {
                    let Some(event) = event else {return Ok(())};
                    let event = event?;
                    VIEW.with(|v| v.borrow_mut().event(event));
                    if VIEW.with(|v| std::mem::take(&mut v.borrow_mut().edit_message)){
                        external=Some(Box::pin(edit_message()));
                    }
                }
                _ = tick.tick() => {
                    VIEW.with(|v| {
                        let mut v = v.borrow_mut();
                        let ui = v.ui;
                        if !v.screen.suspended {
                            v.background.poll(ui, false)?;
                            v.screen.repeat_drag();
                            v.screen.advance_preview();
                        }
                        Ok::<_,io::Error>(())
                    })?;
                    if !VIEW.with(|v| v.borrow().needs_tick()) {continue;}
                }
            }
            VIEW.with(|v| {
                let mut v = v.borrow_mut();
                // Enter has transferred ownership to the app. Don't briefly paint
                // an idle editor before the app starts the turn or opens a picker.
                if !v.screen.suspended && (v.waiting.is_some() || v.cancel.is_some() || v.question.is_some() || v.picker.is_some()) {
                    v.draw()?;
                }
                Ok::<_, io::Error>(())
            })?;
        }
    })
    .await
}

pub async fn read(
    ui: Ui,
    footer: Footer,
    sessions: Option<&[crate::session::Info]>,
) -> Result<Option<Draft>> {
    if with(|v| v.quit) == Some(true) {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    let (tx, rx) = oneshot::channel();
    VIEW.with(|v| {
        let mut v = v.borrow_mut();
        if let Some(editor) = v.parked.take() {
            v.editor = editor;
        }
        v.ui = ui;
        v.screen.theme(ui);
        if !v.screen.suspended {
            v.background.poll(ui, false)?;
        }
        if let Some(rows) = sessions {
            v.sessions = Some(rows.to_vec());
        } else {
            if v.footer.model != footer.model {
                refresh_footer();
            }
            v.footer = footer;
        }
        v.waiting = Some(tx);
        v.editor.reset_menu();
        v.draw()
    })?;
    Ok(rx.await??)
}

pub async fn edit(path: &std::path::Path) -> Result<()> {
    run_editor(path, None).await
}
async fn run_editor(path: &std::path::Path, text: Option<&str>) -> Result<()> {
    use std::env;
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|key| env::var(key).ok())
        .find(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "notepad.exe".into()
            } else {
                "vi".into()
            }
        });
    let args = shlex::split(&editor).context("invalid editor arguments")?;
    let (program, args) = args.split_first().context("missing editor command")?;
    let mut command = tokio::process::Command::new(program);
    // Keep the editor's screen off redirected stdout. Do not invoke a shell.
    command.args(args);
    let mut target = path.to_owned();
    if let Some(text) = text {
        let line = text.split('\n').count();
        let col = text.rsplit('\n').next().unwrap_or_default().chars().count() + 1;
        match std::path::Path::new(program)
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
        {
            "vim" | "nvim" | "gvim" | "mvim" => {
                command.arg("+normal! G$");
            }
            "vi" | "pico" | "nvi" => {
                command.arg(format!("+{line}"));
            }
            "nano" | "rnano" => {
                command.arg(format!("+{line},{col}"));
            }
            "micro" | "emacs" | "emacsclient" => {
                command.arg(format!("+{line}:{col}"));
            }
            "code" | "code-insiders" | "cursor" => {
                command.args(["--wait", "--goto"]);
                target.as_mut_os_string().push(format!(":{line}:{col}"));
            }
            _ => {}
        }
    }
    command
        .arg(target)
        .kill_on_drop(true)
        .stdout(crate::platform::editor_stdout()?);
    VIEW.with(|v| {
        let mut v = v.borrow_mut();
        v.background.pause()?;
        v.screen.leave()
    })?;
    let status = command.status().await;
    VIEW.with(|v| v.borrow_mut().screen.enter())?;
    let status =
        status.with_context(|| format!("could not open {} with {program}", path.display()))?;
    ensure!(status.success(), "{program} exited with {status}");
    Ok(())
}

async fn edit_message() -> Result<()> {
    let draft = VIEW.with(|v| v.borrow().editor.draft.clone());
    let mut file = tempfile::Builder::new().suffix(".md").tempfile()?;
    let original = draft.expanded();
    file.write_all(original.as_bytes())?;
    run_editor(file.path(), Some(&original)).await?;
    let data = crate::session::read(file.path())?.context("message file missing")?;
    let s = clean(std::str::from_utf8(&data)?);
    let edited = draft.edited(s.strip_suffix('\n').unwrap_or(&s).into())?;
    with(|v| {
        v.editor.save();
        v.editor.anchor = None;
        if v.editor.draft.text == draft.text {
            v.editor.draft = edited;
        } else {
            // An interrupted request may have returned queued drafts while the editor owned the terminal.
            let current = &mut v.editor.draft;
            if current.text.ends_with(&draft.text) {
                let start = current.text.len() - draft.text.len();
                current.replace(start, current.text.len(), "");
                current.splice(&edited);
            } else {
                current.append(edited);
            }
        }
        v.editor.reset_menu();
    });
    Ok(())
}

// A local Shell prompt and a model tool request may overlap. Never reuse
// another prompt's sender or partially typed reply.
static DIALOG: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub async fn confirm(question: String) -> Result<bool> {
    let _guard = DIALOG.lock().await;
    let (tx, rx) = oneshot::channel();
    VIEW.with(|v| {
        let mut v = v.borrow_mut();
        v.screen.find_text(None);
        v.question = Some((question, tx));
        v.answer.clear();
        v.draw()
    })?;
    Ok(rx.await?)
}

pub async fn work<T>(local: bool, f: impl Future<Output = Result<T>>) -> Result<T> {
    if !active() {
        return f.await;
    }
    let (tx, rx) = oneshot::channel();
    with(|v| {
        v.partial.clear();
        v.stopped.clear();
        v.title.clear();
        v.local = local;
        v.cancel = Some(tx);
        v.started = Instant::now();
        v.phase_time = v.started;
        v.phase = "Thinking";
        refresh_footer();
        v.chars = 0;
        v.screen.bottom();
        v.draw()
    })
    .transpose()?;
    let result = tokio::select! {
        biased;
        _ = rx => {
            with(|v| {
                v.stopped = std::mem::take(&mut v.partial);
                v.phase="Stopping";
                // Show the transition before dropping the future kills its process group.
                let _=v.draw();
                if let Some(display)=v.screen.running_tool().cloned() {
                    v.screen.tool(display,"[stopped; result unknown · check for partial changes]",None);
                }
            });
            Err(anyhow::anyhow!("Interrupted · check any changes before retrying"))
        },
        result = f => result,
    };
    let notify = with(|v| v.started.elapsed().as_secs() >= 30 && !v.local && v.cancel.is_some())
        .unwrap_or(false);
    if notify {
        let message = match result.as_ref().err().map(crate::agent::failure_status) {
            None => "Turn finished".to_owned(),
            Some("error") => "Turn ended: failed".to_owned(),
            Some(status) => format!("Turn ended: {status}"),
        };
        notify_done(&message).await;
    }
    with(|v| {
        refresh_footer();
        v.phase = "idle";
        if v.goal.take().is_some() {
            v.screen.bottom();
        }
        v.screen.live_tool = Default::default();
        v.screen.dirty = true;
        v.steering = 0;
        v.cancel = None;
        v.login_hint = None;
        v.login_url = None;
        v.question = None;
        if v.picker.as_ref().is_some_and(|p| p.tx.is_some()) {
            v.picker = None;
        }
        v.side = None;
        v.side_stop = None;
        v.screen.side_output = Default::default();
    });
    result
}

async fn notify_done(message: &str) {
    match crate::config::notify().as_deref() {
        Ok("off") | Err(_) => return,
        Ok("system") if cfg!(target_os = "macos") => {
            let mut cmd = tokio::process::Command::new("/usr/bin/osascript");
            cmd.arg("-e")
                .arg(format!(
                    "display notification \"{message}\" with title \"novi\""
                ))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
            if matches!(tokio::time::timeout(Duration::from_secs(2),cmd.status()).await,Ok(Ok(status)) if status.success())
            {
                return;
            }
        }
        _ => {}
    }
    let _ = io::stderr().write_all(b"\x07");
}
pub fn failed(ui: Ui, err: &anyhow::Error) {
    let msg = clean(&format!(" ╰─ {err:#}"));
    line!("{}", ui.paint(Error, &msg));
    with(|v| {
        if !v.queue.is_empty() {
            v.editor.anchor = None;
            let editing = std::mem::take(&mut v.editor.draft);
            for item in v.queue.drain(..) {
                v.editor.draft.append(item.draft);
            }
            if !editing.text.is_empty() {
                v.editor.draft.append(editing);
            }
            v.screen
                .append(&ui.paint(Warn, "    Not sent · back in the input\n"));
        }
        v.screen.find_text(None);
    });
}

// Scroll single-line inputs horizontally without splitting the glyph at either edge.
fn field(prefix: &str, before: &str, tail: &str, width: usize) -> (String, usize) {
    let prefix = if prefix.width() + 3 <= width {
        prefix
    } else {
        ""
    };
    let room = width.saturating_sub(prefix.width() + 1);
    let mut used = 0;
    let start = before
        .grapheme_indices(true)
        .rev()
        .take_while(|(_, g)| {
            used += g.width();
            used <= room
        })
        .last()
        .map_or(before.len(), |p| p.0);
    let visible = &before[start..];
    let x = prefix.width() + visible.width();
    (fit(&format!("{prefix}{visible}{tail}"), width - 1), x)
}

#[derive(Default)]
struct Editor {
    draft: Draft,
    scratch: Draft,
    replaced: Option<Draft>,
    files: input::Index,
    ssh_hosts: std::cell::OnceCell<Vec<String>>,
    undo: Vec<Draft>,
    redo: Vec<Draft>,
    chord: bool,
    vim: bool,
    normal: bool,
    operator: Option<char>,
    operator_count: usize,
    last_find: Option<(char, char)>,
    kills: std::collections::VecDeque<Draft>,
    yank: Option<(usize, usize)>,
    killing: bool,
    anchor: Option<(usize, bool)>,
    register: Draft,
    named: std::collections::BTreeMap<char, (Draft, bool)>,
    register_key: Option<char>,
    prefix: Option<char>,
    count: usize,
    linewise: bool,
    column: Option<usize>,
    help_page: usize,
    help_pages: usize,
    history: Vec<String>,
    index: usize,
    selected: usize,
    hidden: bool,
    help: bool,
}
impl Editor {
    fn reset_menu(&mut self) {
        self.selected = 0;
        self.hidden = false;
        self.help = false;
    }
    fn take(&mut self) -> Draft {
        self.ssh_hosts.take();
        let draft = std::mem::take(&mut self.draft);
        if !draft.text.trim().is_empty()
            && !draft.text.trim_start().starts_with("!!")
            && !draft.shared_shell
        {
            let s = draft.history_text();
            if let Err(err) = crate::session::remember_input(&s) {
                let _ = writeln!(
                    io::stderr(),
                    "novi: input history: {}",
                    single(&err.to_string())
                );
            }
            if !s.trim().is_empty()
                && s.len() <= 65536
                && !s.trim_start().starts_with("!!")
                && !s.trim_start().starts_with("/login")
            {
                self.history.retain(|x| x != &s);
                self.history.push(s);
                if self.history.len() > 300 {
                    self.history.remove(0);
                }
            }
        }
        self.index = self.history.len();
        self.scratch = Draft::default();
        self.replaced = None;
        self.undo.clear();
        self.redo.clear();
        self.normal = false;
        self.anchor = None;
        self.operator = None;
        self.last_find = None;
        self.killing = false;
        self.yank = None;
        self.reset_vi_prefix();
        self.column = None;
        self.reset_menu();
        draft
    }
    fn complete(&mut self, value: &str) {
        let start = self.token().0;
        let remote = self.remote_argument().is_some();
        let d = &mut self.draft;
        let mut end = d.pos;
        if remote {
            end += d.text[end..]
                .find(char::is_whitespace)
                .unwrap_or(d.text.len() - end);
        } else if d.text[start..].starts_with('/') {
            end += d.text[end..]
                .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
                .unwrap_or(d.text.len() - end);
        }
        d.replace(start, end, value);
        if !value.ends_with('/') && !d.text[d.pos..].starts_with(char::is_whitespace) {
            d.insert(" ");
        }
    }
    fn token(&self) -> (usize, &str) {
        let before = &self.draft.text[..self.draft.pos];
        let at = before
            .char_indices()
            .rev()
            .find(|(i, c)| c.is_whitespace() && !before[..*i].ends_with('\\'))
            .map_or(0, |(i, c)| i + c.len_utf8());
        (at, &before[at..])
    }
    fn save(&mut self) {
        if self.undo.len() >= 100
            || self.undo.iter().map(|d| d.text.len()).sum::<usize>() > 4_000_000
        {
            self.undo.remove(0);
        }
        self.undo.push(self.draft.clone());
        self.redo.clear();
    }
    fn restore(&mut self, redo: bool) {
        let (src, dst) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(prev) = src.pop() {
            dst.push(std::mem::replace(&mut self.draft, prev));
        }
        self.anchor = None;
        self.operator = None;
        self.reset_menu();
    }
}

fn sweep(len: usize, seconds: f64) -> impl Fn(usize) -> f64 {
    let span = len as f64 + 8.;
    let center = (seconds / (span / 9.).max(3.)).fract() * span - 4.;
    move |i| 0.9 * (1. - (i as f64 - center).abs() / 5.).max(0.).powf(1.2)
}
fn shimmer(ui: Ui, text: &str, elapsed: Duration) -> String {
    let lit = sweep(text.graphemes(true).count(), elapsed.as_secs_f64());
    text.graphemes(true)
        .enumerate()
        .map(|(i, g)| ui.glint(g, lit(i)))
        .collect()
}
struct View {
    slam: Option<meter::Slam>,
    bar_origin: Option<(usize, usize)>,
    background: appearance::Background,
    status: serde_json::Value,
    custom_status: String,
    image_limit: usize,
    picker: Option<picker::Picker>,
    project: crate::project::Project,
    screen: Screen,
    ui: Ui,
    editor: Editor,
    footer: Footer,
    goal: Option<goal::Progress>,
    sessions: Option<Vec<crate::session::Info>>,
    rename_id: Option<String>,
    waiting: Option<oneshot::Sender<io::Result<Option<Draft>>>>,
    cancel: Option<oneshot::Sender<()>>,
    question: Option<(String, oneshot::Sender<bool>)>,
    answer: String,
    queue: Vec<Queued>,
    steering: usize,
    local: bool,
    info: Option<crate::session::Info>,
    connection: Option<crate::ui::Status>,
    server: String,
    changed_theme: Option<Ui>,
    side: Option<tokio::sync::mpsc::Sender<String>>,
    side_stop: Option<oneshot::Sender<()>>,
    thinking: &'static str,
    summary: String,
    title: String,
    summaries: Vec<String>,
    partial: String,
    stopped: String,
    login_hint: Option<String>,
    login_url: Option<String>,
    phase: &'static str,
    phase_time: Instant,
    started: Instant,
    chars: usize,
    edit_message: bool,
    flash: Option<(String, Instant)>,
    repeat: Option<(Key, Instant)>,
    quit: bool,
    parked: Option<Editor>,
}

impl View {
    fn new(ui: Ui, label: &str) -> Result<Self> {
        let (vim, mouse, all) = crate::config::preferences()?;
        let mut screen = Screen::open(ui)?;
        if !mouse {
            screen.mouse(false)?;
        }
        Ok(Self {
            slam: None,
            bar_origin: None,
            background: Default::default(),
            status: serde_json::json!({}),
            custom_status: String::new(),
            image_limit: crate::config::image_limit(None)?,
            picker: None,
            project: Default::default(),
            screen,
            ui,
            editor: {
                let history = crate::session::input_history(all).unwrap_or_default();
                Editor {
                    vim,
                    index: history.len(),
                    history,
                    ..Default::default()
                }
            },
            footer: Footer::idle(label),
            goal: None,
            sessions: None,
            rename_id: None,
            waiting: None,
            cancel: None,
            question: None,
            answer: String::new(),
            queue: Vec::new(),
            steering: 0,
            local: false,
            info: None,
            connection: None,
            server: String::new(),
            changed_theme: None,
            side: None,
            side_stop: None,
            thinking: "titles",
            summary: String::new(),
            title: String::new(),
            summaries: vec![],
            partial: String::new(),
            stopped: String::new(),
            login_hint: None,
            login_url: None,
            phase: "",
            phase_time: Instant::now(),
            started: Instant::now(),
            chars: 0,
            edit_message: false,
            flash: None,
            repeat: None,
            quit: false,
            parked: None,
        })
    }
    fn save_thinking(&mut self, arg: &str) -> Result<&'static str> {
        let mode = if arg == "title" { "titles" } else { arg };
        ensure!(
            matches!(mode, "titles" | "full" | "off"),
            "usage: /thinking titles|full|off"
        );
        crate::config::save_preference("show_thinking", mode.into())?;
        self.set_thinking(mode)
    }
    fn set_thinking(&mut self, arg: &str) -> Result<&'static str> {
        self.thinking = match arg {
            "titles" | "title" => "titles",
            "full" => "full",
            "off" => "off",
            _ => anyhow::bail!("usage: /thinking titles|full|off"),
        };
        if self.thinking != "full" && !self.screen.summary_preview.is_empty() {
            self.screen.summary_preview.clear();
            self.screen.dirty = true;
        }
        if self.thinking == "off" {
            self.title.clear();
            self.summary.clear();
            self.summaries.clear();
        }
        Ok(self.thinking)
    }
    fn needs_tick(&self) -> bool {
        self.cancel.is_some() || self.slam.is_some() || self.flash.is_some() || self.screen.dirty
    }
    fn flash(&mut self, text: &str) {
        self.flash = Some((text.into(), Instant::now()));
    }
    fn choices(&mut self) -> Vec<(String, String)> {
        let draft = &self.editor.draft.text;
        if self.rename_id.is_some() {
            return vec![];
        }
        if let Some(rows) = &self.sessions {
            let number = draft
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=rows.len()).contains(n));
            let query = draft.to_lowercase();
            rows.iter()
                .enumerate()
                .filter(|(i, s)| match number {
                    Some(n) => *i + 1 == n,
                    None => {
                        s.label().to_lowercase().contains(&query)
                            || s.picker_label(i + 1, usize::MAX)
                                .to_lowercase()
                                .contains(&query)
                            || s.cwd.as_ref().is_some_and(|p| {
                                p.to_string_lossy().to_lowercase().contains(&query)
                            })
                    }
                })
                .map(|(i, s)| (s.id.clone(), s.picker_label(i + 1, size().0)))
                .collect()
        } else if self.editor.hidden {
            Vec::new()
        } else if let Some(choices) = self.editor.remote_choices() {
            choices
        } else if let Some(q) = self.editor.token().1.strip_prefix('@') {
            let q = q.replace("\\ ", " ");
            self.editor.files.matches(&q)
        } else if self.editor.token().1.starts_with('/')
            && !draft.starts_with("//")
            && !draft.starts_with('!')
            && crate::project::in_prose(&draft[..self.editor.draft.pos])
        {
            let (at, q) = self.editor.token();
            let q = q.to_ascii_lowercase();
            let q = q.as_str();
            let used = crate::project::inline_names(&draft[..at]);
            let mut items = vec![];
            for (name, desc) in COMMANDS.iter().copied().filter(|_| at == 0).chain(
                self.project
                    .commands
                    .iter()
                    .filter(|(_, c)| at == 0 || c.skill)
                    .map(|(n, c)| (n.as_str(), c.about.as_str())),
            ) {
                if q == "/" && matches!(name, "/exit" | "/clear" | "/branch") {
                    continue;
                }
                if at > 0 && used.iter().any(|w| w == name) {
                    continue;
                }
                if name.starts_with(q) || q.len() > 1 && name[1..].contains(&q[1..]) {
                    items.push((name.to_owned(), desc.to_owned()));
                }
            }
            items.sort_by_key(|(name, _)| (name != q, !name.starts_with(q)));
            items
        } else {
            Vec::new()
        }
    }
    fn finish(&mut self, line: io::Result<Option<Draft>>) {
        if let Some(tx) = self.waiting.take() {
            let _ = tx.send(line);
        }
        self.editor.draft = Draft::default();
        self.editor.anchor = None;
        self.editor.undo.clear();
        self.editor.redo.clear();
        self.editor.reset_menu();
        self.editor.reset_vi_prefix();
        self.sessions = None;
        self.rename_id = None;
    }
    fn repeated(&mut self, key: Key, ms: u128) -> bool {
        if self
            .repeat
            .take()
            .is_some_and(|(k, t)| k == key && t.elapsed().as_millis() < ms)
        {
            true
        } else {
            self.repeat = Some((key, Instant::now()));
            false
        }
    }
    fn interrupt(&mut self) {
        if let Some(tx) = self.cancel.take() {
            let _ = tx.send(());
        }
    }
    fn local_busy(&self) -> bool {
        self.local && self.cancel.is_some()
    }
    fn submit(&mut self) {
        if self.sessions.is_none() && !self.local_busy() {
            if self.editor.draft.text.contains('/')
                && let Err(e) = self.project.refresh()
            {
                self.flash(&single(&format!("{e:#}")));
                return;
            }
            let mut draft = self.editor.draft.clone();
            if let Err(e) = draft.prepare_images(&self.project, self.image_limit) {
                self.flash(&single(&format!("{e:#}")));
                return;
            }
            self.editor.draft = draft;
        }
        if self.editor.draft.images().count()
            + self
                .queue
                .iter()
                .map(|d| d.draft.images().count())
                .sum::<usize>()
            > 8
        {
            self.flash("8 images per message");
            return;
        }
        if self.cancel.is_some() {
            if self.local {
                if let Some(goal) = &self.goal {
                    if self.editor.draft.images().next().is_some() {
                        self.flash("Goal guidance accepts text only");
                    } else {
                        match goal.submit(&self.editor.draft.expanded()) {
                            Ok(()) => {
                                self.editor.take();
                                self.flash("Goal control queued");
                            }
                            Err(e) => self.flash(&single(&e.to_string())),
                        }
                    }
                } else {
                    self.flash("Local command running · Esc to cancel");
                }
                return;
            }
            let task = self.editor.draft.text.trim_end();
            let name = task.split_whitespace().next().unwrap_or_default();
            if matches!(task, "/quit" | "/exit") {
                self.quit = true;
                self.interrupt();
                return;
            }
            if task.starts_with('!')
                || task.starts_with('/')
                    && matches!(
                        name,
                        "/thinking"
                            | "/theme"
                            | "/mouse"
                            | "/vim"
                            | "/copy"
                            | "/skills"
                            | "/help"
                            | "/usage"
                            | "/status"
                    )
            {
                if self.side_stop.is_some()
                    || self.side.as_ref().is_none_or(|tx| {
                        tx.try_send(self.editor.draft.expanded().trim_end().into())
                            .is_err()
                    })
                {
                    self.flash("Local command busy · try again");
                } else {
                    self.editor.take();
                }
                return;
            }
            if !task.is_empty() {
                match self.project.message(&mut self.editor.draft) {
                    Ok(Some(message)) => self.queue.push(Queued {
                        custom: self.project.custom_command(&self.editor.draft),
                        draft: self.editor.take(),
                        message,
                    }),
                    Ok(None) => self.flash("Run this command after the turn · Esc stops the model"),
                    Err(err) => self.flash(&single(&err.to_string())),
                }
            }
        } else {
            let line = if self.sessions.is_some() {
                std::mem::take(&mut self.editor.draft)
            } else {
                self.editor.take()
            };
            self.finish(Ok(Some(line)));
        }
        self.screen.bottom();
    }
    fn event(&mut self, event: Event) {
        if matches!(
            event,
            Event::Mouse(_) | Event::Resize(_, _) | Event::Paste(_)
        ) {
            self.slam = None;
            self.screen.hold(false);
        }

        let page = size().1.saturating_sub(8).max(1);
        let consecutive_kill = std::mem::take(&mut self.editor.killing);
        let last_yank = self.editor.yank.take();
        if self.picker.is_some()
            && self.question.is_none()
            && matches!(event, Event::Paste(_) | Event::Key(_))
        {
            if let Event::Key(k) = event
                && (k.kind == KeyEventKind::Release || self.background.consume(k, self.ui))
            {
                return;
            }
            if let Some(answer) = self.picker.as_mut().and_then(|p| p.event(&event))
                && let Some(p) = self.picker.take()
            {
                if let Some(tx) = p.tx {
                    let _ = tx.send(answer);
                } else if let Some(text) = answer {
                    let e = &mut self.editor;
                    e.save();
                    if !e.draft.text.is_empty() && e.draft.text != text {
                        e.replaced = Some(std::mem::take(&mut e.draft));
                    }
                    e.draft.set(&text);
                    e.anchor = None;
                    e.reset_menu();
                    e.hidden = true;
                }
            }
            return;
        }
        let Event::Key(key) = event else {
            match event {
                Event::Paste(s) if self.question.is_none() => {
                    let pasted =
                        clean(&s.replace("\r\n", "\n").replace('\r', "\n")).replace('\t', "    ");
                    if let Some(query) = &mut self.screen.find {
                        query.push_str(&single(&pasted));
                        self.screen.query_changed();
                    } else {
                        self.editor.save();
                        let mut copy = self.editor.draft.clone();
                        if let Some(range) = self.editor.range() {
                            copy.replace(range.start, range.end, "");
                        }
                        if let Err(err) = copy.paste(pasted, self.image_limit) {
                            self.flash(&single(&format!("{err:#}")));
                        } else {
                            self.editor.anchor = None;
                            self.editor.draft = copy;
                        }
                    }
                    self.editor.reset_menu();
                }
                Event::FocusGained => {
                    let _ = self.background.poll(self.ui, true);
                }
                Event::Mouse(m) => match m.kind {
                    event::MouseEventKind::ScrollUp => self.screen.wheel(m.row, 3),
                    event::MouseEventKind::ScrollDown => self.screen.wheel(m.row, -3),
                    _ if self.screen.mouse && self.question.is_none() => {
                        if let Some(text) = self.screen.select(m)
                            && !text.is_empty()
                        {
                            match copy(text) {
                                Ok(()) => self.flash("Copied"),
                                Err(err) => self.flash(&single(&err.to_string())),
                            }
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
            return;
        };
        if self.background.consume(key, self.ui) {
            return;
        }
        self.slam = None;
        if key.kind == KeyEventKind::Release {
            return;
        }
        let ctrl = key.modifiers.contains(Mod::CONTROL);
        if !matches!(key.code, Key::Up | Key::Down | Key::Char('j' | 'k')) {
            self.editor.column = None;
        }
        if self.repeat.is_some_and(|(c, _)| c != key.code) {
            self.repeat = None;
        }
        let mut key = key;
        if ctrl && matches!(key.code, Key::Char('p' | 'n')) && self.question.is_none() {
            key.code = if key.code == Key::Char('p') {
                Key::Up
            } else {
                Key::Down
            };
            key.modifiers = Mod::NONE;
        }
        let busy = self.cancel.is_some();
        if self.question.is_none()
            && self.sessions.is_none()
            && key.code == Key::Char('/')
            && !ctrl
            && let Err(err) = self.project.refresh()
        {
            self.flash(&single(&err.to_string()));
        }
        if key.modifiers.contains(Mod::ALT) && matches!(key.code, Key::Char('p' | 'P')) && busy {
            self.flash("Alt+P switches the model after this turn");
            return;
        }
        if ctrl
            && key.code == Key::Char('y')
            && let Some(link) = &self.login_url
        {
            let copied = copy(link.clone()).is_ok();
            self.flash(if copied {
                "Sign-in link copied"
            } else {
                "Copy failed · open the link above"
            });
            return;
        }
        if ctrl && key.code == Key::Char('l') {
            self.screen.redraw();
            return;
        }
        #[cfg(unix)]
        if ctrl && key.code == Key::Char('z') && self.question.is_none() {
            if self.background.pause().is_ok() && self.screen.leave().is_ok() {
                let _ = nix::sys::signal::raise(nix::sys::signal::Signal::SIGTSTP);
                let _ = self.screen.enter();
            }
            return;
        }
        if let Some(query) = &mut self.screen.find {
            match key.code {
                Key::Esc => self.screen.find_text(None),
                Key::Tab => self.screen.toggle_find_scope(),
                Key::Char('c') if ctrl => self.screen.find_text(None),
                Key::Char('f') if ctrl => {
                    self.screen.find_step(true);
                }
                Key::Char('n') if self.screen.navigating => self.screen.find_step(true),
                Key::Char('N') if self.screen.navigating => self.screen.find_step(false),
                Key::Backspace => {
                    if let Some((start, _)) = query.grapheme_indices(true).next_back() {
                        query.truncate(start);
                    }
                    self.screen.query_changed();
                }
                Key::Char(c) if !ctrl && !c.is_control() => {
                    query.push(c);
                    self.screen.query_changed();
                }
                Key::Enter | Key::Up => self.screen.find_step(true),
                Key::Down => self.screen.find_step(false),
                _ => {}
            }
            return;
        }
        match key.code {
            Key::Char('f') if ctrl && self.question.is_none() && self.sessions.is_none() => {
                self.screen.find_text(Some(String::new()));
                return;
            }
            Key::Up | Key::Down
                if key.modifiers.intersects(Mod::ALT | Mod::CONTROL) && self.question.is_none() =>
            {
                self.screen.navigate(key.code == Key::Up);
                return;
            }
            Key::PageUp | Key::PageDown if self.editor.help => {
                key.code = if key.code == Key::PageUp {
                    Key::Up
                } else {
                    Key::Down
                };
                self.regular(key, busy, ctrl);
                return;
            }
            Key::PageUp => {
                self.screen.scroll(page as i32);
                return;
            }
            Key::PageDown => {
                self.screen.scroll(-(page as i32));
                return;
            }
            Key::End if self.screen.scrolled() => {
                self.screen.bottom();
                return;
            }
            Key::Char('o') if ctrl && self.question.is_none() => {
                self.screen.toggle_preview(None);
                return;
            }
            Key::Char('o' | 'O') if key.modifiers.contains(Mod::ALT) && self.question.is_none() => {
                self.screen.toggle_all_output();
                self.flash(if self.screen.expanded {
                    "All tool output expanded · Alt+O to fold"
                } else {
                    "Tool calls folded · Alt+O to expand all"
                });
                return;
            }
            _ => {}
        }
        if self.question.is_some() {
            // A separate, initially empty confirmation. Never reuse a queued message or paste.
            let permit = match key.code {
                Key::Esc => false,
                Key::Char('c' | 'd') if ctrl => false,
                Key::Enter => matches!(self.answer.as_str(), "y" | "Y" | "yes"),
                Key::Backspace => {
                    self.answer.pop();
                    return;
                }
                Key::Char(c) if !ctrl && !c.is_control() => {
                    self.answer.push(c);
                    return;
                }
                _ => return,
            };
            if let Some((_, tx)) = self.question.take() {
                let _ = tx.send(permit);
            }
            return;
        }
        if (key.code == Key::Esc
            || ctrl && key.code == Key::Char('c') && self.editor.draft.text.is_empty())
            && let Some(tx) = self.side_stop.take()
        {
            let _ = tx.send(());
            return;
        }
        let alt = key.modifiers.contains(Mod::ALT);
        let chord = std::mem::take(&mut self.editor.chord);
        if self.sessions.is_none() {
            if alt && matches!(key.code, Key::Char('p' | 'P')) && !busy && self.parked.is_none() {
                self.parked = Some(std::mem::take(&mut self.editor));
                self.editor.draft.set("/model");
                self.submit();
                return;
            }
            if ctrl && key.code == Key::Char('x') && self.editor.anchor.is_none() {
                self.editor.chord = true;
                return;
            }
            if ctrl && (key.code == Key::Char('g') || chord && key.code == Key::Char('e')) {
                self.edit_message = true;
                return;
            }
            if ctrl && key.code == Key::Char('v') {
                self.editor.anchor = None;
                self.editor.save();
                if let Err(err) = self.editor.draft.clipboard(self.image_limit) {
                    self.flash(&single(&format!("Clipboard: {err}")));
                }
                return;
            }
            let e = &mut self.editor;
            if e.vim
                && key.code == Key::Esc
                && (!e.normal
                    || e.anchor.is_some()
                    || e.operator.is_some()
                    || e.prefix.is_some()
                    || e.register_key.is_some()
                    || e.count > 0)
            {
                if !e.normal && e.draft.pos > e.draft.line().0 {
                    e.draft.pos = e.draft.left();
                }
                e.normal = true;
                e.anchor = None;
                e.operator = None;
                e.reset_vi_prefix();
                e.hidden = true;
                return;
            }
            if e.normal && !ctrl && key.code != Key::Esc {
                if key.code == Key::Enter {
                    self.submit();
                } else {
                    e.normal_key(key.code);
                }
                return;
            }
            if key.modifiers.contains(Mod::SHIFT)
                && matches!(
                    key.code,
                    Key::Left | Key::Right | Key::Home | Key::End | Key::Up | Key::Down
                )
            {
                e.anchor.get_or_insert((e.draft.pos, false));
                match key.code {
                    Key::Left => e.draft.pos = e.draft.left(),
                    Key::Right => e.draft.pos = e.draft.right(),
                    Key::Home => e.draft.pos = e.draft.line().0,
                    Key::End => e.draft.pos = e.draft.line().1,
                    _ => {
                        e.vertical(key.code == Key::Down);
                    }
                }
                return;
            }
            if let Some(r) = e.range() {
                if ctrl && matches!(key.code, Key::Char('x' | 'c')) {
                    e.cut(r, if key.code == Key::Char('x') { 'd' } else { 'y' }, false);
                    return;
                }
                if !ctrl && matches!(key.code, Key::Char(_) | Key::Delete | Key::Backspace) {
                    e.cut(r, 'd', false);
                    if let Key::Char(c) = key.code {
                        e.draft.insert(&c.to_string());
                    }
                    return;
                }
                e.anchor = None;
            }
            if (ctrl && matches!(key.code, Key::Char('_' | '/' | '7')))
                || (ctrl && e.normal && key.code == Key::Char('r'))
                || (alt && key.code == Key::Char('_'))
            {
                e.restore(alt || e.normal && key.code == Key::Char('r'));
                return;
            }
            if alt && key.code == Key::Char('y') {
                if let Some((start, index)) = last_yank
                    && !e.kills.is_empty()
                    && start <= e.draft.pos
                {
                    let next = (index + 1) % e.kills.len();
                    e.draft.replace(start, e.draft.pos, "");
                    e.draft.splice(&e.kills[next]);
                    e.yank = Some((start, next));
                }
                return;
            }
            if alt && let Key::Char(c @ ('u' | 'l' | 'c')) = key.code {
                e.change_word(c);
                return;
            }
            if ctrl && key.code == Key::Char('y') {
                if e.redo.is_empty() {
                    let start = e.draft.pos;
                    if e.kills.front().is_some_and(|d| d.text == e.register.text) && !e.normal {
                        e.yank = Some((start, 0));
                    }
                    e.paste_register(false);
                } else {
                    e.restore(true);
                }
                return;
            }
            if ctrl && key.code == Key::Char('k') {
                let d = &e.draft;
                let end = d.line().1;
                e.kill(
                    d.pos..if end == d.pos { d.right() } else { end },
                    consecutive_kill,
                    false,
                );
                return;
            }
            if ctrl && key.code == Key::Char('t') {
                e.transpose();
                return;
            }
            if ctrl || alt {
                let forward = match key.code {
                    Key::Right | Key::Delete => true,
                    Key::Left | Key::Backspace | Key::Char('w') => false,
                    Key::Char('b') if alt => false,
                    Key::Char('f' | 'd') if alt => true,
                    _ => {
                        return self.regular(key, busy, ctrl);
                    }
                };
                let delete = matches!(
                    key.code,
                    Key::Backspace | Key::Delete | Key::Char('d' | 'w')
                );

                let prev = e.draft.pos;
                e.draft.word(forward);
                let at = e.draft.pos;
                if delete {
                    e.draft.pos = prev;
                    e.kill(prev.min(at)..prev.max(at), consecutive_kill, !forward);
                }
                e.reset_menu();
                return;
            }
        }
        self.regular(key, busy, ctrl);
    }
    fn clear_draft(&mut self) {
        let e = &mut self.editor;
        e.replaced = Some(std::mem::take(&mut e.draft));
        e.anchor = None;
        e.reset_menu();
        self.flash("Cleared · ↑ brings it back");
    }
    fn regular(&mut self, key: event::KeyEvent, busy: bool, ctrl: bool) {
        let choices = self.choices();
        let menu = !choices.is_empty();
        if self.sessions.is_some() {
            if let Some(id) = &self.rename_id {
                if key.code == Key::Enter {
                    let title = self.editor.draft.text.trim();
                    if !title.is_empty() {
                        self.finish(Ok(Some(format!("rename {id} {title}").into())));
                    }
                    return;
                }
                if key.code == Key::Esc {
                    self.rename_id = None;
                    self.editor.draft.set("");
                    return;
                }
            } else if ctrl {
                if key.code == Key::Char('a') {
                    self.finish(Ok(Some("toggle-all".to_string().into())));
                    return;
                }
                if let Some((id, _)) = choices.get(self.editor.selected) {
                    if key.code == Key::Char('d') {
                        self.finish(Ok(Some(format!("trash {id}").into())));
                        return;
                    }
                    if key.code == Key::Char('r') {
                        self.rename_id = Some(id.clone());
                        if let Some(s) = self.sessions.iter().flatten().find(|s| s.id == *id) {
                            self.editor.draft.set(&single(&s.title));
                        }
                        return;
                    }
                }
                if key.code == Key::Char('d') {
                    return;
                }
            }
        }
        let e = &mut self.editor;
        if matches!(
            key.code,
            Key::Backspace | Key::Delete | Key::Tab | Key::Enter | Key::Char(_)
        ) {
            e.save();
        }
        if e.help && matches!(key.code, Key::Up | Key::Down) {
            e.help_page = if key.code == Key::Up {
                e.help_page.saturating_sub(1)
            } else {
                (e.help_page + 1).min(e.help_pages.saturating_sub(1))
            };
            return;
        }
        if (key.code == Key::Esc || ctrl && key.code == Key::Char('c'))
            && self.parked.is_some()
            && !busy
        {
            if let Some(parked) = self.parked.take() {
                self.editor = parked;
            }
            return;
        }
        if key.code == Key::Esc && e.help {
            e.reset_menu();
            return;
        }
        match key.code {
            Key::Char('c') if ctrl && !e.draft.text.is_empty() => {
                self.clear_draft();
                return;
            }
            Key::Char('c') if ctrl && busy => {
                self.interrupt();
                return;
            }
            Key::Char('c') if ctrl => {
                if !self.repeated(key.code, 1500) {
                    self.flash("Press Ctrl-C again to quit");
                    return;
                }
                self.finish(Err(io::ErrorKind::Interrupted.into()));
                return;
            }
            Key::Esc if self.sessions.is_some() => {
                self.finish(Ok(None));
                return;
            }
            Key::Esc if menu => {
                e.hidden = true;
                return;
            }
            Key::Esc if busy => {
                self.interrupt();
                return;
            }
            Key::Char('d') if ctrl && e.draft.text.is_empty() => {
                if busy {
                    if self.repeated(key.code, 3000) {
                        self.quit = true;
                        self.interrupt();
                    } else {
                        self.flash(
                            "Ctrl+D again stops the turn and quits · Esc stops only this turn",
                        );
                    }
                } else {
                    self.finish(Ok(None));
                }
                return;
            }
            Key::Up if busy && e.draft.text.is_empty() && self.queue.len() > self.steering => {
                if let Some(s) = self.queue.pop() {
                    e.draft = s.draft;
                }
            }
            Key::Up | Key::Down if menu => {
                let n = choices.len();
                e.selected = if key.code == Key::Up {
                    e.selected.saturating_sub(1)
                } else {
                    (e.selected + 1).min(n - 1)
                };
                return;
            }
            Key::Char('r') if ctrl && self.sessions.is_none() => {
                self.picker = Some(picker::Picker::history(&e.history));
                return;
            }
            Key::Enter if self.sessions.is_some() => {
                if let Some((id, _)) = choices.get(e.selected) {
                    self.finish(Ok(Some(id.clone().into())));
                }
                return;
            }
            Key::Tab | Key::Enter
                if menu
                    && self.sessions.is_none()
                    && (key.code == Key::Tab
                        || e.token().1.starts_with('@')
                        || e.token().0 > 0
                        || e.draft.pos < e.draft.text.len()) =>
            {
                if let Some((value, _)) = choices.get(e.selected) {
                    e.complete(value);
                }
            }
            Key::Char('?') if e.draft.text.is_empty() && self.sessions.is_none() => {
                e.help = !e.help;
                e.help_page = 0;
                return;
            }
            Key::Enter
                if key
                    .modifiers
                    .intersects(Mod::ALT | Mod::SHIFT | Mod::CONTROL) =>
            {
                e.draft.insert("\n")
            }
            Key::Enter if e.draft.text[..e.draft.pos].ends_with('\\') => {
                e.draft.replace(e.draft.pos - 1, e.draft.pos, "\n");
            }
            Key::Enter => {
                if let Some((cmd, _)) = choices.get(e.selected) {
                    if *cmd != e.draft.text {
                        e.draft.set(cmd);
                    }
                    if cmd == "/rename" {
                        e.draft.insert(" ");
                        return;
                    }
                }
                self.submit();
                return;
            }
            Key::Esc if !e.draft.text.is_empty() => {
                if self.repeated(key.code, 1000) {
                    self.editor.save();
                    self.clear_draft();
                } else {
                    self.flash("Esc again to clear the input");
                }
                return;
            }
            Key::Up | Key::Down if self.sessions.is_none() => {
                if key.code == Key::Up
                    && let Some(old) = e.replaced.take()
                {
                    e.draft = old;
                    e.hidden = true;
                    return;
                }
                if e.vertical(key.code == Key::Down) {
                    e.hidden = true;
                    return;
                }
                if e.index == e.history.len() {
                    e.scratch.clone_from(&e.draft);
                }
                e.index = if key.code == Key::Up {
                    e.index.saturating_sub(1)
                } else {
                    (e.index + 1).min(e.history.len())
                };
                e.draft = e
                    .history
                    .get(e.index)
                    .cloned()
                    .map(Draft::from)
                    .unwrap_or_else(|| e.scratch.clone());
                e.hidden = true;
                return;
            }
            Key::Left => e.draft.pos = e.draft.left(),
            Key::Right => e.draft.pos = e.draft.right(),
            Key::Home => e.draft.pos = 0,
            Key::End => e.draft.pos = e.draft.text.len(),
            Key::Char('a') if ctrl => e.draft.pos = e.draft.line().0,
            Key::Char('e') if ctrl => e.draft.pos = e.draft.line().1,
            Key::Char('u') if ctrl => {
                e.register = e.draft.clone();
                e.linewise = false;
                e.draft.set("");
            }
            Key::Char('b') if ctrl => e.draft.pos = e.draft.left(),
            Key::Char('j') if ctrl => e.draft.insert("\n"),
            Key::Backspace => {
                let left = e.draft.left();
                e.draft.replace(left, e.draft.pos, "");
            }
            Key::Delete => {
                e.draft.replace(e.draft.pos, e.draft.right(), "");
            }
            Key::Char('d') if ctrl => {
                e.draft.replace(e.draft.pos, e.draft.right(), "");
            }
            Key::Char(c) if !ctrl && !c.is_control() => e.draft.insert(&c.to_string()),
            _ => return,
        }
        e.reset_menu();
    }

    fn draw(&mut self) -> io::Result<()> {
        if self.screen.suspended {
            return Ok(());
        }
        self.screen.theme(self.ui);
        self.screen.live_tool.hit = 0..0;
        self.screen.side_output.hit = 0..0;
        if self.question.is_some()
            || self.picker.is_some()
            || self.screen.find.is_some()
            || self.slam.as_ref().is_some_and(|s| s.done())
        {
            self.slam = None;
        }
        let (w, height) = size();
        let width = w.max(5);
        let ui = self.ui;
        let busy = self.cancel.is_some() || self.phase == "Stopping";
        if width < 26 || height < 10 || self.side_stop.is_some() || self.login_hint.is_some() {
            self.slam = None;
        }
        let showing = self.slam.is_some();
        self.screen.hold(showing);
        let rule = ui.paint(
            if self.editor.draft.text.starts_with('!') && self.question.is_none() {
                Shell
            } else {
                Rule
            },
            &"─".repeat(width),
        );
        if let Some((question, _)) = &self.question {
            let reply = fit(&format!(" › {}", self.answer), width - 1);
            let x = reply.width();
            let mut lines = vec![rule.clone()];
            for line in question.lines().flat_map(|s| screen::wrap(s, width)) {
                lines.push(ui.paint(Warn, &line));
            }
            let y = lines.len();
            lines.push(reply);
            lines.push(rule);
            return self.screen.draw(lines, y, x, width, height, None);
        }
        if let Some(p) = &self.picker {
            return p.draw(ui, &mut self.screen, width, height);
        }
        if let Some(query) = &self.screen.find {
            let prefix = if self.screen.user_only {
                " ⌕ Your messages: "
            } else {
                " ⌕ Search: "
            };
            let (search, x) = field(prefix, query, "", width);
            let mut rows = vec![rule.clone(), search, rule];
            if let Some(goal) = &self.goal {
                rows.push(goal.bar(ui, width));
            }
            rows.push(self.screen.search_footer(&self.footer, width));
            return self
                .screen
                .draw(rows, 1, x, width, height, Some(&self.footer));
        }
        let mut lines = Vec::new();
        if busy && height >= 6 && !showing {
            if height > 10 {
                lines.push(ui.paint(Rule, " ┆"));
            }
            let elapsed = self.started.elapsed();
            let pulse = if self.phase == "Writing" {
                ui.paint(Accent, "●")
            } else {
                let angle = elapsed.as_secs_f64() * std::f64::consts::TAU / 2.6;
                ui.tint("●", 0.675 + 0.325 * angle.sin())
            };
            let tool = self.screen.running_tool();
            let wait;
            let label = if matches!(self.phase, "Thinking" | "Retrying") && !self.title.is_empty() {
                &self.title
            } else if self.phase == "Thinking" && self.phase_time.elapsed().as_secs() >= 5 {
                wait = format!("Waiting for {}", self.server);
                &wait
            } else {
                self.phase
            };
            let mut tail =
                if elapsed.as_secs() == 0 && (tool.is_some() || self.phase == "Running Bash") {
                    String::new()
                } else {
                    format!("  {}", crate::ui::duration(elapsed))
                };
            let mut available = width.saturating_sub(4 + label.width() + tail.width());
            let mut extra = |s: &str| {
                if s.width() <= available {
                    tail.push_str(s);
                    available -= s.width();
                }
            };
            if self.chars > 0 {
                extra(&format!(" · ↓ ~{} tokens", self.chars.div_ceil(4)));
            }
            if self.phase != "Stopping" && self.goal.is_none() {
                extra(if self.side_stop.is_some() {
                    " · Esc stops local shell"
                } else {
                    " · esc to interrupt"
                });
            }
            let name = fit(label, width.saturating_sub(3 + tail.width()).max(1));
            let light = if self.phase == "Retrying"
                && let Some((title, details)) = name.split_once(" · ")
            {
                shimmer(ui, title, self.phase_time.elapsed())
                    + &ui.paint(Dim, &format!(" · {details}"))
            } else {
                let doing = fit(
                    &format!("{name}…"),
                    width.saturating_sub(3 + tail.width()).max(1),
                );
                if matches!(self.phase, "Thinking" | "Stopping") && tool.is_none() {
                    shimmer(ui, &doing, self.phase_time.elapsed())
                } else {
                    ui.paint(Dim, &doing)
                }
            };
            lines.push(format!(
                " {pulse} {light}{}",
                ui.paint(
                    Dim,
                    &fit(&tail, width.saturating_sub(3 + clean(&light).width()))
                )
            ));
            let side = self.side_stop.is_some();
            let limit = (height / 6).clamp(2, 8);
            if (tool.is_some() || self.phase == "Running Bash")
                && self.phase != "Stopping"
                && height > 8
                && !self.screen.live_expanded()
            {
                let elapsed = self.phase_time.elapsed();
                let clock = if elapsed.as_secs() == 0 {
                    String::new()
                } else {
                    tools::clock(&crate::ui::duration(elapsed))
                };
                let command = tool.map_or(&self.screen.live_tool.command, |t| &t.command);
                let label =
                    tools::command_preview(command, width.saturating_sub(6 + clock.width()));
                let prompt = tool.map_or_else(|| ui.paint(Shell, "$ "), |t| t.prompt(ui));
                let header = ui.paint(Rule, " │  ")
                    + &prompt
                    + &ui.paint(Dim, &label)
                    + &ui.paint(Dim, &clock);
                let budget = height.saturating_sub(lines.len() + 6 + if side { 3 } else { 0 });
                self.screen
                    .live_tool
                    .render(ui, width, limit.min(budget), &mut lines, header);
            }
            if side {
                let label = tools::command_preview(
                    &self.screen.side_output.command,
                    width.saturating_sub(12),
                );
                let header =
                    ui.paint(Rule, " │  ") + &ui.paint(Shell, "local $ ") + &ui.paint(Dim, &label);
                let budget = height.saturating_sub(lines.len() + 6);
                self.screen
                    .side_output
                    .render(ui, width, limit.min(budget), &mut lines, header);
            }
            if let Some(hint) = &self.login_hint {
                lines.extend(hint.lines().flat_map(|s| screen::wrap(s, width)));
            }
            let limit = height.saturating_sub(lines.len() + 8) / 2;
            let skip = self.queue.len().saturating_sub(limit);
            for (i, msg) in self.queue.iter().enumerate().skip(skip) {
                let suffix = if i < self.steering {
                    " · steering"
                } else if i + 1 == self.queue.len() {
                    " · next step · ↑ take back"
                } else {
                    " · next step"
                };
                let entry = fit(
                    &single(msg.display()),
                    width.saturating_sub(suffix.width() + 4).max(6),
                );
                lines.push(ui.paint(Accent, &fit(&format!(" ↳ {entry}{suffix}"), width)));
            }
        }
        if busy && height > 10 && !showing && self.goal.is_none() {
            lines.push(String::new());
        }
        if let Some(slam) = &self.slam {
            let origin = self.bar_origin.unwrap_or((width.saturating_sub(18), 12));
            lines.extend(slam.stage(ui, width, self.footer.bar, origin, slam.frame()));
        }
        if let Some(label) = self.editor.draft.attachment_hint()
            && height > lines.len() + 7
        {
            lines.push(ui.paint(Dim, &fit(&format!("   {label}"), width)));
        }
        let choices = self.choices();
        let e = &self.editor;
        let body_width = width - PROMPT_GUIDE.width();
        let (rows, row, col) = e.draft.rows(body_width);
        let n = rows
            .len()
            .min(height.saturating_sub(lines.len() + 5).clamp(1, 12));
        let first = (row + 1).saturating_sub(n);
        lines.push(rule.clone());
        let y = lines.len() + row - first;
        let x = col + PROMPT_GUIDE.width();
        {
            let mut offset = 0;
            let mut layout = rows.iter().map(|row| {
                let start = offset;
                offset += row.len();
                if e.draft.text[offset..].starts_with('\n') {
                    offset += 1;
                }
                (start, row)
            });
            for (i, (start, text)) in layout.by_ref().skip(first).take(n).enumerate() {
                let lead = if i + first == 0 {
                    if e.draft.text.starts_with('!') {
                        ui.paint(Shell, " $ ")
                    } else {
                        ui.paint(Accent, " › ")
                    }
                } else {
                    ui.paint(Rule, PROMPT_GUIDE)
                };
                let hint = if self.rename_id.is_some() {
                    "New session title"
                } else if self.sessions.is_some() {
                    "Session number or ID"
                } else if showing && !busy {
                    "Finishing display · type to skip animation"
                } else if let Some(goal) = &self.goal {
                    goal.hint(width - 4)
                } else if busy && self.local {
                    "Local command running · Esc to cancel"
                } else if busy {
                    "Write to the model; it reads this before its next step"
                } else {
                    "Ask novi anything · / commands · @ files"
                };
                let value = if e.draft.text.is_empty() {
                    ui.paint(Dim, &fit(hint, width - 4))
                } else {
                    if let Some(r) = e.range() {
                        let a = r.start.saturating_sub(start).min(text.len());
                        let b = r.end.saturating_sub(start).min(text.len());
                        format!("{}\x1b[7m{}\x1b[0m{}", &text[..a], &text[a..b], &text[b..])
                    } else {
                        text.clone()
                    }
                };
                let value = if value.contains('\t') {
                    value.replace('\t', input::tab(body_width))
                } else {
                    value
                };
                lines.push(format!("{lead}{value}"));
            }
        }
        lines.push(rule);
        if let Some(goal) = &self.goal {
            lines.push(goal.bar(ui, width));
        }
        let count = choices
            .len()
            .min(height.saturating_sub(lines.len() + 2).min(8));
        let from = e
            .selected
            .saturating_sub(count / 2)
            .min(choices.len() - count);
        let remote_args = self.sessions.is_none() && e.remote_argument().is_some();
        let slash = self.sessions.is_none() && (remote_args || e.token().1.starts_with('/'));
        let label_width = choices
            .iter()
            .map(|(name, _)| name.width())
            .max()
            .unwrap_or_default()
            .min(38)
            .min(width - 4);
        for (i, (name, detail)) in choices.iter().enumerate().skip(from).take(count) {
            let selected = i == e.selected;
            let prefix = if selected { " ❯ " } else { "   " };
            let label = if slash {
                fit(name, label_width)
            } else {
                fit(detail, width - 4)
            };
            let mut row = format!("{prefix}{label}");
            if selected {
                row = ui.paint(Accent, &row);
            }
            if slash && width >= label_width + 18 {
                row += &" ".repeat(label_width.saturating_sub(label.width()) + 2);
                let desc = fit(detail, width - label_width - 6);
                if selected {
                    row += &desc;
                } else {
                    row += &ui.paint(Dim, &desc);
                }
            }
            lines.push(row);
        }
        if count > 0 && choices.len() > count && height > lines.len() + 1 {
            lines.push(ui.paint(
                Dim,
                &fit(
                    &format!("   {} of {} · ↑↓ for more", e.selected + 1, choices.len()),
                    width,
                ),
            ));
        }
        if e.help {
            let slots = height.saturating_sub(lines.len() + 1).max(1);
            let shortcuts = appearance::shortcuts(ui, width, true);
            let pages = shortcuts.len().div_ceil(slots);
            let page = e.help_page.min(pages - 1);
            lines.extend(shortcuts.into_iter().skip(page * slots).take(slots));
            if pages > 1 {
                lines.push(ui.paint(
                    Dim,
                    &fit(
                        &format!(
                            "   Shortcuts  {}/{} · ↑↓ pages · Esc close",
                            page + 1,
                            pages
                        ),
                        width,
                    ),
                ));
            }
            self.editor.help_page = page;
            self.editor.help_pages = pages;
            return self.screen.draw(lines, y, x, width, height, None);
        }
        if self
            .flash
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed().as_secs() >= 3)
        {
            self.flash = None;
        }
        let hint = if let Some((s, _)) = self.flash.as_ref() {
            Some(s.as_str())
        } else if self.rename_id.is_some() {
            Some("New session title · Enter rename · Esc cancel")
        } else if self.sessions.is_some() {
            Some(if choices.is_empty() {
                "No matching sessions · Ctrl+A all · Esc cancel"
            } else {
                "Enter resume · Ctrl+R rename · Ctrl+D trash · Ctrl+A all · Esc cancel"
            })
        } else if e.draft.text.starts_with('!') {
            Some(if e.draft.text.starts_with("!!") {
                "!! shell · private · output stays in this terminal"
            } else {
                "! shell · the model sees the output · !! keeps it private"
            })
        } else if remote_args && count > 0 {
            Some("↑↓ choose · Tab or Enter fill · Esc dismiss")
        } else if !e.hidden
            && let Some(hint) = e.remote_hint()
        {
            Some(hint)
        } else if e.vim && count == 0 {
            Some(if e.anchor.is_some() {
                "VISUAL"
            } else if e.normal {
                "NORMAL"
            } else {
                "INSERT"
            })
        } else if count > 0 {
            Some("↑↓ choose · Tab fill · Enter run · Esc dismiss")
        } else {
            None
        };
        if height > lines.len() + 1
            && let Some(remote) = self.info.as_ref().and_then(|i| i.ssh())
        {
            lines.push(ui.paint(
                Accent,
                &fit(&format!("   {}", single(&remote.label())), width),
            ));
        }
        if count == 0 && height > lines.len() + 1 && !self.custom_status.is_empty() {
            let clipped = screen::wrap(&self.custom_status, width - 4)
                .into_iter()
                .next()
                .unwrap_or_default();
            lines.push(ui.paint(Dim, &format!("   {clipped}")));
        }
        if height > lines.len() {
            lines.push(if count > 0 || self.sessions.is_some() {
                ui.paint(
                    Dim,
                    &fit(&format!("   {}", hint.unwrap_or_default()), width),
                )
            } else {
                let hint = hint.or(self.goal.as_ref().map(|_| "Esc to interrupt"));
                let (line, origin) = self.footer.layout(ui, width, busy, hint, showing);
                if !showing {
                    self.bar_origin = origin;
                }
                line
            });
        }
        self.screen.draw(lines, y, x, width, height, None)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completion_preserves_arguments_and_suffix() {
        let mut e = Editor::default();
        e.draft.set("/modxx other");
        e.draft.pos = 4;
        e.complete("/model");
        assert_eq!(e.draft.text, "/model other");
        e.draft.set("help /ski 中文");
        e.draft.pos = 9;
        e.complete("/skill");
        assert_eq!(e.draft.text, "help /skill 中文");
    }
    #[test]
    fn draft_wraps_like_the_committed_prompt_without_changing_text() {
        let draft = Draft::from("你好，今天\nA\tB".to_string());
        let (rows, y, x) = draft.rows(5);
        assert_eq!(rows, ["你", "好，", "今天", "A\t", "B"]);
        assert_eq!((y, x), (4, 1));
        assert_eq!(draft.expanded(), "你好，今天\nA\tB");
    }
    #[test]
    fn cursor_wraps_and_moves_by_grapheme() {
        let mut draft = Draft::default();
        draft.insert("你a👩‍💻");
        let (rows, y, x) = draft.rows(4);
        assert_eq!(rows, ["你a", "👩‍💻"]);
        assert_eq!((y, x), (1, 2));
        draft.pos = draft.left();
        assert_eq!(draft.pos, "你a".len());
        assert_eq!(draft.right(), draft.text.len());
        draft.insert("\n");
        let (_, y, x) = draft.rows(5);
        assert_eq!((y, x), (1, 0));
    }
}
