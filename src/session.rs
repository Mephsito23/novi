//! A session owns its directory lock, metadata, editable transcript and export history.
use crate::transcript::{Transcript, message};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    env,
    fs::{self, File},
    io::{BufRead, BufReader, ErrorKind, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Serialize, Deserialize)]
pub struct Info {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<crate::remote::Workspace>,
    // Retired client names must never silently resolve to a global MCP service.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub acp_mcp_names: std::collections::BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactive: Option<bool>,
    pub title: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<Selection>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub turns: u64,
    #[serde(default)]
    pub model_calls: Option<u64>,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub context_edits: u64,
    pub input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_cached_tokens: Option<u64>,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
    // Per-invocation counters never survive a reload or fork.
    #[serde(skip)]
    pub run_cost: crate::agent::RunCost,
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_usage: Option<crate::compaction::Usage>,
}

// Only store selectors. A journal must never supply an API URL or credential.
#[derive(Clone, Serialize, Deserialize)]
pub struct Selection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<String>,
    pub provider: String,
    pub profile: Option<String>,
    pub service: Option<String>,
    pub effort: Option<String>,
    pub model: String,
}
impl Info {
    pub fn remember(&mut self, cfg: &crate::config::Config) {
        self.selection = Some(Selection {
            binding: Some(cfg.binding.clone()),
            profile: cfg.chatgpt.then(|| cfg.profile.clone()),
            provider: cfg.provider.name().to_owned(),
            service: cfg.service.as_ref().map(|s| s.account()),
            effort: cfg.reasoning_effort.clone(),
            model: cfg.model.clone(),
        });
    }
}
pub(crate) fn directory(path: PathBuf) -> Result<PathBuf> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = builder.mode(0o700);
    #[cfg(windows)]
    let builder = builder.recursive(false);
    if let Err(e) = builder.create(&path)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "expected a real directory: {}",
        path.display()
    );
    Ok(path)
}
pub fn home() -> Result<PathBuf> {
    if let Some(path) = env::var_os("NOVI_HOME") {
        let path = PathBuf::from(path);
        ensure!(path.is_absolute(), "NOVI_HOME must be absolute");
        return Ok(directory(path)?.canonicalize()?);
    }
    directory(crate::platform::home()?.canonicalize()?.join(".novi"))
}
fn root(trash: bool) -> Result<PathBuf> {
    directory(home()?.join(if trash { "trash" } else { "sessions" }))
}

pub fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let metadata = match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    ensure!(
        metadata.is_file(),
        "expected a regular file: {}",
        path.display()
    );
    Ok(Some(
        fs::read(path).with_context(|| format!("read {}", path.display()))?,
    ))
}

pub fn write(path: &Path, data: &[u8]) -> Result<()> {
    let mut temp = NamedTempFile::new_in(path.parent().context("missing parent")?)?;
    temp.write_all(data)?;
    temp.persist(path)?;
    Ok(())
}

fn title(text: &str) -> String {
    text.trim()
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect()
}

fn text(item: &Value) -> String {
    content_text(&item["content"])
}

pub fn content_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["text"].as_str())
        .collect()
}

impl Info {
    fn new(id: String) -> Result<Self> {
        let now = Utc::now();
        Ok(Self {
            id,
            goal_id: None,
            cwd: Some(env::current_dir()?),
            remote: None,
            acp_mcp_names: Default::default(),
            interactive: None,
            title: String::new(),
            model: String::new(),
            selection: None,
            created_at: now,
            updated_at: now,
            status: None,
            run_id: None,
            turns: 0,
            model_calls: Some(0),
            cache_write_tokens: 0,
            tool_calls: 0,
            context_edits: 0,
            input_tokens: 0,
            last_context_tokens: None,
            last_cached_tokens: None,
            cached_tokens: 0,
            output_tokens: 0,
            cost_usd: Some(0.),
            run_cost: Default::default(),
            parent: None,
            compaction_usage: None,
        })
    }

    fn load(dir: &Path) -> Result<Self> {
        let id = dir
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid session name")?;
        if let Some(bytes) = read(&dir.join("session.json"))? {
            let mut meta: Self = serde_json::from_slice(&bytes)?;
            // Older sessions only counted attempts.
            meta.model_calls.get_or_insert(meta.turns);
            ensure!(meta.id == id, "session id mismatch");
            return Ok(meta);
        }
        // Original novi sessions have no cwd. Never pick one implicitly with -c.
        let history = Transcript::open(dir)?;
        let mut meta = Self::new(id.to_owned())?;
        meta.cwd = None;
        meta.updated_at = history.path().metadata()?.modified()?.into();
        meta.created_at = meta.updated_at;
        meta.title = history
            .items()
            .iter()
            .find(|it| it["role"] == "user")
            .map(|it| title(&text(it)))
            .unwrap_or_default();
        meta.turns = history
            .items()
            .iter()
            .filter(|it| it["role"] == "developer" && text(it).starts_with("[harness] turn "))
            .count() as u64;
        meta.model_calls = Some(meta.turns);
        meta.cost_usd = None;
        Ok(meta)
    }

    pub(crate) fn save(&self, dir: &Path) -> Result<()> {
        write(&dir.join("session.json"), &serde_json::to_vec_pretty(self)?)
    }

    pub fn clear_context_usage(&mut self) {
        self.last_context_tokens = None;
        self.last_cached_tokens = None;
        self.compaction_usage = None;
    }

