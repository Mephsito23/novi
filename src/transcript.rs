use crate::{
    context::Size,
    session::{read, write},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

pub fn message(role: &str, text: &str) -> Value {
    json!({"type":"message", "role":role, "content":[{"type":"input_text", "text":text}]})
}

#[derive(Deserialize, Serialize, Default)]
struct History {
    items: Vec<Value>,
}

fn parse(bytes: &[u8]) -> Result<History> {
    let history: History = if bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'[') {
        History {
            items: serde_json::from_slice(bytes)?,
        }
    } else {
        serde_json::from_slice(bytes)?
    };
    ensure!(
        history.items.iter().all(Value::is_object),
        "expected a list of objects"
    );
    Ok(history)
}

pub struct Transcript {
    pub dir: PathBuf,
    history: History,
    saved: Vec<u8>,
    fallback: Option<History>,
    edit: Option<(Size, Size)>,
}

impl Transcript {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            history: History::default(),
            saved: Vec::new(),
            fallback: None,
            edit: None,
        }
    }

    pub fn open(dir: &Path) -> Result<Self> {
        let mut transcript = Self::new(dir);
        let bytes = read(&transcript.path())?.context("missing transcript.json")?;
        transcript.history =
            parse(&bytes).context("invalid transcript.json; original left untouched")?;
        if let Some(old) = read(&dir.join("last_good.json"))?
            && old != bytes
        {
            let saved = parse(&old).context("invalid last_good.json")?;
            transcript.edit = Some((
                Size::measure(&saved.items),
                Size::measure(&transcript.history.items),
            ));
            transcript.fallback = Some(saved);
        }
        transcript.saved = bytes;
        Ok(transcript)
    }

    pub fn copy_from(&mut self, src: &Self) -> Result<()> {
        self.history = parse(&src.saved)?;
        if let Some(old) = &src.fallback {
            self.fallback = Some(History {
                items: old.items.clone(),
            });
        }
        self.save()
    }

    pub fn drop_reasoning(&mut self) {
        for h in std::iter::once(&mut self.history).chain(self.fallback.iter_mut()) {
            h.items.retain(|item| item["type"] != "reasoning");
        }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("transcript.json")
    }
    pub fn items(&self) -> &[Value] {
        &self.history.items
    }

    // A transcript edit is data, never authorization to open a local file.
    // Resolve once, confirm the canonical target, then persist an inline snapshot.
    pub async fn attach_local_images(&mut self, limit: usize) -> Result<()> {
        let mut targets = vec![];
        for (i, item) in self.history.items.iter().enumerate() {
            let Some(parts) = item["content"].as_array() else {
                continue;
            };
            for (j, part) in parts.iter().enumerate() {
                if part["type"] != "input_image" || part.get("path").is_none() {
                    continue;
                }
                ensure!(
                    item["role"] == "user" && part["image_url"].is_null(),
                    "use input_image.path in a user message without image_url"
                );
                ensure!(
                    crate::tui::active(),
                    "local image paths require terminal confirmation"
                );
                ensure!(
                    targets.len() < 8
                        && parts.iter().filter(|p| p["type"] == "input_image").count() <= 8,
                    "too many local images"
                );
                let path = Path::new(part["path"].as_str().context("expected an image path")?)
                    .canonicalize()?;
                ensure!(
                    path.starts_with(std::env::current_dir()?.canonicalize()?) && path.is_file(),
                    "image must be a project file"
                );
                targets.push((i, j, path));
            }
        }
        if targets.is_empty() {
            return Ok(());
        }
        let mut images = vec![];
        for (i, j, path) in targets {
            let prompt = format!(
                "cwd: {:?}\nRead {path:?}, save a snapshot in this session and send it to the model? [y/N]",
                std::env::current_dir()?
            );
            ensure!(
                crate::tui::confirm(prompt).await?,
                "image denied; remove the path with /context to continue"
            );
            ensure!(path.canonicalize()? == path, "image target changed");
            images.push((i, j, crate::tui::project_image(&path, limit)?));
        }
        self.check_unchanged()?;
        for (i, j, url) in images {
            self.history.items[i]["content"][j] = json!({"type":"input_image","image_url":url});
        }
        self.save()
    }

    pub fn strip_rejected_images(&mut self) -> Result<bool> {
        let mut stripped = false;
        for item in &mut self.history.items {
            if let Some(parts) = item["content"].as_array_mut() {
                for part in parts {
                    if part["type"] == "input_image" {
                        *part = json!({"type":"input_text","text":"[Image omitted: the service rejected image input]"});
                        stripped = true;
                    }
                }
            }
        }
        if stripped {
            self.check_unchanged()?;
            self.save()?;
        }
        Ok(stripped)
    }
    fn save(&mut self) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.history)?;
        let good = self.dir.join("last_good.json");
        if let Some(old) = &self.fallback {
            write(&good, &serde_json::to_vec_pretty(old)?)?;
        } else {
            write(&good, &bytes)?;
        }
        write(&self.path(), &bytes)?;
        self.saved = bytes;
        Ok(())
    }

    // An edit replaces only the prefix on disk, never the new model or tool results.
    pub fn append(&mut self, tail: Vec<Value>) -> Result<()> {
        if !self.saved.is_empty() {
            let bytes = read(&self.path())?.context("missing transcript.json")?;
            if bytes != self.saved {
                match parse(&bytes) {
                    Ok(edited) => self.apply_edit(edited),
                    Err(_) => {
                        let path = self.backup_invalid(&bytes)?;
                        crate::tui::line!("invalid transcript edit saved to {}", path.display());
                        self.history.items.push(message("developer", "[harness] Invalid transcript.json edit ignored. Expected an object with an items array of objects."));
                    }
                }
            }
        }
        if let Some(old) = &mut self.fallback {
            old.items.extend_from_slice(&tail);
        }
        self.history.items.extend(tail);
        self.save()
    }

    fn apply_edit(&mut self, edited: History) {
        // Measure the replaced history before appending any new tool results.
        self.edit = Some((
            Size::measure(&self.history.items),
            Size::measure(&edited.items),
        ));
        let old = std::mem::replace(&mut self.history, edited);
        self.fallback.get_or_insert(old);
    }

    pub fn take_edit(&mut self) -> Option<(Size, Size)> {
        self.edit.take()
    }

    fn backup_invalid(&self, bytes: &[u8]) -> Result<PathBuf> {
        let mut backup = NamedTempFile::new_in(&self.dir)?;
        backup.write_all(bytes)?;
        Ok(backup.keep()?.1)
    }

    // Reload immediately for the meter. A valid edit stays byte-for-byte intact
    // until the next append and remains provisional until accepted by the API.
    pub fn refresh(&mut self) -> Result<bool> {
        let path = self.path();
        let bytes = read(&path)?.context("missing transcript.json")?;
        if bytes == self.saved {
            return Ok(false);
        }
        let edited = match parse(&bytes) {
            Ok(edited) => edited,
            Err(error) => {
                let backup = self.backup_invalid(&bytes)?;
                ensure!(
                    read(&path)?.as_ref() == Some(&bytes),
                    "transcript changed again; kept the new edit"
                );
                write(&path, &self.saved)?;
                return Err(error.context(format!(
                    "Invalid context ignored. Edit saved to {}",
                    backup.display()
                )));
            }
        };
        self.apply_edit(edited);
        self.saved = bytes;
        Ok(true)
    }

    pub fn check_unchanged(&self) -> Result<()> {
        ensure!(
            read(&self.path())?.as_deref() == Some(self.saved.as_slice()),
            "transcript changed during compaction; kept the edit, resume to continue"
        );
        Ok(())
    }

    pub fn archive(&self) -> Result<PathBuf> {
        self.check_unchanged()?;
        let mut file = tempfile::Builder::new()
            .prefix("compaction-")
            .suffix(".json")
            .tempfile_in(&self.dir)?;
        file.write_all(&self.saved)?;
        Ok(file.keep()?.1)
    }

    // Delay replacing both the editable transcript and its fallback until the
    // service accepts the compacted input. A failed request needs no rollback.
    pub fn accept_compaction(&mut self, items: Vec<Value>) -> Result<()> {
        self.check_unchanged()?;
        self.history.items = items;
        self.accepted();
        self.save()
    }

    pub fn accepted(&mut self) {
        self.fallback = None;
    }

    pub fn revert(&mut self) -> Result<bool> {
        let Some(old) = self.fallback.take() else {
            return Ok(false);
        };
        self.history = old;
        self.history.items.push(message("developer", "[harness] The API rejected the edited transcript. Restored previous context with new tool results."));
        self.save()?;
        Ok(true)
    }
}
