//! One task owns the terminal for the whole conversation. Model calls and tools
//! only publish output; the event loop is the sole reader of terminal input.
mod screen;
mod select;
mod tools;
use crate::style::{Tone::*, Ui, clean, fit, single, size};
use crate::ui::Footer;
use anyhow::{Context, Result, ensure};
use crossterm::event::{self, Event, KeyCode as Key, KeyEventKind, KeyModifiers as Mod};
use futures_util::StreamExt;
use screen::Screen;
use std::{cell::RefCell, time::Instant};
use std::{
    io::{self, Write},
    time::Duration,
};
use tokio::sync::oneshot;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const COMMANDS: &[(&str, &str)] = &[
    ("/help", "Show commands and shortcuts"),
    ("/new", "Start a fresh conversation"),
    ("/sessions", "List sessions · --all for every folder"),
    ("/resume", "Choose a session or enter its ID"),
    ("/fork", "Continue in a copy"),
    ("/branch", "Alias for /fork"),
    ("/rename", "Set the session title"),
    ("/context", "Open transcript in editor · show to inspect"),
    ("/export", "Export Markdown to a file or stdout"),
    ("/delete", "Move this session to trash"),
    ("/clear", "Start fresh, keep history"),
    ("/status", "Model, context and session usage"),
    ("/mouse", "Toggle mouse wheel scrolling"),
    ("/theme", "Set colors · auto, dark or light"),
    ("/copy", "Copy last reply · N or code [N]"),
    ("/thinking", "Reasoning summaries · titles, full or off"),
    ("/mcp", "List MCP servers · /mcp SERVER [TOOL]"),
    (
        "/login",
        "Save environment API key to Keychain · openai or anthropic",
    ),
    (
        "/logout",
        "Remove API key from Keychain · openai or anthropic",
    ),
    ("/model", "Choose a model · Alt+P"),
    ("/effort", "Set reasoning effort · default to reset"),
    ("/usage", "Session tokens and cost"),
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
pub fn models(names: Vec<String>) {
    if !active() {
        for name in names {
            line!("  {name}");
        }
        return;
    }
    with(|v| {
        v.models = names;
        if v.editor.draft.text.is_empty() {
            v.editor.draft.set("/model ");
        } else {
            v.flash("Model list loaded · use /model after editing");
        }
    });
}
pub fn project(p: &crate::project::Project) {
    with(|v| v.commands = p.commands.clone());
}
pub fn refill(draft: Draft) {
    with(|v| v.editor.draft = draft);
}
pub fn suggest(cmd: &str) -> String {
    if cmd.len() > 48 {
        return String::new();
    }
    let mut best = (3, "");
    for &(name, _) in COMMANDS {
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
        best = best.min((row[name.len()], name));
    }
    if best.0 > 0 && best.0 <= 2 {
        format!(" Did you mean {}?", best.1)
    } else {
        String::new()
    }
}
pub fn help(ui: Ui) {
    crate::tui::line!("{}", ui.paint(Bold, "  Commands"));
    for &(cmd, about) in COMMANDS {
        crate::tui::line!("  {}  {about}", ui.paint(Accent, &format!("{cmd:<10}")));
    }
    crate::tui::line!("  !cmd  share output next turn · !!cmd  keep private");
    if ui.live {
        crate::tui::line!(
            "  @ paths · Ctrl+V image · Ctrl+G editor · Ctrl+_ undo · Ctrl+Y redo\n  Alt+B/F word · Ctrl+W delete word · Ctrl+L redraw · Ctrl+Z suspend"
        );
        crate::tui::line!(
            "\n  ↑ ↓  history     Tab  complete     Alt+Enter  new line\n  Ctrl+U  clear    Ctrl+D  quit      Esc  stop the turn · Ctrl+O  tool output"
        );
    }
    crate::tui::line!("  //   send a message beginning with /");
}

mod input;
pub use input::{Draft, project_image};
tokio::task_local! { static VIEW: RefCell<View>; }

// Calls outside the interactive task keep the ordinary CLI output paths.
fn with<T>(f: impl FnOnce(&mut View) -> T) -> Option<T> {
    VIEW.try_with(|v| f(&mut v.borrow_mut())).ok()
}
pub fn copy(s: String) -> Result<()> {
    arboard::Clipboard::new()?.set_text(s)?;
    Ok(())
}
pub fn active() -> bool {
    VIEW.try_with(|_| ()).is_ok()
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

pub fn vim(arg: &str) -> Result<bool> {
    VIEW.try_with(|v| {
        let mut v = v.borrow_mut();
        v.editor.vim = match arg {
            "" => !v.editor.vim,
            "on" => true,
            "off" => false,
            _ => anyhow::bail!("usage: /vim [on|off]"),
        };
        v.editor.normal = false;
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
            v.summary_seen = false;
        }
        v.phase = label;
        v.phase_time = Instant::now();
    })
    .is_some()
}
pub fn streamed(delta: &str) {
    with(|v| {
        v.partial.push_str(delta);
        v.phase = "Writing";
        v.chars += delta.chars().count();
    });
}
pub fn committed() {
    with(|v| v.partial.clear());
}
pub fn interrupted() -> String {
    with(|v| std::mem::take(&mut v.stopped)).unwrap_or_default()
}
pub fn thinking(arg: &str) -> Result<()> {
    let mode = with(|v| v.set_thinking(arg)).context("requires TUI")??;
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
        if let Some(first) = v.summary.trim_start().lines().next() {
            v.title = fit(&single(first.trim_matches('*')), 60);
        }
        if done && !v.summary.is_empty() {
            v.summary_seen = true;
            if v.thinking == "full" {
                for s in clean(&v.summary).lines() {
                    v.screen.append(&v.ui.paint(Dim, &format!(" │  {s}\n")));
                }
            }
            v.summary.clear();
        }
    });
}
pub fn final_summary(items: &[serde_json::Value]) {
    if with(|v| v.summary_seen).unwrap_or(true) {
        return;
    }
    for item in items {
        if item["type"] == "reasoning"
            && let Some(parts) = item["summary"].as_array()
        {
            for part in parts {
                if let Some(s) = part["text"].as_str() {
                    with(|v| {
                        v.summary.clear();
                        v.phase = "Thinking";
                    });
                    summary(s, true);
                }
            }
        }
    }
}
pub fn usage(footer: Footer) {
    with(|v| v.footer = footer);
}
pub fn preview(text: &str) {
    with(|v| {
        v.screen.preview.push_str(text);
        v.screen.dirty = true;
    });
}
pub fn end_preview(keep: bool) {
    with(|v| {
        let text = std::mem::take(&mut v.screen.preview);
        if keep && !text.is_empty() {
            v.screen.append(&format!("{text}\n"));
        }
        v.screen.dirty = true;
    });
}
pub fn tool(command: &str, output: &str) {
    with(|v| v.screen.tool(command, output));
}
pub fn live_tool(text: &str) {
    with(|v| {
        v.screen.live_tool = clean(text);
        v.screen.dirty = true;
    });
}
pub fn clear() {
    with(|v| v.screen.clear());
}
pub fn steer() -> Option<String> {
    with(|v| {
        let draft = v.queue.get(v.steering)?;
        if draft.images().next().is_some() {
            return None;
        }
        v.steering += 1;
        Some(crate::cli::literal_task(draft.expanded().trim()).to_owned())
    })
    .flatten()
}
pub fn lock_steered(n: usize) {
    with(|v| v.steering = n);
}
pub fn consume_steered(n: usize) {
    with(|v| {
        v.queue.drain(..n.min(v.queue.len()));
        v.steering = 0;
    });
}
pub fn queued() -> Vec<Draft> {
    with(|v| std::mem::take(&mut v.queue)).unwrap_or_default()
}