    pub fn calls(&self) -> u64 {
        self.model_calls.unwrap_or(self.turns)
    }
    pub fn picker_label(&self, n: usize, width: usize) -> String {
        let elapsed = (Utc::now() - self.updated_at).num_seconds().max(0);
        let ago = match elapsed {
            0..60 => "now".into(),
            60..3600 => format!("{}m ago", elapsed / 60),
            3600..86400 => format!("{}h ago", elapsed / 3600),
            _ => format!("{}d ago", elapsed / 86400),
        };
        let folder = self
            .cwd
            .as_deref()
            .and_then(Path::file_name)
            .unwrap_or_default()
            .to_string_lossy();
        let cost = self
            .cost_usd
            .map(|n| format!(" · ${n:.3}"))
            .unwrap_or_default();
        let title = crate::style::fit(&crate::style::single(&self.title), (width / 3).max(6));
        format!(
            "{n}. {title} · {ago} · {} calls{cost} · {} · {}",
            self.calls(),
            crate::style::single(&folder),
            self.id
        )
    }
    pub fn label(&self) -> String {
        format!(
            "{}  {} UTC  {:>3} turns  {}  {}",
            self.id,
            self.updated_at.format("%Y-%m-%d %H:%M"),
            self.turns,
            self.model,
            title(&self.title)
        )
    }
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn dirs(trash: bool) -> Result<Vec<PathBuf>> {
    let mut paths = vec![];
    for entry in fs::read_dir(root(trash)?)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && entry.file_name().to_str().is_some_and(valid_id) {
            let path = entry.path();
            // A reserved ID isn't a session on disk yet, including for prefix lookup.
            if ["session.json", "transcript.json"].iter().any(|file| {
                !matches!(path.join(file).symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound)
            }) {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

pub fn list(all: bool, trash: bool) -> Result<Vec<Info>> {
    let cwd = env::current_dir()?;
    let mut rows = Vec::new();
    for path in dirs(trash)? {
        match Info::load(&path) {
            Ok(info) if all || info.cwd.as_ref() == Some(&cwd) => rows.push(info),
            Ok(_) => (),
            Err(err) => crate::tui::line!("skipping {}: {err:#}", path.display()),
        }
    }
    rows.sort_by_key(|i| std::cmp::Reverse(i.updated_at));
    Ok(rows)
}

#[derive(Default, Serialize, Deserialize)]
struct UsageRow {
    at: DateTime<Utc>,
    model: String,
    input: u64,
    cached: u64,
    output: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    commands: Vec<String>,
}

#[derive(Default)]
struct Total {
    input: u128,
    cached: u128,
    output: u128,
    tools: BTreeMap<String, u64>,
    commands: BTreeMap<String, u64>,
}

fn ranked(counts: &BTreeMap<String, u64>) -> Vec<(&str, u64)> {
    let mut rows: Vec<_> = counts.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    rows.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    rows
}

impl Total {
    fn add(&mut self, row: &UsageRow) {
        self.input += row.input as u128;
        self.cached += row.cached as u128;
        self.output += row.output as u128;
        if let Some(tool) = &row.tool {
            *self.tools.entry(tool.clone()).or_default() += 1;
            for command in &row.commands {
                *self.commands.entry(command.clone()).or_default() += 1;
            }
        }
    }
    fn print(mut self, label: &str, tools: bool) {
        println!(
            "{label} · {} input · {} cached · {} output",
            self.input, self.cached, self.output
        );
        if tools {
            for spec in crate::agent::tools::specs()
                .as_array()
                .into_iter()
                .flatten()
            {
                if let Some(name) = spec["name"].as_str() {
                    self.tools.entry(name.to_owned()).or_default();
                }
            }
            for (label, counts) in [("Tool calls", self.tools), ("Bash commands", self.commands)] {
                println!("  {label} ({})", counts.values().sum::<u64>());
                for (name, count) in ranked(&counts) {
                    println!("  {count:>6}  {}", crate::style::single(name));
                }
            }
        }
    }
}

impl Info {
    fn aggregate(&self) -> UsageRow {
        UsageRow {
            at: self.updated_at,
            model: self.model.clone(),
            input: self.input_tokens,
            cached: self.cached_tokens,
            output: self.output_tokens,
            ..UsageRow::default()
        }
    }
    // Usage is local to one branch. Unlike conversation history this ledger
    // is not copied into a fork, which would bill the same calls twice.
    fn append_usage(&self, row: UsageRow) -> Result<()> {
        let mut file = crate::platform::private_file()
            .create(true)
            .append(true)
            .open(root(false)?.join(&self.id).join("usage.jsonl"))?;
        ensure!(file.metadata()?.is_file(), "invalid usage file");
        writeln!(file, "{}", serde_json::to_string(&row)?)?;
        Ok(())
    }
    pub fn record_usage(&self, model: &str, input: u64, cached: u64, output: u64) -> Result<()> {
        self.append_usage(UsageRow {
            at: Utc::now(),
            model: model.to_owned(),
            input,
            cached,
            output,
            ..UsageRow::default()
        })
    }
    pub fn record_tool(&self, model: &str, tool: &str, commands: Vec<String>) -> Result<()> {
        self.append_usage(UsageRow {
            at: Utc::now(),
            model: model.to_owned(),
            tool: Some(tool.to_owned()),
            commands,
            ..UsageRow::default()
        })
    }

    fn visit_usage(&self, mut count: impl FnMut(UsageRow)) -> Result<()> {
        let file = root(false)?.join(&self.id).join("usage.jsonl");
        match crate::platform::private_file().read(true).open(&file) {
            Ok(file) => {
                ensure!(file.metadata()?.is_file(), "invalid usage file");
                for line in BufReader::new(file).lines() {
                    count(serde_json::from_str(&line?).context("invalid usage record")?);
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if self.parent.is_none() {
                    count(self.aggregate());
                }
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    pub fn tool_usage(&self) -> Result<[String; 2]> {
        let mut total = Total::default();
        self.visit_usage(|row| total.add(&row))?;
        Ok([total.tools, total.commands].map(|counts| {
            ranked(&counts)
                .into_iter()
                .map(|(name, count)| format!("{name} {count}"))
                .collect::<Vec<_>>()
                .join(" · ")
        }))
    }
}

pub fn stats(all: bool, days: Option<f64>, by_model: bool, tools: bool) -> Result<()> {
    let since = days
        .map(|days| -> Result<_> {
            ensure!(
                days.is_finite() && days > 0.,
                "days must be positive and finite"
            );
            let duration = std::time::Duration::try_from_secs_f64(days * 86400.)?;
            Utc::now()
                .checked_sub_signed(chrono::Duration::from_std(duration)?)
                .context("days out of range")
        })
        .transpose()?;
    let mut total = Total::default();
    let mut groups = std::collections::BTreeMap::<String, Total>::new();
    let mut sessions = 0;
    for info in list(all, false)? {
        let mut included = false;
        info.visit_usage(|row| {
            if (!tools && row.tool.is_some()) || since.is_some_and(|t| row.at < t) {
                return;
            }
            included = true;
            total.add(&row);
            if by_model {
                groups.entry(row.model.clone()).or_default().add(&row);
            }
        })?;
        sessions += usize::from(included);
    }
    for (name, row) in groups {
        row.print(&crate::style::single(&name), tools);
    }
    total.print(&format!("{sessions} sessions"), tools);
    Ok(())
}

fn find(id: &str, trash: bool) -> Result<PathBuf> {
    ensure!(valid_id(id), "invalid session ID");
    let paths = dirs(trash)?;
    if let Some(exact) = paths.iter().find(|p| p.file_name() == Some(id.as_ref())) {
        return Ok(exact.clone());
    }
    let mut matches = paths.into_iter().filter(|p| {
        p.file_name()
            .is_some_and(|s| s.as_encoded_bytes().starts_with(id.as_bytes()))
    });
    let first = matches
        .next()
        .with_context(|| format!("session not found: {id}"))?;
    ensure!(matches.next().is_none(), "ambiguous session ID: {id}");
    Ok(first)
}

pub(crate) fn goal_info(id: &str) -> Result<Info> {
    let dir = root(false)?.join(id);
    ensure!(
        valid_id(id) && dir.symlink_metadata()?.is_dir(),
        "invalid goal session"
    );
    Info::load(&dir)
}

// Keep the on-disk metadata portable. Only the CLI view includes a local path.
pub fn metadata(info: &Info, trash: bool) -> Result<Value> {
    let mut value = serde_json::to_value(info)?;
    value["session_id"] = json!(info.id);
    value["session_path"] = json!(root(trash)?.join(&info.id));
    Ok(value)
}

pub fn status(id: &str) -> Result<Value> {
    let dir = find(id, false)?;
    let guard = try_lock(&dir)?;
    let info = Info::load(&dir).map_err(session_failure)?;
    let busy = guard.is_none();
    let recorded = info.status.as_deref().unwrap_or("idle");
    let stale = !busy && recorded == "running";
    let running = busy && recorded == "running";
    let mut state = json!({
        "session_id":info.id,"session_path":dir,"run_id":info.run_id,"model":info.model,"turns":info.turns,
        "tool_calls":info.tool_calls,"busy":busy,"running":running,"stale":stale,
        "state":if stale{"interrupted"}else{recorded}
    });
    if running
        && info.run_id.is_some()
        && let Some(bytes) = read(&dir.join("run.json"))?
    {
        let snapshot: Value = serde_json::from_slice(&bytes).context(Failure::Corrupt)?;
        if snapshot["session_id"] == info.id
            && snapshot["run_id"].as_str() == info.run_id.as_deref()
        {
            // Both counters are monotonic. A model call can update the snapshot
            // before metadata, while a tool start can update metadata first.
            for key in ["turns", "tool_calls"] {
                if snapshot[key].as_u64() > state[key].as_u64() {
                    state[key] = snapshot[key].clone();
                }
            }
            for key in [
                "state",
                "elapsed_ms",
                "idle_ms",
                "current_tool",
                "request_id",
                "pid",
                "seq",
                "updated_at",
                "last_activity_at",
                "queued",
            ] {
                state[key] = snapshot[key].clone();
            }
        }
    }
    Ok(state)
}
#[derive(Debug, Clone, Copy)]
pub enum Failure {
    Corrupt,
    Recovery,
    MissingLog,
    CorruptLog,
    Storage,
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Corrupt => "invalid session data",
            Self::Recovery => "session recovery failed",
            Self::MissingLog => "event log not found",
            Self::CorruptLog => "invalid event log",
            Self::Storage => "session storage error",
        })
    }
}
impl std::error::Error for Failure {}
fn session_failure(err: anyhow::Error) -> anyhow::Error {
    if err.is::<Failure>() {
        return err;
    }
    let kind = if err.downcast_ref::<std::io::Error>().is_some_and(|e| {
        !matches!(
            e.kind(),
            ErrorKind::InvalidData | ErrorKind::UnexpectedEof | ErrorKind::NotFound
        )
    }) {
        Failure::Storage
    } else {
        Failure::Corrupt
    };
    err.context(kind)
}
pub fn replay(id: &str, run: &str, after: u64) -> Result<()> {
    ensure!(
        run.len() == 32 && run.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid run id"
    );
    let dir = find(id, false)?;
    let path = dir.join(format!("events-{run}.jsonl"));
    let file = crate::platform::private_file()
        .read(true)
        .open(path)
        .map_err(|e| {
            let kind = if e.kind() == ErrorKind::NotFound {
                Failure::MissingLog
            } else {
                Failure::Storage
            };
            anyhow::Error::new(e).context(kind)
        })?;
    ensure!(file.metadata()?.is_file(), Failure::CorruptLog);
    let mut input = BufReader::new(file);
    let mut previous = 0;
    let mut truncated = false;
    let mut finished = false;
    let mut out = std::io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        input
            .read_until(b'\n', &mut line)
            .context(Failure::Storage)?;
        if line.last() != Some(&b'\n') {
            break;
        }
        let event: Value = serde_json::from_slice(&line).context(Failure::CorruptLog)?;
        let seq = event["seq"].as_u64().context(Failure::CorruptLog)?;
        ensure!(
            event["schema"] == 2
                && event["type"].is_string()
                && !finished
                && seq > previous
                && if truncated {
                    event["type"] == "result" && event["event_log_truncated"] == true
                } else {
                    seq == previous + 1 && event["event_log_truncated"] != true
                }
                && event["run_id"] == run
                && event["session_id"].as_str() == dir.file_name().and_then(|n| n.to_str()),
            Failure::CorruptLog
        );
        truncated = event["type"] == "event_log_truncated";
        finished = event["type"] == "result";
        previous = seq;
        if seq > after {
            out.write_all(&line)?;
        }
    }
    Ok(())
}
fn lock(dir: &Path) -> Result<File> {
    try_lock(dir)?.with_context(|| format!(
        "session in use: {}. Wait for the other process to finish or type /exit in the original terminal, then retry.",
        dir.display()
    ))
}

pub(crate) fn try_lock(dir: &Path) -> Result<Option<File>> {
    #[cfg(windows)]
    let file = crate::platform::private_file()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(".session.lock"))?;
    #[cfg(unix)]
    let file = crate::platform::private_file()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(dir)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(err)) => {
            Err(err).with_context(|| format!("cannot lock session: {}", dir.display()))
        }
    }
}

// The session moves first on removal and last on restore. While the records
// are split, the goal cannot run and GC must keep the session.
pub(crate) fn trash_goal(goal: &Path, id: &str, sid: &str) -> Result<()> {
    let source = root(false)?.join(sid);
    let target = root(true)?.join(sid);
    let staged = !source.try_exists()?;
    let dir = if staged { &target } else { &source };
    ensure!(dir.symlink_metadata()?.is_dir(), "invalid goal session");
    let _guard = lock(dir)?;
    let info = Info::load(dir)?;
    ensure!(
        info.id == sid && info.goal_id.as_deref() == Some(id),
        "goal session mismatch"
    );
    write(&dir.join("trashed_at"), Utc::now().to_rfc3339().as_bytes())?;
    if !staged {
        move_dir(&source, &target)?;
    }
    if let Err(e) = move_dir(goal, &target.join(id)) {
        move_dir(&target, &source).context("partial removal; retry goal rm")?;
        return Err(e);
    }
    Ok(())
}

pub fn restore(id: &str) -> Result<()> {
    let source = find(id, true)?;
    let _guard = lock(&source)?;
    let info = Info::load(&source)?;
    let target = root(false)?.join(&info.id);
    if let Some(id) = &info.goal_id {
        ensure!(
            valid_id(id) && !target.try_exists()?,
            "invalid goal or session already exists"
        );
        let archived = source.join(id);
        let active = crate::agent::goal::root()?.join(id);
        let dir = if archived.try_exists()? {
            &archived
        } else {
            &active
        };
        ensure!(dir.symlink_metadata()?.is_dir(), "invalid goal directory");
        let _goal = lock(dir)?;
        let state = crate::agent::goal::State::load(dir)?;
        ensure!(state.session_id == info.id, "goal session mismatch");
        if dir == &archived {
            move_dir(&archived, &active)?;
        }
        return move_dir(&source, &target).context("partial restore; retry sessions restore");
    }
    move_dir(&source, &target)
}

fn move_dir(source: &Path, target: &Path) -> Result<()> {
    ensure!(
        matches!(target.symlink_metadata(),Err(e) if e.kind()==ErrorKind::NotFound),
        "destination exists or is inaccessible"
    );
    fs::rename(source, target)?;
    Ok(())
}

pub struct Session {
    pub info: Info,
    pub transcript: Transcript,
    _lock: File,
    reservation: Option<tempfile::TempDir>,
    start_notified: bool,
}

pub(crate) fn image_message((id, url): (String, String)) -> Value {
    json!({"type":"message","role":"user","source":"view_image","content":[
        {"type":"input_text","text":format!("[harness] view_image result for {id}")},
        {"type":"input_image","image_url":url}
    ]})
}
impl Session {
    // An idle prompt has an ID and a lock, but no saved files until it is used.
    pub fn reserve(interactive: bool) -> Result<Self> {
        let tmp = tempfile::Builder::new()
            .prefix("")
            .rand_bytes(10)
            .tempdir_in(root(false)?)?;
        let dir = tmp.path();
        let id = dir
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid session name")?;
        let mut info = Info::new(id.to_owned())?;
        info.interactive = Some(interactive);
        Ok(Self {
            info,
            transcript: Transcript::new(dir),
            _lock: lock(dir)?,
            reservation: Some(tmp),
            start_notified: false,
        })
    }

