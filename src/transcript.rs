use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Write;
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub fn message(role: &str, text: &str) -> Value {
    json!({"type":"message", "role":role, "content":[{"type":"input_text", "text":text}]})
}

#[derive(Deserialize, Serialize, Default)]
struct History {
    items: Vec<Value>,
}

pub struct Transcript {
    pub dir: PathBuf,
    history: History,
    saved: Vec<u8>,
    fallback: Option<History>,
}

impl Transcript {
    pub fn new() -> Result<Self> {
        let home = env::var_os("HOME").context("HOME is required")?;
        let sessions = Path::new(&home).join(".novi/sessions");
        fs::create_dir_all(&sessions)?;
        let dir = tempfile::Builder::new()
            .prefix("session-")
            .tempdir_in(sessions)?
            .keep()
            .canonicalize()?;
        Ok(Self {
            dir,
            history: History::default(),
            saved: Vec::new(),
            fallback: None,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("transcript.json")
    }
    pub fn items(&self) -> &[Value] {
        &self.history.items
    }

    fn save(&mut self) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.history)?;
        let mut tmp = NamedTempFile::new_in(&self.dir)?;
        tmp.write_all(&bytes)?;
        tmp.persist(self.path())?;
        self.saved = bytes;
        Ok(())
    }

    // The file contains the previous request. An edit replaces that prefix only.
    // Preserve this turn's tool results even if the API later rejects the edit.
    pub fn append(&mut self, tail: Vec<Value>) -> Result<()> {
        let path = self.path();
        if !self.saved.is_empty() {
            ensure!(
                path.symlink_metadata()?.is_file(),
                "expected a regular transcript file"
            );
            let bytes = fs::read(&path)?;
            if bytes != self.saved {
                match serde_json::from_slice::<History>(&bytes) {
                    Ok(edited) if edited.items.iter().all(Value::is_object) => {
                        let old = std::mem::replace(&mut self.history, edited);
                        self.fallback.get_or_insert(old);
                    }
                    _ => {
                        let mut backup = NamedTempFile::new_in(&self.dir)?;
                        backup.write_all(&bytes)?;
                        let (_, path) = backup.keep()?;
                        eprintln!("invalid transcript edit saved to {}", path.display());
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
