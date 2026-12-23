//! Opt-in local request inspection. No headers, media or encrypted reasoning.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
};
fn path(id: &str) -> Result<PathBuf> {
    ensure!(
        id.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "invalid session ID"
    );
    Ok(crate::session::home()?.join(format!("trace-{id}.jsonl")))
}
pub(crate) fn sanitize(v: &mut Value, key: Option<&str>) {
    match v {
        Value::Object(obj) => {
            for (k, v) in obj {
                if matches!(
                    k.as_str(),
                    "encrypted_content"
                        | "reasoning_content"
                        | "reasoning_details"
                        | "signature"
                        | "thinking"
                        | "image_url"
                        | "data"
                        | "authorization"
                        | "api_key"
                ) {
                    *v = json!("[redacted]");
                } else {
                    sanitize(v, key);
                }
            }
        }
        Value::Array(a) => {
            for v in a {
                sanitize(v, key);
            }
        }
        Value::String(s) => {
            *s = crate::bash::redact_output(s);
            if let Some(k) = key {
                *s = s.replace(k, "[redacted]");
            }
        }
        _ => {}
    }
}
pub fn record(id: &str, body: &Value, key: Option<&str>) -> Result<()> {
    let mut file = crate::platform::private_file()
        .append(true)
        .create(true)
        .open(path(id)?)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "invalid trace file");
    let mut safe = body.clone();
    sanitize(&mut safe, key);
    let line = serde_json::to_vec(&json!({"time":chrono::Utc::now(),"request":safe}))?;
    ensure!(
        meta.len() + line.len() as u64 <= 100_000_000,
        "trace size limit reached"
    );
    file.write_all(&line)?;
    file.write_all(b"\n")?;
    Ok(())
}
pub fn show(id: &str, number: Option<usize>) -> Result<()> {
    let id = crate::session::Session::open(id)?.info.id;
    let file = crate::platform::private_file()
        .read(true)
        .open(path(&id)?)
        .context("no trace; enable trace_requests in ~/.novi/config.json")?;
    ensure!(file.metadata()?.is_file(), "invalid trace file");
    for (i, line) in BufReader::new(file).lines().enumerate() {
        let row: Value = serde_json::from_str(&line?)?;
        let req = &row["request"];
        if number == Some(i + 1) {
            println!("{}", serde_json::to_string_pretty(req)?);
            return Ok(());
        }
        if number.is_none() {
            println!(
                "{}  {}  {}  {} items",
                i + 1,
                row["time"],
                req["model"],
                req["input"]
                    .as_array()
                    .or_else(|| req["messages"].as_array())
                    .map_or(0, Vec::len)
            );
        }
    }
    ensure!(number.is_none(), "request not found");
    Ok(())
}