    // The idle prompt owns the session before the first message creates an agent.
    pub async fn notify_start(&mut self, hooks: Option<&crate::extensions::Hooks>) -> Result<()> {
        if self.start_notified {
            return Ok(());
        }
        let hooks = match hooks {
            Some(hooks) => hooks,
            None => &crate::config::hooks()?,
        };
        let payload = json!({
            "event": "on_session_start", "session": self.info.id, "cwd": env::current_dir()?
        });
        self.start_notified = true;
        crate::extensions::notify(&hooks.on_session_start, payload).await;
        Ok(())
    }

    pub fn reserved(&self) -> bool {
        self.reservation.is_some()
    }

    fn keep(&mut self) {
        if let Some(dir) = self.reservation.take() {
            let _ = dir.keep();
        }
    }

    pub fn initialize(&mut self) -> Result<()> {
        if self.reservation.is_some() {
            self.transcript.append(vec![])?;
            self.save_info()?;
            self.keep();
        }
        Ok(())
    }

    pub fn open(id: &str) -> Result<Self> {
        let dir = find(id, false)?;
        let guard = lock(&dir)?;
        Self::load_locked(&dir, guard, false)
    }

    pub fn latest(
        interactive: bool,
        preferred: Option<&str>,
        skip_busy: bool,
    ) -> Result<(Option<Self>, bool)> {
        let mut rows = list(false, false)?;
        rows.retain(|row| row.goal_id.is_none());
        if interactive {
            rows.retain(|row| row.interactive != Some(false));
        }
        if let Some(id) = preferred {
            rows.sort_by_key(|row| row.id != id);
        }
        let mut skipped = false;
        let root = root(false)?;
        for row in rows {
            let dir = root.join(row.id);
            // Keep the winning lock through load; never probe and then reopen by ID.
            let guard = if skip_busy {
                let Some(guard) = try_lock(&dir)? else {
                    skipped = true;
                    continue;
                };
                guard
            } else {
                lock(&dir)?
            };
            return Ok((Some(Self::load_locked(&dir, guard, false)?), skipped));
        }
        Ok((None, skipped))
    }

