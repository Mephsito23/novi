use crate::session::{read, write};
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
}

impl Transcript {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            history: History::default(),
            saved: Vec::new(),
            fallback: None,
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
            transcript.fallback = Some(parse(&old).context("invalid last_good.json")?);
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
                    Ok(edited) => {
                        let old = std::mem::replace(&mut self.history, edited);
                        self.fallback.get_or_insert(old);
                    }
                    Err(_) => {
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
