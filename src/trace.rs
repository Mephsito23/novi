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
fn digest(body: &Value) -> Result<String> {
    use sha2::{Digest, Sha256};
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(body)?)))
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
    let line = serde_json::to_vec(
        &json!({"time":chrono::Utc::now(),"request":safe,"sha256":digest(&safe)?}),
    )?;
    ensure!(
        meta.len() + line.len() as u64 <= 100_000_000,
        "trace size limit reached"
    );
    file.write_all(&line)?;
    file.write_all(b"\n")?;
    Ok(())
}
pub fn show(
    id: Option<&str>,
    number: Option<usize>,
    verify: bool,
    output: Option<&std::path::Path>,
) -> Result<()> {
    let latest;
    let id = if let Some(id) = id {
        id
    } else {
        latest = crate::session::list(false, false)?
            .into_iter()
            .next()
            .context("no session in this directory")?;
        &latest.id
    };
    let session = crate::session::Session::open(id)?;
    let id = &session.info.id;
    let file = crate::platform::private_file()
        .read(true)
        .open(path(id)?)
        .context("no trace; enable trace_requests in ~/.novi/config.json")?;
    ensure!(file.metadata()?.is_file(), "invalid trace file");
    let mut count = 0;
    let mut bad = Vec::new();
    for (i, line) in BufReader::new(file).lines().enumerate() {
        let row: Value = serde_json::from_str(&line?)?;
        let req = &row["request"];
        count += 1;
        ensure!(req.is_object(), "invalid trace record {}", i + 1);
        if verify {
            if row["sha256"] != digest(req)? {
                bad.push(i + 1);
            }
            continue;
        }
        if number == Some(i + 1) {
            let text = serde_json::to_string_pretty(req)?;
            if let Some(file) = output {
                return crate::cli::write_new(file, format!("{text}\n").as_bytes());
            }
            println!("{text}");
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
    if verify {
        ensure!(count > 0, "empty trace");
        println!(
            "{} of {count} redacted requests verified",
            count - bad.len()
        );
        ensure!(
            bad.is_empty(),
            "missing or mismatched request digest at {bad:?}"
        );
    }
    ensure!(number.is_none(), "request not found");
    Ok(())
}