    // Build a replacement under the same lease. A failed reload leaves the owner intact.
    pub fn reopen(&self) -> Result<Self> {
        Self::load_locked(
            &self.transcript.dir,
            self._lock.try_clone()?,
            self.start_notified,
        )
    }

    fn load_locked(dir: &Path, guard: File, start_notified: bool) -> Result<Self> {
        let info = Info::load(dir).map_err(session_failure)?;
        let transcript = Transcript::open(dir).map_err(session_failure)?;
        Ok(Self {
            info,
            transcript,
            _lock: guard,
            reservation: None,
            start_notified,
        })
    }

    pub fn trash(&self) -> Result<()> {
        self.check_standalone()?;
        write(
            &self.transcript.dir.join("trashed_at"),
            Utc::now().to_rfc3339().as_bytes(),
        )?;
        move_dir(&self.transcript.dir, &root(true)?.join(&self.info.id))
    }

    pub fn check_standalone(&self) -> Result<()> {
        if let Some(id) = &self.info.goal_id {
            anyhow::bail!("session belongs to goal {id}; use novi goal resume {id}");
        }
        Ok(())
    }

    pub fn check_cwd(&self) -> Result<()> {
        if let Some(cwd) = &self.info.cwd {
            ensure!(
                env::current_dir()? == *cwd,
                "resume this session from {}",
                cwd.display()
            );
        }
        Ok(())
    }