async fn refresh_status(status: Option<crate::extensions::Script>) {
    let Some(script) = status else {
        return std::future::pending().await;
    };
    loop {
        let payload = VIEW.with(|v| {
            let v = v.borrow();
            serde_json::json!({
                "model": v.footer.model, "context_tokens": v.footer.context,
                "cwd": std::env::current_dir().ok(), "busy": v.cancel.is_some()
            })
        });
        let text = script.run(&payload).await.unwrap_or_default();
        with(|v| {
            v.custom_status = text;
            v.screen.dirty = true;
        });
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}
pub async fn run(ui: Ui, label: &str, app: impl Future<Output = Result<()>>) -> Result<()> {
    let status = crate::config::status_line()?;
    let mut view = View::new(ui, label)?;
    view.set_thinking(&crate::config::thinking()?)?;
    VIEW.scope(RefCell::new(view), async {
        let mut events = event::EventStream::new();
        let mut tick = tokio::time::interval(Duration::from_millis(40));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let status_task = refresh_status(status);
        tokio::pin!(app, status_task);
        loop {
            // Poll the application first so the editor mode changes before the next keystroke.
            tokio::select! {
                biased;
                result = &mut app => return result,
                _ = &mut status_task => {},
                // The app may have just handed the terminal to an editor. Test
                // this when polled, after the app, not in a select! precondition.
                event = async {
                    if VIEW.with(|v|v.borrow().screen.suspended) {std::future::pending::<()>().await;}
                    events.next().await
                } => {
                    let Some(event) = event else {return Ok(())};
                    let event = event?;
                    VIEW.with(|v| v.borrow_mut().event(event));
                    if VIEW.with(|v| std::mem::take(&mut v.borrow_mut().edit_message))
                        && let Err(err) = edit_message().await {
                        with(|v| v.flash(&single(&format!("{err:#}"))));
                    }
                }
                _ = tick.tick() => {
                    if !VIEW.with(|v| v.borrow().needs_tick()) {continue;}
                }
            }
            VIEW.with(|v| {
                let mut v = v.borrow_mut();
                // Enter has transferred ownership to the app. Don't briefly paint
                // an idle editor before the app starts the turn or opens a picker.
                if !v.screen.suspended && (v.waiting.is_some() || v.cancel.is_some() || v.question.is_some()) {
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
    let (tx, rx) = oneshot::channel();
    VIEW.with(|v| {
        let mut v = v.borrow_mut();
        v.ui = ui;
        if let Some(rows) = sessions {
            v.sessions = Some(rows.to_vec());
        } else {
            v.footer = footer;
        }
        v.waiting = Some(tx);
        v.editor.reset_menu();
        v.draw()
    })?;
    Ok(rx.await??)
}

pub async fn edit(path: &std::path::Path) -> Result<()> {
    use std::{env, os::fd::AsFd, process::Stdio};
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|key| env::var(key).ok())
        .find(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "vi".into());
    let args = shlex::split(&editor).context("invalid editor arguments")?;
    let (program, args) = args.split_first().context("missing editor command")?;
    let mut command = tokio::process::Command::new(program);
    // Keep the editor's screen off redirected stdout. Do not invoke a shell.
    command
        .args(args)
        .arg(path)
        .kill_on_drop(true)
        .stdout(Stdio::from(io::stderr().as_fd().try_clone_to_owned()?));
    VIEW.with(|v| v.borrow_mut().screen.leave())?;
    let status = command.status().await;
    VIEW.with(|v| v.borrow_mut().screen.enter())?;
    let status =
        status.with_context(|| format!("could not open {} with {program}", path.display()))?;
    ensure!(status.success(), "{program} exited with {status}");
    Ok(())
}

async fn edit_message() -> Result<()> {
    let draft = VIEW.with(|v| v.borrow().editor.draft.clone());
    ensure!(
        draft.images().next().is_none(),
        "remove images before external editing"
    );
    let mut file = tempfile::Builder::new().suffix(".md").tempfile()?;
    file.write_all(draft.expanded().as_bytes())?;
    edit(file.path()).await?;
    let data = crate::session::read(file.path())?.context("message file missing")?;
    let s = clean(std::str::from_utf8(&data)?);
    with(|v| {
        v.editor.save();
        v.editor.draft.set(s.trim_end_matches('\n'));
        v.editor.reset_menu();
    });
    Ok(())
}

pub async fn confirm(question: String) -> Result<bool> {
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

pub async fn work(local: bool, f: impl Future<Output = Result<()>>) -> Result<()> {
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
        v.chars = 0;
        v.screen.bottom();
        v.draw()
    })
    .transpose()?;
    let result = tokio::select! {
        biased;
        _ = rx => {
            with(|v| v.stopped = std::mem::take(&mut v.partial));
            Err(anyhow::anyhow!("Interrupted · check any changes before retrying"))
        },
        result = f => result,
    };
    let notify = with(|v| v.started.elapsed().as_secs() >= 30 && !v.local && v.cancel.is_some())
        .unwrap_or(false);
    if notify {
        notify_done(result.is_ok()).await;
    }
    with(|v| {
        v.screen.live_tool.clear();
        v.screen.dirty = true;
        v.steering = 0;
        v.cancel = None;
        v.question = None;
    });
    result
}

async fn notify_done(ok: bool) {
    match crate::config::notify().as_deref() {
        Ok("off") | Err(_) => return,
        Ok("system") if cfg!(target_os = "macos") => {
            let message = if ok { "Task complete" } else { "Task failed" };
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
            let mut unsent = std::mem::take(&mut v.queue);
            unsent.push(std::mem::take(&mut v.editor.draft));
            for d in unsent {
                v.editor.draft.append(d);
            }
            v.screen
                .append(&ui.paint(Warn, "    Not sent · back in the input\n"));
        }
        v.screen.find_text(None);
        v.editor.search = None;
    });
}

#[derive(Default)]
struct Editor {
    draft: Draft,
    scratch: Draft,
    files: input::Index,
    undo: Vec<Draft>,
    redo: Vec<Draft>,
    chord: bool,
    vim: bool,
    normal: bool,
    history: Vec<String>,
    index: usize,
    selected: usize,
    hidden: bool,
    help: bool,
    search: Option<String>,
}
impl Editor {
    fn reset_menu(&mut self) {
        self.selected = 0;
        self.hidden = false;
        self.help = false;
    }
    fn take(&mut self) -> Draft {
        let draft = std::mem::take(&mut self.draft);
        if draft.images().next().is_none()
            && !draft.text.trim().is_empty()
            && !draft.text.trim_start().starts_with('!')
        {
            let s = draft.expanded();
            if s.len() <= 65536 && !s.trim_start().starts_with('!') && !s.starts_with("/login ") {
                self.history.retain(|x| x != &s);
                self.history.push(s);
                if self.history.len() > 300 {
                    self.history.remove(0);
                }
            }
        }
        self.index = self.history.len();
        self.scratch = Draft::default();
        self.undo.clear();
        self.redo.clear();
        self.normal = false;
        self.reset_menu();
        draft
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
        self.reset_menu();
    }
}

fn shimmer(ui: Ui, text: &str, elapsed: Duration) -> String {
    let center = (elapsed.as_millis() / 75 % (text.chars().count() + 10) as u128) as usize;
    let mut out = String::new();
    for (i, g) in text.graphemes(true).enumerate() {
        let tone = match (i + 5).abs_diff(center) {
            0..=1 => Accent,
            2..=4 => Code,
            _ => Dim,
        };
        out += &ui.paint(tone, g);
    }
    out
}
struct View {
    custom_status: String,
    models: Vec<String>,
    commands: std::collections::BTreeMap<String, crate::project::Command>,
    screen: Screen,
    ui: Ui,
    editor: Editor,
    footer: Footer,
    sessions: Option<Vec<crate::session::Info>>,
    rename_id: Option<String>,
    waiting: Option<oneshot::Sender<io::Result<Option<Draft>>>>,
    cancel: Option<oneshot::Sender<()>>,
    question: Option<(String, oneshot::Sender<bool>)>,
    answer: String,
    queue: Vec<Draft>,
    steering: usize,
    local: bool,
    thinking: &'static str,
    summary: String,
    title: String,
    summary_seen: bool,
    partial: String,
    stopped: String,
    phase: &'static str,
    phase_time: Instant,
    started: Instant,
    chars: usize,
    edit_message: bool,
    flash: Option<(String, Instant)>,
}

impl View {
    fn new(ui: Ui, label: &str) -> Result<Self> {
        Ok(Self {
            custom_status: String::new(),
            models: vec![],
            commands: Default::default(),
            screen: Screen::open()?,
            ui,
            editor: {
                let history = crate::session::input_history().unwrap_or_default();
                Editor {
                    index: history.len(),
                    history,
                    ..Default::default()
                }
            },
            footer: Footer::idle(label),
            sessions: None,
            rename_id: None,
            waiting: None,
            cancel: None,
            question: None,
            answer: String::new(),
            queue: Vec::new(),
            steering: 0,
            local: false,
            thinking: "titles",
            summary: String::new(),
            title: String::new(),
            summary_seen: false,
            partial: String::new(),
            stopped: String::new(),
            phase: "",
            phase_time: Instant::now(),
            started: Instant::now(),
            chars: 0,
            edit_message: false,
            flash: None,
        })
    }
    fn set_thinking(&mut self, arg: &str) -> Result<&'static str> {
        self.thinking = match arg {
            "" => match self.thinking {
                "titles" => "full",
                "full" => "off",
                _ => "titles",
            },
            "titles" | "title" => "titles",
            "full" => "full",
            "off" => "off",
            _ => anyhow::bail!("usage: /thinking titles|full|off"),
        };
        if self.thinking == "off" {
            self.title.clear();
            self.summary.clear();
        }
        Ok(self.thinking)
    }
    fn needs_tick(&self) -> bool {
        self.cancel.is_some() || self.flash.is_some() || self.screen.dirty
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
                    None => s.id.starts_with(draft) || s.title.to_lowercase().contains(&query),
                })
                .map(|(i, s)| {
                    (
                        s.id.clone(),
                        format!(
                            "{}. {}  ·  {}  ·  {}",
                            i + 1,
                            s.id,
                            single(&s.title),
                            s.updated_at.format("%m-%d %H:%M")
                        ),
                    )
                })
                .collect()
        } else if let Some(query) = &self.editor.search {
            let query = query.to_lowercase();
            self.editor
                .history
                .iter()
                .rev()
                .filter(|s| s.to_lowercase().contains(&query))
                .map(|s| (s.clone(), single(s)))
                .collect()
        } else if self.editor.hidden {
            Vec::new()
        } else if let Some(q) = draft.strip_prefix("/model ") {
            let q = q.to_lowercase();
            let mut choices: Vec<_> = self
                .models
                .iter()
                .filter(|name| name.to_lowercase().contains(&q))
                .map(|name| (format!("/model {name}"), name.clone()))
                .collect();
            choices.sort_by_key(|(name, _)| name != draft);
            choices
        } else if let Some(q) = self.editor.token().1.strip_prefix('@') {
            let q = q.replace("\\ ", " ");
            self.editor.files.matches(&q)
        } else if self.editor.token().1.starts_with('/')
            && !draft.starts_with("//")
            && self.editor.draft.pos == draft.len()
            && draft.matches('`').count().is_multiple_of(2)
        {
            let (at, q) = self.editor.token();
            let mut items = vec![];
            for (name, desc) in COMMANDS.iter().copied().filter(|_| at == 0).chain(
                self.commands
                    .iter()
                    .filter(|(_, c)| at == 0 || c.skill)
                    .map(|(n, c)| (n.as_str(), c.about.as_str())),
            ) {
                if name.starts_with(q) {
                    items.push((name.to_owned(), format!("{name:<12} {desc}")));
                }
            }
            items.sort_by_key(|(name, _)| name != q);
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
        self.editor.undo.clear();
        self.editor.redo.clear();
        self.editor.reset_menu();
        self.sessions = None;
        self.rename_id = None;
    }
    fn interrupt(&mut self) {
        if let Some(tx) = self.cancel.take() {
            let _ = tx.send(());
        }
    }
    fn submit(&mut self) {
        if self.editor.draft.images().count() > 8
            || self.editor.draft.images().count()
                + self.queue.iter().map(|d| d.images().count()).sum::<usize>()
                > 8
        {
            self.flash("8 images per message");
            return;
        }
        if self.cancel.is_some() {
            if self.local {
                self.flash("Local command running · Esc to cancel");
                return;
            }
            let task = self.editor.draft.text.trim();
            if task == "/thinking" || task.starts_with("/thinking ") {
                let arg = task.trim_start_matches("/thinking").trim().to_owned();
                let mode = self.set_thinking(&arg).unwrap_or("use titles|full|off");
                self.flash(&format!("Thinking · {mode}"));
                self.editor.take();
                return;
            }
            if task == "/vim" {
                self.editor.vim = !self.editor.vim;
                self.editor.take();
                return;
            }
            if task == "/skills" {
                let skills = self
                    .commands
                    .iter()
                    .filter(|(_, c)| c.skill)
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                self.flash(&format!("Skills: {skills}"));
                self.editor.take();
                return;
            }
            if task == "/help" {
                self.editor.take();
                self.editor.help = true;
                return;
            }
            if matches!(task, "/status" | "/usage") {
                let status = self.footer.render(self.ui, size().0, false);
                self.flash(&clean(&status));
                self.editor.take();
                return;
            }
            if task.starts_with('!') {
                self.flash("Run shell commands between turns");
                return;
            }
            if task.starts_with('/') && !task.starts_with("//") {
                self.flash("Run this command after the turn · Esc stops the model");
                return;
            }
            if !task.is_empty() {
                self.queue.push(self.editor.take());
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
        let page = size().1.saturating_sub(8).max(1);
        let Event::Key(key) = event else {
            match event {
                Event::Paste(s) if self.question.is_none() => {
                    let pasted =
                        clean(&s.replace("\r\n", "\n").replace('\r', "\n")).replace('\t', "    ");
                    if let Some(query) = &mut self.screen.find {
                        query.push_str(&single(&pasted));
                        self.screen.find_step(false);
                    } else if let Some(query) = &mut self.editor.search {
                        query.push_str(&single(&pasted));
                    } else {
                        self.editor.save();
                        if let Err(err) = self.editor.draft.paste(pasted) {
                            self.flash(&single(&err.to_string()));
                        }
                    }
                    self.editor.reset_menu();
                }
                Event::Mouse(m) => match m.kind {
                    event::MouseEventKind::ScrollUp => self.screen.scroll(3),
                    event::MouseEventKind::ScrollDown => self.screen.scroll(-3),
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
        if key.kind == KeyEventKind::Release {
            return;
        }
        let ctrl = key.modifiers.contains(Mod::CONTROL);
        let busy = self.cancel.is_some();
        if ctrl && key.code == Key::Char('l') {
            self.screen.redraw();
            return;
        }
        if ctrl && key.code == Key::Char('z') && !busy && self.question.is_none() {
            if self.screen.leave().is_ok() {
                let _ = nix::sys::signal::raise(nix::sys::signal::Signal::SIGTSTP);
                let _ = self.screen.enter();
            }
            return;
        }
        if let Some(query) = &mut self.screen.find {
            match key.code {
                Key::Esc => self.screen.find_text(None),
                Key::Char('c' | 'f') if ctrl => self.screen.find_text(None),
                Key::Char('n') if self.screen.navigating => self.screen.find_step(true),
                Key::Char('N') if self.screen.navigating => self.screen.find_step(false),
                Key::Backspace => {
                    self.screen.navigating = false;
                    query.pop();
                    self.screen.find_step(false);
                }
                Key::Char(c) if !ctrl && !c.is_control() => {
                    query.push(c);
                    self.screen.find_step(false);
                }
                Key::Enter | Key::Up => {
                    self.screen.navigating = true;
                    self.screen.find_step(true)
                }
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
            Key::Up | Key::Down if key.modifiers.contains(Mod::ALT) && self.question.is_none() => {
                self.screen.navigate(key.code == Key::Up);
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
                self.screen.toggle_output();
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
        let alt = key.modifiers.contains(Mod::ALT);
        let chord = std::mem::take(&mut self.editor.chord);
        if self.sessions.is_none() && self.editor.search.is_none() {
            if alt && key.code == Key::Char('p') && !busy && self.editor.draft.text.is_empty() {
                self.editor.draft.set("/model");
                self.submit();
                return;
            }
            if ctrl && key.code == Key::Char('x') {
                self.editor.chord = true;
                return;
            }
            if ctrl && (key.code == Key::Char('g') || chord && key.code == Key::Char('e')) {
                if busy {
                    self.flash("External editing is available between turns");
                } else {
                    self.edit_message = true;
                }
                return;
            }
            if ctrl && key.code == Key::Char('v') {
                self.editor.save();
                if let Err(err) = self.editor.draft.clipboard() {
                    self.flash(&single(&format!("Clipboard: {err}")));
                }
                return;
            }
            let e = &mut self.editor;
            if e.vim && !busy && key.code == Key::Esc {
                e.normal = true;
                e.hidden = true;
                return;
            }
            if e.normal && !ctrl {
                match key.code {
                    Key::Char('i') => e.normal = false,
                    Key::Char('a') => {
                        e.draft.pos = e.draft.right();
                        e.normal = false;
                    }
                    Key::Char('I') => {
                        e.draft.pos = 0;
                        e.normal = false;
                    }
                    Key::Char('A') => {
                        e.draft.pos = e.draft.text.len();
                        e.normal = false;
                    }
                    Key::Char('h') => e.draft.pos = e.draft.left(),
                    Key::Char('l') => e.draft.pos = e.draft.right(),
                    Key::Char('0') => e.draft.pos = 0,
                    Key::Char('$') => e.draft.pos = e.draft.text.len(),
                    Key::Char('w') => {
                        e.draft.word(true);
                        while e.draft.text[e.draft.pos..].starts_with(char::is_whitespace) {
                            e.draft.pos = e.draft.right();
                        }
                    }
                    Key::Char('b') => e.draft.word(false),
                    Key::Char('x') => {
                        e.save();
                        e.draft.replace(e.draft.pos, e.draft.right(), "");
                    }
                    Key::Char('u') => e.restore(false),
                    Key::Enter => self.submit(),
                    _ => {}
                }
                return;
            }
            if (ctrl && matches!(key.code, Key::Char('_' | '/' | '7')))
                || (ctrl && e.normal && key.code == Key::Char('r'))
                || (alt && key.code == Key::Char('_'))
            {
                e.restore(alt || e.normal && key.code == Key::Char('r'));
                return;
            }
            if ctrl && key.code == Key::Char('y') {
                e.restore(true);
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
                if delete {
                    e.save();
                }
                let prev = e.draft.pos;
                e.draft.word(forward);
                let at = e.draft.pos;
                if delete {
                    e.draft.replace(prev.min(at), prev.max(at), "");
                }
                e.reset_menu();
                return;
            }
        }
        self.regular(key, busy, ctrl);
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
                        self.editor.draft.set("");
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
        ) && e.search.is_none()
        {
            e.save();
        }
        if key.code == Key::Esc && (e.search.is_some() || e.help) {
            e.search = None;
            e.reset_menu();
            return;
        }
        match key.code {
            Key::Char('c') if ctrl && busy => {
                self.interrupt();
                return;
            }
            Key::Char('c') if ctrl && !e.draft.text.is_empty() => e.draft.set(""),
            Key::Char('c') if ctrl => {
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
                    self.flash("Esc stops the turn · Ctrl+D quits when idle");
                } else {
                    self.finish(Ok(None));
                }
                return;
            }
            Key::Up
                if busy
                    && e.draft.text.is_empty()
                    && self.queue.len() > self.steering
                    && e.search.is_none() =>
            {
                if let Some(s) = self.queue.pop() {
                    e.draft = s;
                }
            }
            Key::Up | Key::Down if menu => {
                let n = choices.len();
                e.selected = if key.code == Key::Up {
                    (e.selected + n - 1) % n
                } else {
                    (e.selected + 1) % n
                };
                return;
            }
            Key::Char('r') if ctrl && self.sessions.is_none() => {
                e.search = Some(String::new());
            }
            _ if e.search.is_some() => {
                if let Some(query) = &mut e.search {
                    match key.code {
                        Key::Enter => {
                            if let Some((s, _)) = choices.get(e.selected) {
                                e.draft.set(s);
                            }
                            e.search = None;
                        }
                        Key::Backspace => {
                            query.pop();
                        }
                        Key::Char(c) if !ctrl && !c.is_control() => query.push(c),
                        _ => {}
                    }
                }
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
                    && (e.token().1.starts_with('@')
                        || e.token().0 > 0 && !e.draft.text.starts_with("/model ")) =>
            {
                if let Some((value, _)) = choices.get(e.selected) {
                    let start = e.token().0;
                    e.draft.replace(start, e.draft.pos, value);
                    if !value.ends_with('/') {
                        e.draft.insert(" ");
                    }
                }
            }
            Key::Tab if menu && self.sessions.is_none() => {
                if let Some((v, _)) = choices.get(e.selected) {
                    e.draft.set(v);
                }
                e.draft.insert(" ");
            }
            Key::Char('?') if e.draft.text.is_empty() && self.sessions.is_none() => {
                e.help = !e.help;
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
                if let Some((cmd, _)) = choices.get(e.selected)
                    && *cmd != e.draft.text
                {
                    e.draft.set(cmd);
                    if matches!(cmd.as_str(), "/rename" | "/theme") {
                        e.draft.insert(" ");
                        return;
                    }
                }
                self.submit();
                return;
            }
            Key::Up | Key::Down if self.sessions.is_none() => {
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
            Key::Char('a') if ctrl => e.draft.pos = 0,
            Key::Char('e') if ctrl => e.draft.pos = e.draft.text.len(),
            Key::Char('u') if ctrl => e.draft.set(""),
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
        let (w, height) = size();
        let width = w.max(5);
        let ui = self.ui;
        let busy = self.cancel.is_some();
        let rule = ui.paint(Rule, &"─".repeat(width));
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
            return self.screen.draw(lines, y, x, width, height);
        }
        if let Some(query) = &self.screen.find {
            let search = fit(&format!(" ⌕ Search: {query}"), width - 1);
            let x = search.width();
            return self.screen.draw(
                vec![
                    rule.clone(),
                    search,
                    rule,
                    fit("   Type to find · Esc close", width),
                ],
                1,
                x,
                width,
                height,
            );
        }
        let mut lines = Vec::new();
        if busy && height >= 6 {
            if height > 10 {
                lines.push(ui.paint(Rule, " ┆"));
            }
            let elapsed = self.started.elapsed().as_secs();
            let pulse = ["◜", "◠", "◝", "◞", "◡", "◟"]
                [(self.started.elapsed().as_millis() / 125 % 6) as usize];
            let label = if self.phase == "Thinking" && !self.title.is_empty() {
                &self.title
            } else if self.phase == "Thinking" && self.phase_time.elapsed().as_secs() >= 5 {
                "Waiting for the model"
            } else {
                self.phase
            };
            let mut status = format!("{label}…  {elapsed}s");
            if self.phase == "Compacting context" {
                let n = (self.phase_time.elapsed().as_millis() / 90 % 12) as usize;
                let n = n.min(12 - n);
                status += &format!("  ❯{}❮", "━".repeat(6 - n));
            }
            if self.chars > 0 {
                status.push_str(&format!(" · ↓ ~{} tokens", self.chars.div_ceil(4)));
            }
            status.push_str(" · esc to interrupt");
            lines.push(format!(
                " {} {}",
                ui.paint(
                    if elapsed.is_multiple_of(2) {
                        Accent
                    } else {
                        Shell
                    },
                    pulse
                ),
                if self.phase == "Thinking" {
                    shimmer(ui, &fit(&status, width - 4), self.phase_time.elapsed())
                } else {
                    ui.paint(Dim, &fit(&status, width - 4))
                }
            ));
            let limit = height.saturating_sub(9).min(3);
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
                    &single(&msg.text),
                    width.saturating_sub(suffix.width() + 4).max(6),
                );
                lines.push(ui.paint(Accent, &fit(&format!(" ↳ {entry}{suffix}"), width)));
            }
        }
        if busy && height > 10 {
            lines.push(String::new());
        }
        let choices = self.choices();
        let e = &self.editor;
        let (rows, row, col) = e.draft.rows(width - 4);
        let n = rows
            .len()
            .min(height.saturating_sub(lines.len() + 5).clamp(1, 12));
        let first = (row + 1).saturating_sub(n);
        lines.push(rule.clone());
        let mut y = lines.len() + row - first;
        let mut x = col + 3;
        if let Some(query) = &e.search {
            let search = fit(&format!(" ⌕ {query}"), width - 1);
            x = search.width();
            y = lines.len();
            lines.push(search);
        } else {
            for (i, text) in rows.iter().skip(first).take(n).enumerate() {
                let lead = if i + first == 0 {
                    ui.paint(Accent, " › ")
                } else {
                    "   ".into()
                };
                let hint = if self.rename_id.is_some() {
                    "New session title"
                } else if self.sessions.is_some() {
                    "Session number or ID"
                } else if busy && self.local {
                    "Local command running · Esc to cancel"
                } else if busy {
                    "Write to the model; it reads this before its next step"
                } else {
                    "Ask novi anything · / commands"
                };
                let value = if e.draft.text.is_empty() {
                    ui.paint(Dim, &fit(hint, width - 4))
                } else {
                    text.clone()
                };
                lines.push(format!("{lead}{value}"));
            }
        }
        lines.push(rule);
        let count = choices
            .len()
            .min(height.saturating_sub(lines.len() + 2).min(8));
        let from = (e.selected + 1).saturating_sub(count);
        for (i, (_, label)) in choices.iter().enumerate().skip(from).take(count) {
            let label = fit(label, width - 4);
            lines.push(if i == e.selected {
                ui.paint(Accent, &format!(" ❯ {label}"))
            } else {
                format!("   {label}")
            });
        }
        if e.help {
            for line in [
                "  / commands    ↑↓ history    Ctrl+R search    Alt+Enter newline",
                "  PgUp/PgDn scroll    Ctrl+F find    Ctrl+O tool output    Esc interrupt",
                "  Ctrl+U clear    Ctrl+D quit    ? dismiss",
            ] {
                if lines.len() + 1 < height {
                    lines.push(ui.paint(Dim, &fit(line, width)));
                }
            }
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
            Some("Enter rename · Esc cancel")
        } else if self.sessions.is_some() {
            Some(if choices.is_empty() {
                "No matching sessions · Esc cancel"
            } else {
                "Enter resume · Ctrl+R rename · Ctrl+D trash · Ctrl+A all · Esc cancel"
            })
        } else if e.search.is_some() {
            Some("Search history · Enter edit · Esc cancel")
        } else if e.vim && count == 0 {
            Some(if e.normal { "NORMAL" } else { "INSERT" })
        } else if count > 0 {
            Some("↑↓ choose · Tab fill · Enter run · Esc dismiss")
        } else {
            None
        };
        if height > lines.len() + 1 && !self.custom_status.is_empty() {
            lines.push(ui.paint(Dim, &fit(&format!("  {}", self.custom_status), width)));
        }
        if height > lines.len() {
            lines.push(if let Some(s) = hint {
                ui.paint(Dim, &fit(&format!("   {s}"), width))
            } else {
                self.footer.render(ui, width, busy)
            });
        }
        self.screen.draw(lines, y, x, width, height)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
