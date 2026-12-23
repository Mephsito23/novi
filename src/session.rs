//! A session owns its directory lock, metadata, editable transcript and export history.
use crate::transcript::{Transcript, message};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::{
    collections::HashSet,
    env,
    fs::{self, File},
    io::{BufRead, BufReader, ErrorKind, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Serialize, Deserialize)]
pub struct Info {
    pub id: String,
    pub cwd: Option<PathBuf>,
    pub title: String,
    pub model: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub turns: u64,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub context_edits: u64,
    pub input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_context_tokens: Option<u64>,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_usage: Option<crate::compaction::Usage>,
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
            cwd: Some(env::current_dir()?),
            title: String::new(),
            model: String::new(),
            created_at: now,
            updated_at: now,
            turns: 0,
            tool_calls: 0,
            context_edits: 0,
            input_tokens: 0,
            last_context_tokens: None,
            cached_tokens: 0,
            output_tokens: 0,
            cost_usd: Some(0.),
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
            let meta: Self = serde_json::from_slice(&bytes)?;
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
        meta.cost_usd = None;
        Ok(meta)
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
            self.turns,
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
            paths.push(entry.path());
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

fn lock(dir: &Path) -> Result<File> {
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
    file.try_lock()
        .with_context(|| format!("session in use: {}", dir.display()))?;
    Ok(file)
}

pub fn restore(id: &str) -> Result<()> {
    let source = find(id, true)?;
    let _guard = lock(&source)?;
    let info = Info::load(&source)?;
    move_dir(&source, &root(false)?.join(info.id))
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
}

impl Session {
    pub fn new() -> Result<Self> {
        let tmp = tempfile::Builder::new()
            .prefix("")
            .rand_bytes(10)
            .tempdir_in(root(false)?)?;
        let dir = tmp.path();
        let id = dir
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid session name")?;
        let session = Self {
            info: Info::new(id.to_owned())?,
            transcript: Transcript::new(dir),
            _lock: lock(dir)?,
        };
        let _ = tmp.keep();
        Ok(session)
    }

    pub fn open(id: &str) -> Result<Self> {
        let dir = find(id, false)?;
        let guard = lock(&dir)?;
        let info = Info::load(&dir)?;
        let transcript = Transcript::open(&dir)?;
        Ok(Self {
            info,
            transcript,
            _lock: guard,
        })
    }

    pub fn trash(&self) -> Result<()> {
        write(
            &self.transcript.dir.join("trashed_at"),
            Utc::now().to_rfc3339().as_bytes(),
        )?;
        move_dir(&self.transcript.dir, &root(true)?.join(&self.info.id))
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
        write(
            &self.transcript.dir.join("session.json"),
            &serde_json::to_vec_pretty(&self.info)?,
        )
    }

    pub fn rename(&mut self, name: &str) -> Result<()> {
        let name = title(name);
        ensure!(!name.is_empty(), "empty session title");
        self.info.title = name;
        self.save_info()
    }

    pub fn fork(&self) -> Result<Self> {
        let mut branch = Self::new()?;
        branch.info = Info {
            id: branch.info.id,
            created_at: branch.info.created_at,
            updated_at: branch.info.updated_at,
            parent: Some(self.info.id.clone()),
            title: format!("{} (branch)", self.info.title),
            ..self.info.clone()
        };
        branch.transcript.copy_from(&self.transcript)?;
        crate::attachments::copy(&self.transcript.dir, &branch.transcript.dir)?;
        for name in ["history.jsonl", "pending.json"] {
            if let Some(bytes) = read(&self.transcript.dir.join(name))? {
                write(&branch.transcript.dir.join(name), &bytes)?;
            }
        }
        branch.save_info()?;
        Ok(branch)
    }

    pub fn checkpoint(&self, items: &[Value]) -> Result<()> {
        write(
            &self.transcript.dir.join("pending.json"),
            &serde_json::to_vec(items)?,
        )
    }

    pub fn finish_tools(&self) -> Result<()> {
        fs::remove_file(self.transcript.dir.join("pending.json"))?;
        Ok(())
    }