    pub fn save_info(&self) -> Result<()> {
        self.info.save(&self.transcript.dir)
    }

    pub fn rename(&mut self, name: &str) -> Result<()> {
        let name = title(name);
        ensure!(!name.is_empty(), "empty session title");
        self.info.title = name;
        self.save_info()
    }

    pub fn record_edit(&mut self, note: &str) -> Result<()> {
        self.info.context_edits = self.info.context_edits.saturating_add(1);
        self.event("context_edit", note);
        self.save_info()
    }

    pub fn fork(&self, config: Option<&crate::config::Config>) -> Result<Self> {
        self.check_standalone()?;
        let mut branch = Self::reserve(false)?;
        branch.info = Info {
            id: branch.info.id,
            created_at: branch.info.created_at,
            updated_at: branch.info.updated_at,
            parent: Some(self.info.id.clone()),
            run_cost: Default::default(),
            status: None,
            run_id: None,
            title: if self.info.title.is_empty() {
                String::new()
            } else {
                format!("{} (branch)", self.info.title)
            },
            ..self.info.clone()
        };
        branch.transcript.copy_from(&self.transcript)?;
        crate::attachments::copy(&self.transcript.dir, &branch.transcript.dir)?;
        for name in ["history.jsonl", "pending.json"] {
            if let Some(bytes) = read(&self.transcript.dir.join(name))? {
                write(&branch.transcript.dir.join(name), &bytes)?;
            }
        }
        self.visit_history(|item| {
            if let Some(name) = item["output_file"].as_str()
                && let Some(text) = crate::bash::capture(&self.transcript.dir, name)
                && let Err(e) = write(&branch.transcript.dir.join(name), text.as_bytes())
            {
                crate::tui::line!("novi: branch kept the journal excerpt: {e}");
            }
        })?;
        if let Some(cfg) = config {
            branch.info.remember(cfg);
        }
        branch.save_info()?;
        branch.keep();
        Ok(branch)
    }

    pub fn checkpoint(
        &self,
        items: &[Value],
        images: &[(String, String)],
        running: Option<&str>,
    ) -> Result<()> {
        #[derive(Serialize)]
        struct Pending<'a> {
            items: &'a [Value],
            images: &'a [(String, String)],
            running: Option<&'a str>,
            journal_start: u64,
        }
        let journal_start = self.journal()?.metadata()?.len();
        write(
            &self.transcript.dir.join("pending.json"),
            &serde_json::to_vec(&Pending {
                items,
                images,
                running,
                journal_start,
            })?,
        )
    }

    pub fn finish_tools(&self) -> Result<()> {
        fs::remove_file(self.transcript.dir.join("pending.json"))?;
        Ok(())
    }

    // A process may have stopped before reporting the result of a side effect.
    // Never infer success or retry; close each outstanding call with a marker.
    pub fn recover(&mut self) -> Result<()> {
        let Some((items, logged)) = self.recovery_plan().map_err(session_failure)? else {
            return Ok(());
        };
        if !items.is_empty() {
            self.append_record(items, None, logged)
                .and_then(|()| self.save_info())
                .context(Failure::Recovery)?;
            crate::tui::line!("novi: recovered interrupted tools without running them again");
        }
        self.finish_tools().context(Failure::Recovery)
    }
    pub fn check_recovery(&self) -> Result<()> {
        self.recovery_plan().map_err(session_failure)?;
        self.visit_history(|_| {}).map_err(session_failure)?;
        ensure!(
            !self
                .transcript
                .items()
                .iter()
                .any(|item| item["content"].as_array().is_some_and(|parts| parts
                    .iter()
                    .any(|part| part["type"] == "input_image" && part.get("path").is_some()))),
            "local image paths require terminal confirmation"
        );
        Ok(())
    }
    // Shared read-only validation. An empty plan means only the checkpoint needs removing.
    fn recovery_plan(&self) -> Result<Option<(Vec<Value>, usize)>> {
        let Some(bytes) = read(&self.transcript.dir.join("pending.json"))? else {
            return Ok(None);
        };
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Pending {
            // Older checkpoints did not distinguish queued calls from started ones.
            Legacy(Vec<Value>),
            Batch {
                items: Vec<Value>,
                #[serde(default)]
                images: Vec<(String, String)>,
                running: Value,
                journal_start: Option<u64>,
            },
        }
        let (mut items, images, running, journal_start) = match serde_json::from_slice(&bytes)? {
            Pending::Legacy(items) => (items, vec![], None, None),
            Pending::Batch {
                items,
                images,
                running,
                journal_start,
            } => {
                ensure!(
                    running.is_null() || running.is_string(),
                    "invalid pending call"
                );
                (items, images, Some(running), journal_start)
            }
        };
        // The journal and both transcript copies must remain untouched on any
        // malformed batch. Results form a prefix of calls, never an arbitrary set.
        let mut calls = Vec::new();
        let mut seen = HashSet::new();
        let mut completed = 0;
        for item in &items {
            ensure!(item.get("source").is_none(), "unexpected checkpoint source");
            match item["type"].as_str() {
                Some("function_call") if completed == 0 => {
                    let id = item["call_id"]
                        .as_str()
                        .context("missing pending call ID")?;
                    ensure!(
                        !id.is_empty()
                            && seen.insert(id)
                            && item["name"].is_string()
                            && item["arguments"].is_string(),
                        "invalid pending call"
                    );
                    calls.push(id.to_owned());
                }
                Some("function_call_output") => {
                    ensure!(
                        item["call_id"].is_string()
                            && item["call_id"].as_str() == calls.get(completed).map(String::as_str)
                            && item["output"].is_string(),
                        "invalid pending output"
                    );
                    completed += 1;
                }
                Some("message") if completed == 0 => {
                    ensure!(
                        matches!(item["role"].as_str(), Some("assistant" | "user"))
                            && item["content"].as_array().is_some_and(|parts| {
                                parts
                                    .iter()
                                    .all(|p| p["type"].is_string() && p.get("path").is_none())
                            }),
                        "invalid pending message"
                    );
                }
                Some("reasoning") if completed == 0 && item["encrypted_content"].is_string() => {}
                _ => anyhow::bail!("invalid pending item"),
            }
        }
        ensure!(
            !calls.is_empty()
                && running
                    .as_ref()
                    .and_then(Value::as_str)
                    .is_none_or(|id| calls.get(completed).is_some_and(|next| next == id)),
            "invalid pending batch"
        );
        let mut image_ids = HashSet::new();
        ensure!(images.len() <= 8, "too many pending images");
        for (id, url) in &images {
            ensure!(
                image_ids.insert(id)
                    && calls[..completed].contains(id)
                    && items
                        .iter()
                        .any(|i| i["name"] == "view_image" && i["call_id"] == *id)
                    && crate::attachments::image_info(url).is_some_and(|(_, size)| size.is_some()),
                "invalid pending image"
            );
        }
        if !calls.iter().all(|id| {
            self.transcript
                .items()
                .iter()
                .any(|it| it["type"] == "function_call_output" && it["call_id"] == *id)
        }) {
            for id in &calls[completed..] {
                items.push(if running.as_ref().is_some_and(|active| active != id) {
                    json!({"type":"function_call_output","call_id":id,"output":"[not run; stopped before execution.]"})
                } else {
                    crate::transcript::unknown_result(id)
                });
            }
            let logged = self.logged_prefix(&items, journal_start)?;
            items.extend(images.into_iter().map(image_message));
            return Ok(Some((items, logged)));
        }
        Ok(Some((Vec::new(), 0)))
    }

