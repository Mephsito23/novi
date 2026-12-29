//! One private replay file per run. The session lock protects creation and pruning.
use crate::{platform, session};
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::{Duration, SystemTime},
};

const MIB: u64 = 1024 * 1024;
const RESERVE: u64 = 32 * 1024;

pub(super) struct EventLog {
    file: File,
    remaining: u64,
    pub truncated: bool,
}
impl EventLog {
    pub fn open(dir: &Path, run: &str, limit: u64, days: Option<u64>) -> Result<Self> {
        if let Some(days) = days {
            prune(dir, days).context(session::Failure::Storage)?;
        }
        let remaining = limit.saturating_mul(MIB);
        #[cfg(unix)]
        let remaining = {
            let stats = rustix::fs::statvfs(dir)
                .map_err(io::Error::from)
                .context(session::Failure::Storage)?;
            let available = stats.f_bavail.saturating_mul(stats.f_frsize);
            // Keep space for the session checkpoint and transcript. This check
            // cannot reserve disk blocks against concurrent writers.
            usable_bytes(remaining, available)?
        };
        let file = platform::private_file()
            .create_new(true)
            .write(true)
            .open(dir.join(format!("events-{run}.jsonl")))
            .context(session::Failure::Storage)?;
        Ok(Self {
            file,
            remaining,
            truncated: false,
        })
    }
    pub fn needs_marker(&self, len: usize, terminal: bool) -> bool {
        !self.truncated && len as u64 + if terminal { 0 } else { RESERVE } > self.remaining
    }
    pub fn append(&mut self, line: &[u8]) -> io::Result<()> {
        if line.len() as u64 > self.remaining {
            return Err(io::Error::other("event log limit exceeded"));
        }
        self.file.write_all(line)?;
        self.remaining -= line.len() as u64;
        Ok(())
    }
    pub fn record(&mut self, event: &Value, line: &[u8]) -> io::Result<()> {
        if !self.truncated {
            return self.append(line);
        }
        if event["type"] != "result" {
            return Ok(());
        }
        if line.len() as u64 <= self.remaining {
            return self.append(line);
        }
        let mut compact = event.clone();
        if let Some(fields) = compact.as_object_mut() {
            for key in ["summary", "error", "session_path", "model"] {
                fields.remove(key);
            }
        }
        self.append(format!("{compact}\n").as_bytes())
    }
}
#[cfg(any(unix, test))]
fn usable_bytes(limit: u64, available: u64) -> Result<u64> {
    let usable = limit.min(available.saturating_sub(MIB));
    anyhow::ensure!(usable >= MIB, session::Failure::Storage);
    Ok(usable)
}

#[test]
fn storage_limits_and_terminal_errors_preserve_machine_fields() {
    use serde_json::json;
    assert!(usable_bytes(100 * MIB, 2 * MIB - 1).is_err());
    assert_eq!(usable_bytes(100 * MIB, 2 * MIB).unwrap(), MIB);
    let tmp = tempfile::tempdir().unwrap();
    let mut log = EventLog::open(tmp.path(), "run", 1, None).unwrap();
    log.truncated = true;
    let event = json!({"type":"result","status":"interrupted","error_code":"INTERRUPTED","error":"x".repeat(2*MIB as usize),"event_log_truncated":true});
    let line = format!("{event}\n");
    log.record(&event, line.as_bytes()).unwrap();
    let path = tmp.path().join("events-run.jsonl");
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["error_code"], "INTERRUPTED");
    assert_eq!(saved["event_log_truncated"], true);
    assert!(saved.get("error").is_none());
    log.file = File::open(path).unwrap();
    let before = log.remaining;
    assert!(log.append(b"{}\n").is_err());
    assert_eq!(log.remaining, before);
}
fn prune(dir: &Path, days: u64) -> io::Result<()> {
    let age = Duration::from_secs(days.saturating_mul(86400));
    let now = SystemTime::now();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(run) = name
            .to_str()
            .and_then(|v| v.strip_prefix("events-"))
            .and_then(|v| v.strip_suffix(".jsonl"))
        else {
            continue;
        };
        if run.len() != 32
            || !run.bytes().all(|b| b.is_ascii_hexdigit())
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        if now
            .duration_since(entry.metadata()?.modified()?)
            .is_ok_and(|a| a >= age)
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}