    // A process may have stopped before reporting the result of a side effect.
    // Never infer success or retry; close each outstanding call with a marker.
    pub fn recover(&mut self) -> Result<()> {
        let Some(bytes) = read(&self.transcript.dir.join("pending.json"))? else {
            return Ok(());
        };
        let mut items: Vec<Value> = serde_json::from_slice(&bytes)?;
        let calls: Vec<_> = items
            .iter()
            .filter(|item| item["type"] == "function_call")
            .filter_map(|item| item["call_id"].as_str().map(str::to_owned))
            .collect();
        if !calls.iter().all(|id| {
            self.transcript
                .items()
                .iter()
                .any(|it| it["type"] == "function_call_output" && it["call_id"] == *id)
        }) {
            for id in calls {
                if !items
                    .iter()
                    .any(|item| item["type"] == "function_call_output" && item["call_id"] == id)
                {
                    items.push(json!({"type":"function_call_output","call_id":id,"output":"[interrupted; result unknown. Check effects before retrying.]"}));
                }
            }
            self.append(items)?;
            crate::tui::line!("novi: recovered interrupted tools without running them again");
        }
        self.finish_tools()
    }

    pub fn start(
        &mut self,
        task: &str,
        service: &crate::model::Model,
        draft: &crate::tui::Draft,
    ) -> Result<()> {
        let model = &service.config.model;
        self.check_cwd()?;
        self.info.cwd = Some(env::current_dir()?);
        if self.info.title.is_empty() {
            self.info.title = title(task);
        }
        if !self.info.model.is_empty() && self.info.model != *model {
            self.transcript.drop_reasoning();
            self.info.last_context_tokens = None;
        }
        self.info.model = model.to_owned();
        let mut item = message("user", task);
        let parts = item["content"]
            .as_array_mut()
            .context("invalid user message")?;
        for url in draft.images() {
            let url = crate::tui::fit_image(url, service.config.image_limit)?;
            parts.push(json!({"type":"input_image","image_url":url}));
        }
        if draft.images().next().is_some() {
            let entry = crate::attachments::journal(&self.transcript.dir, &item, draft, service)?;
            self.append_record(vec![item], Some(entry))
        } else {
            self.append(vec![item])
        }
    }

    pub fn append(&mut self, items: Vec<Value>) -> Result<()> {
        self.append_record(items, None)
    }
    fn append_record(&mut self, items: Vec<Value>, entry: Option<Value>) -> Result<()> {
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
        for item in &items {
            record(&mut journal, entry.as_ref().unwrap_or(item))?;
        }
        self.transcript.append(items)?;
        self.info.updated_at = Utc::now();
        self.save_info()
    }

    // UI receipts are journal-only. They never enter the editable transcript.
    pub fn receipt(&self, note: &str) -> Result<()> {
        let mut journal = crate::platform::private_file()
            .append(true)
            .open(self.transcript.dir.join("history.jsonl"))?;
        ensure!(journal.metadata()?.is_file(), "invalid journal");
        record(
            &mut journal,
            &serde_json::json!({"type":"receipt","note":note}),
        )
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
        self.visit_history(&mut collect)?;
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

fn record(file: &mut File, item: &Value) -> Result<()> {
    if item["type"] != "reasoning" && item["role"] != "developer" {
        writeln!(file, "{}", item)?;
    }
    Ok(())
}

pub(crate) fn render(out: &mut String, item: &Value) {
    if item["type"] == "receipt" {
        if let Some(note) = item["note"].as_str() {
            out.push_str(&format!("> {}\n\n", crate::style::single(note)));
        }
    } else if matches!(item["role"].as_str(), Some("user" | "assistant")) {
        let role = if item["role"] == "user" {
            "You"
        } else {
            "novi"
        };
        out.push_str(&format!("## {role}\n\n{}\n\n", text(item).trim()));
    } else if item["type"] == "function_call" {
        let args = serde_json::from_str::<Value>(item["arguments"].as_str().unwrap_or_default())
            .unwrap_or_default();
        out.push_str(&format!(
            "````bash\n{}\n````\n\n",
            args["command"].as_str().unwrap_or("[invalid tool request]")
        ));
    } else if let Some(output) = item["output"].as_str() {
        out.push_str(&format!("````text\n{output}\n````\n\n"));
    }
}

// Read user journals in project order. Other folders are opt-in.
pub fn input_history(all: bool) -> Result<Vec<String>> {
    let mut history = Vec::new();
    let cwd = env::current_dir()?;
    let mut rows = list(all, false)?;
    rows.sort_by_key(|r| r.cwd.as_ref() != Some(&cwd));
    for row in rows.into_iter().take(100) {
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
                if !old(&dir.join("trashed_at")) {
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
    let cache = home()?.join("models.json");
    if old(&cache) {
        count += 1;
        println!("models.json");
        if apply {
            fs::remove_file(cache)?;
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