    // The journal is written before the transcript. Only skip a matching prefix
    // of this batch, never discard earlier messages that happen to be identical.
    fn logged_prefix(&self, items: &[Value], start: Option<u64>) -> Result<usize> {
        let path = self.transcript.dir.join("history.jsonl");
        let mut journal = match crate::platform::private_file().read(true).open(path) {
            Err(e) if e.kind() == ErrorKind::NotFound && start.is_none() => return Ok(0),
            result => result?,
        };
        ensure!(journal.metadata()?.is_file(), "invalid journal");
        if let Some(offset) = start {
            ensure!(
                journal.metadata()?.len() >= offset,
                "history shortened during tool batch"
            );
            journal.seek(SeekFrom::Start(offset))?;
        }
        let expected: Vec<_> = items.iter().filter_map(journal_entry).collect();
        let mut tail = VecDeque::new();
        for line in BufReader::new(journal).lines() {
            let mut row: Value = serde_json::from_str(&line?).context("invalid history.jsonl")?;
            if row["type"] == "view_image" {
                continue;
            }
            if let Some(obj) = row.as_object_mut() {
                obj.remove("recorded_at");
            }
            tail.push_back(row);
            // Checkpoints saved before journal_start only have the journal tail.
            if start.is_none() && tail.len() > expected.len() {
                tail.pop_front();
            }
        }
        while !tail.is_empty() && !expected.starts_with(tail.make_contiguous()) {
            ensure!(start.is_none(), "history changed during tool batch");
            tail.pop_front();
        }
        Ok(tail.len())
    }

    pub fn start(
        &mut self,
        service: &crate::model::Model,
        input: &crate::agent::TaskInput<'_>,
        context: Option<&str>,
        on_saved: impl FnOnce() -> std::io::Result<()>,
    ) -> Result<()> {
        let model = &service.config.model;
        self.check_cwd()?;
        // Seed old totals before changing either the model or the timestamp.
        // Forks inherit their parent's totals but never its usage ledger.
        let ledger = self.transcript.dir.join("usage.jsonl");
        if self.info.parent.is_none()
            && (self.info.input_tokens != 0 || self.info.output_tokens != 0)
            && matches!(ledger.symlink_metadata(),Err(e) if e.kind()==ErrorKind::NotFound)
        {
            let mut file = crate::platform::private_file()
                .write(true)
                .create_new(true)
                .open(ledger)?;
            writeln!(file, "{}", serde_json::to_string(&self.info.aggregate())?)?;
        }
        self.info.cwd = Some(env::current_dir()?);
        let task = service.redact(input.text.to_owned());
        if self.info.title.is_empty() {
            self.info.title = title(&task);
        }
        if !self.info.model.is_empty() && self.info.model != *model {
            self.transcript.drop_reasoning();
            self.info.clear_context_usage();
        }
        self.info.model = model.to_owned();
        self.info.remember(&service.config);
        let mut item = message("user", &task);
        let parts = item["content"]
            .as_array_mut()
            .context("invalid user message")?;
        for (url, _) in &input.images {
            let url = crate::tui::fit_image(url, service.config.image_limit)?;
            parts.push(json!({"type":"input_image","image_url":url}));
        }
        let entry = if input.queued || input.shared_shell || !input.images.is_empty() {
            let mut entry =
                crate::attachments::journal(&self.transcript.dir, &item, input, service)?;
            if input.shared_shell {
                entry["input_history"] = json!("");
                entry["source"] = json!("shell");
            } else if input.queued {
                entry["source"] = json!("queue");
            }
            Some(entry)
        } else {
            context.map(|_| item.clone())
        };
        // The local journal, input history and title only need the original task.
        if let Some(context) = context {
            item["content"][0]["text"] = service.redact(format!("{context}{task}")).into();
        }
        self.append_record(vec![item], entry, 0)?;
        // Once the transcript is committed, a later metadata error must not
        // cause the controller to retry the same message on resume.
        let delivery = on_saved();
        self.save_info()?;
        Ok(delivery?)
    }

    pub fn append(&mut self, items: Vec<Value>) -> Result<()> {
        self.append_record(items, None, 0)?;
        self.save_info()
    }
    fn append_record(
        &mut self,
        mut items: Vec<Value>,
        entry: Option<Value>,
        mut logged: usize,
    ) -> Result<()> {
        let mut journal = self.journal()?;
        for item in &mut items {
            if item["source"] == "view_image" {
                // Use the attachment store for exports, without recording a synthetic user prompt.
                let url = item["content"][1]["image_url"]
                    .as_str()
                    .context("missing tool image")?;
                let name = crate::attachments::snapshot(&self.transcript.dir, url)?;
                let label = crate::attachments::describe(url);
                record(
                    &mut journal,
                    &json!({"type":"view_image","note":format!("Viewed image · {label}"),
                    "content":[{"type":"input_image","snapshot":name,"label":label}]}),
                )?;
            } else if logged > 0 && journal_entry(item).is_some() {
                logged -= 1;
            } else {
                record(&mut journal, entry.as_ref().unwrap_or(item))?;
            }
            if item["role"] == "user"
                && let Some(obj) = item.as_object_mut()
            {
                obj.remove("source");
            }
            // Local output references may survive a pending batch recovery but
            // must never appear in the API transcript.
            if item["type"] == "function_call_output"
                && let Some(obj) = item.as_object_mut()
            {
                obj.remove("output_file");
            }
        }
        self.transcript.append(items)?;
        self.info.updated_at = Utc::now();
        Ok(())
    }

    fn journal(&self) -> Result<File> {
        let path = self.transcript.dir.join("history.jsonl");
        let mut journal = crate::platform::private_file()
            .append(true)
            .create(true)
            .open(&path)?;
        ensure!(journal.metadata()?.is_file(), "invalid journal");
        if journal.metadata()?.len() == 0 {
            for item in self.transcript.items() {
                record(&mut journal, item)?;
            }
        }
        Ok(journal)
    }
    // Local events never enter the editable transcript or the next model request.
    pub fn event(&self, kind: &str, note: &str) {
        if let Err(err) = self
            .journal()
            .and_then(|mut file| record(&mut file, &json!({"type":kind,"note":note})))
        {
            crate::tui::line!("novi: could not record {kind}: {err}");
        }
    }
    pub fn visit_history(&self, mut visit: impl FnMut(&Value)) -> Result<()> {
        if !visit_journal(&self.transcript.dir, &mut visit)? {
            self.transcript.items().iter().for_each(visit);
        }
        Ok(())
    }

    // The model can prune calls from its context, not from our execution history.
    pub fn seen_calls(&self) -> Result<HashSet<String>> {
        let mut seen = HashSet::new();
        let mut collect = |item: &Value| {
            if let Some(id) = item["call_id"].as_str() {
                seen.insert(id.to_owned());
            }
        };
        self.visit_history(&mut collect).map_err(session_failure)?;
        self.transcript.items().iter().for_each(collect);
        Ok(seen)
    }

    pub fn markdown(&self) -> Result<String> {
        let mut out = format!(
            "# {}\n\nSession `{}` · {} turns\n\n",
            self.info.title, self.info.id, self.info.turns
        );
        self.visit_history(|item| render(&mut out, item))?;
        Ok(out)
    }
}

fn visit_journal(dir: &Path, mut visit: impl FnMut(&Value)) -> Result<bool> {
    let path = dir.join("history.jsonl");
    let file = match crate::platform::private_file().read(true).open(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    ensure!(file.metadata()?.is_file(), "invalid journal");
    for line in BufReader::new(file).lines() {
        visit(&serde_json::from_str(&line?).context("invalid history.jsonl")?);
    }
    Ok(true)
}

// The active session already owns its lock. A local copy command can read
// completed records between polls without reopening a second writer.
pub fn replies(info: &Info) -> Result<Vec<String>> {
    let dir = find(&info.id, false)?;
    let mut replies = Vec::new();
    let mut collect = |item: &Value| {
        if item["role"] == "assistant" {
            let reply = text(item);
            if !reply.trim().is_empty() {
                replies.push(reply);
            }
        }
    };
    if !visit_journal(&dir, &mut collect)? {
        Transcript::open(&dir)?.items().iter().for_each(collect);
    }
    Ok(replies)
}

fn journal_entry(item: &Value) -> Option<Value> {
    if item["type"] == "reasoning" || item["role"] == "developer" {
        return None;
    }
    let mut entry = item.clone();
    if let Some(map) = entry.as_object_mut() {
        for k in [
            "reasoning_content",
            "reasoning_details",
            "encrypted_content",
            "signature",
            "recorded_at",
        ] {
            map.remove(k);
        }
    }
    Some(entry)
}

fn record(file: &mut File, item: &Value) -> Result<()> {
    if let Some(mut entry) = journal_entry(item) {
        if entry.is_object() {
            entry["recorded_at"] =
                json!(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        }
        let mut line = serde_json::to_vec(&entry)?;
        line.push(b'\n');
        file.write_all(&line)?;
    }
    Ok(())
}

pub(crate) fn render(out: &mut String, item: &Value) {
    if matches!(
        item["type"].as_str(),
        Some(
            "summary"
                | "receipt"
                | "view_image"
                | "context_edit"
                | "tool_result_repair"
                | "reasoning_strip"
                | "image_strip"
                | "compaction"
                | "compaction_failed"
        )
    ) {
        if let Some(note) = item["note"].as_str() {
            out.push_str(&format!("> {}\n\n", crate::style::single(note)));
        }
    } else if matches!(item["role"].as_str(), Some("user" | "assistant")) {
        let role = if item["role"] == "user" {
            match item["source"].as_str() {
                Some("queue") => "You · queued",
                Some("shell") => "You · shared command",
                _ => "You",
            }
        } else {
            "novi"
        };
        out.push_str(&format!("## {role}\n\n{}\n\n", text(item).trim()));
    } else if item["type"] == "function_call" {
        let display = crate::agent::tools::ToolDisplay::new(item, None);
        out.push_str(&format!(
            "````{}\n{}\n````\n\n",
            if item["name"] == "bash" {
                "bash"
            } else {
                "text"
            },
            display.command
        ));
    } else if let Some(output) = item["output"].as_str() {
        out.push_str(&format!("````text\n{output}\n````\n\n"));
    }
}

// Keep tab affinity local, separate from the session metadata and forked history.
pub fn terminal_history() -> Result<Option<(PathBuf, Option<String>)>> {
    use sha2::{Digest, Sha256};
    let tab = [
        "TMUX_PANE",
        "WEZTERM_PANE",
        "ITERM_SESSION_ID",
        "TERM_SESSION_ID",
        "WT_SESSION",
    ]
    .into_iter()
    .find_map(|key| {
        let id = env::var(key).ok()?;
        (!id.is_empty()).then(|| format!("{key}:{id}"))
    });
    #[cfg(unix)]
    let tab = tab.or_else(|| {
        let tty = nix::unistd::ttyname(std::io::stdin()).ok()?;
        Some(format!("{}:{}", tty.display(), nix::unistd::getppid()))
    });
    let Some(tab) = tab else { return Ok(None) };
    let key = Sha256::new()
        .chain_update(env::current_dir()?.as_os_str().as_encoded_bytes())
        .chain_update([0])
        .chain_update(tab)
        .finalize();
    let path = directory(home()?.join("terminals"))?.join(format!("{key:x}"));
    let last = read(&path)?.and_then(|bytes| String::from_utf8(bytes).ok());
    Ok(Some((path, last)))
}

// Keep local commands separate from the API journal. A bounded file per cwd
// avoids storing cross-project entries in the active project's history.
fn inputs_path(cwd: &Path) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    Ok(directory(home()?.join("inputs"))?.join(format!(
        "{:x}.json",
        Sha256::digest(cwd.as_os_str().as_encoded_bytes())
    )))
}
fn inputs(path: &Path) -> Result<Vec<String>> {
    let Some(bytes) = read(path)? else {
        return Ok(vec![]);
    };
    let values: Vec<String> = serde_json::from_slice(&bytes)?;
    ensure!(values.len() <= 300, "invalid input history");
    Ok(values
        .into_iter()
        .filter(|s| {
            s.len() <= 65536
                && !s.trim_start().starts_with("!!")
                && !s.trim_start().starts_with("/login")
                && !s.trim_start().starts_with("/logout")
        })
        .map(|s| crate::style::clean(&s))
        .collect())
}
pub fn remember_input(text: &str) -> Result<()> {
    let trimmed = text.trim_start();
    if trimmed.is_empty()
        || text.len() > 65536
        || trimmed.starts_with("!!")
        || trimmed.starts_with("/login")
        || trimmed.starts_with("/logout")
        || trimmed.starts_with("/remote")
        || matches!(trimmed, "/quit" | "/exit")
        || crate::bash::redact_output(text) != text
    {
        return Ok(());
    }
    for (key, value) in env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if ["KEY", "TOKEN", "SECRET", "PASSWORD"]
            .iter()
            .any(|s| name.contains(s))
            && let Some(v) = value.to_str()
            && !v.is_empty()
            && text.contains(v)
        {
            return Ok(());
        }
    }
    let path = inputs_path(&env::current_dir()?)?;
    let guard = crate::platform::private_file()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    guard.try_lock()?;
    let mut history = inputs(&path)?;
    history.retain(|s| s != text);
    history.push(text.into());
    history.drain(..history.len().saturating_sub(300));
    write(&path, &serde_json::to_vec(&history)?)
}
// Read user journals in project order. Other folders are opt-in.
pub fn input_history(all: bool) -> Result<Vec<String>> {
    let mut history = Vec::new();
    let cwd = env::current_dir()?;
    let mut loaded = HashSet::new();
    let mut load = |dir: &Path, history: &mut Vec<String>| {
        if loaded.insert(dir.to_path_buf())
            && let Ok(lines) = inputs_path(dir).and_then(|p| inputs(&p))
        {
            for text in lines.into_iter().rev() {
                if !history.contains(&text) && history.len() < 300 {
                    history.push(text);
                }
            }
        }
    };
    load(&cwd, &mut history);
    let mut rows = list(all, false)?;
    rows.sort_by_key(|r| r.cwd.as_ref() != Some(&cwd));
    for row in rows.into_iter().take(100) {
        if let Some(dir) = &row.cwd {
            load(dir, &mut history);
        }
        if history.len() >= 300 {
            break;
        }
        let path = root(false)?.join(row.id).join("history.jsonl");
        let Ok(file) = crate::platform::private_file().read(true).open(path) else {
            continue;
        };
        if !file.metadata()?.is_file() {
            continue;
        }
        let mut batch = vec![];
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if line.len() <= 128000
                && let Ok(item) = serde_json::from_str::<Value>(&line)
                && item["role"] == "user"
            {
                let s = crate::style::clean(
                    &item["input_history"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| text(&item)),
                );
                // Recalling a message must not turn it into a local command.
                if !s.is_empty()
                    && s.len() <= 65536
                    && !s.trim_start().starts_with(['!', '/'])
                    && !s.starts_with("I ran this command myself:")
                {
                    batch.push(s);
                }
            }
        }
        for s in batch.into_iter().rev() {
            if !history.contains(&s) {
                history.push(s);
                if history.len() == 300 {
                    break;
                }
            }
        }
        if history.len() == 300 {
            break;
        }
    }
    history.reverse();
    Ok(history)
}

/// Only purge explicitly trashed sessions with a known trash time. Directory
/// mtimes alone are unsafe: renaming an old session doesn't reset its mtime.
pub fn gc(days: u32, apply: bool) -> Result<()> {
    let min_age = std::time::Duration::from_secs(u64::from(days) * 86400);
    let old = |path: &Path| -> bool {
        path.symlink_metadata().is_ok_and(|m| {
            m.is_file()
                && m.modified()
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age >= min_age)
        })
    };
    let mut count = 0;
    for trash in [false, true] {
        for dir in dirs(trash)? {
            let Ok(_guard) = lock(&dir) else { continue };
            if !dir.symlink_metadata()?.is_dir() {
                continue;
            }
            let Ok(info) = Info::load(&dir) else { continue };
            if trash {
                if !old(&dir.join("trashed_at"))
                    || info.goal_id.as_ref().is_some_and(|id| {
                        !valid_id(id) || !dir.join(id).symlink_metadata().is_ok_and(|m| m.is_dir())
                    })
                {
                    continue;
                }
                println!("trash/{}", info.id);
                count += 1;
                if apply {
                    fs::remove_dir_all(&dir)?;
                    let trace = home()?.join(format!("trace-{}.jsonl", info.id));
                    if trace.symlink_metadata().is_ok_and(|m| m.is_file()) {
                        fs::remove_file(trace)?;
                    }
                }
            } else {
                for entry in fs::read_dir(&dir)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with("output-") && name.ends_with(".txt") && old(&entry.path()) {
                        println!("sessions/{}/{}", info.id, crate::style::single(&name));
                        count += 1;
                        if apply {
                            fs::remove_file(entry.path())?;
                        }
                    }
                }
            }
        }
    }
    for entry in fs::read_dir(home()?)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let scoped = name
            .strip_prefix("models-")
            .and_then(|n| n.strip_suffix(".json"))
            .is_some_and(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()));
        if (scoped || name == "models.json") && old(&entry.path()) {
            count += 1;
            println!("{name}");
            if apply {
                fs::remove_file(entry.path())?;
            }
        }
    }
    println!(
        "{} · {count} entries",
        if apply {
            "Removed"
        } else {
            "Dry run · use --apply to permanently delete"
        }
    );
    Ok(())
}
