//! A journal references private image snapshots. An editable transcript never
//! supplies a filesystem path to the exporter outside the session image folder.
use crate::agent::tools::ToolDisplay;
use crate::session::{Session, directory, read};
use anyhow::{Context, Result, ensure};
use base64::prelude::*;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Cursor, Write},
    path::{Path, PathBuf},
};

fn decode(url: &str) -> Option<(&str, Vec<u8>)> {
    let (mime, data) = url.strip_prefix("data:image/")?.split_once(";base64,")?;
    if !matches!(mime, "png" | "jpeg" | "webp" | "gif") || data.len() > 5_333_336 {
        return None;
    }
    Some((mime, BASE64_STANDARD.decode(data).ok()?))
}
pub fn image_info(url: &str) -> Option<(usize, Option<(u32, u32)>)> {
    let (_, bytes) = decode(url)?;
    let dimensions = image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok());
    Some((bytes.len(), dimensions))
}
pub fn describe(url: &str) -> String {
    let Some((bytes, dimensions)) = image_info(url) else {
        return "image".into();
    };
    let size = dimensions.map_or(String::new(), |(w, h)| format!("{w}×{h} · "));
    format!("{size}{} KB", bytes.div_ceil(1024))
}
fn file(dir: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        name.starts_with("image-")
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')),
        "invalid image name"
    );
    Ok(directory(dir.join("images"))?.join(name))
}
pub fn snapshot(dir: &Path, url: &str) -> Result<String> {
    let (ext, data) = decode(url).context("invalid image attachment")?;
    let folder = directory(dir.join("images"))?;
    let mut temp = tempfile::Builder::new()
        .prefix("image-")
        .suffix(&format!(".{ext}"))
        .tempfile_in(folder)?;
    temp.write_all(&data)?;
    let name = temp
        .path()
        .file_name()
        .context("missing filename")?
        .to_string_lossy()
        .into_owned();
    temp.keep()?;
    Ok(name)
}
pub fn journal(
    dir: &Path,
    item: &Value,
    draft: &crate::tui::Draft,
    service: &crate::model::Model,
) -> Result<Value> {
    let input = service.redact(crate::bash::redact_output(&draft.history_text()));
    let mut entry = json!({"type":"message","role":"user","content":[item["content"][0]],"input_history":input});
    for (part, label) in item["content"]
        .as_array()
        .context("missing attachments")?
        .iter()
        .skip(1)
        .zip(draft.image_names())
    {
        let url = part["image_url"].as_str().context("missing image")?;
        let label = service.redact(format!("{label} · {}", describe(url)));
        let name = snapshot(dir, url)?;
        entry["content"]
            .as_array_mut()
            .context("invalid image entry")?
            .push(json!({"type":"input_image","snapshot":name,"label":label}));
    }
    Ok(entry)
}
pub fn copy(source: &Path, dest: &Path) -> Result<()> {
    let folder = source.join("images");
    if !folder.try_exists()? {
        return Ok(());
    }
    for entry in fs::read_dir(directory(folder)?)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().context("invalid image name")?;
        if !name.starts_with("image-") {
            continue;
        }
        let target = file(dest, name)?;
        let path = file(source, name)?;
        ensure!(
            entry.file_type()?.is_file() && entry.metadata()?.len() <= 4_000_000,
            "invalid image snapshot"
        );
        let data = read(&path)?.context("missing snapshot")?;
        crate::session::write(&target, &data)?;
    }
    Ok(())
}
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
pub fn image_data(dir: &Path, part: &Value) -> Result<Option<(&'static str, String)>> {
    let bytes = if let Some(name) = part["snapshot"].as_str() {
        let p = file(dir, name)?;
        ensure!(
            p.symlink_metadata()?.len() <= 4_000_000,
            "snapshot too large"
        );
        read(&p)?.context("missing snapshot")?
    } else if let Some((_, b)) = part["image_url"].as_str().and_then(decode) {
        b
    } else {
        return Ok(None);
    };
    let format = image::guess_format(&bytes)?;
    ensure!(
        matches!(
            format,
            image::ImageFormat::Png
                | image::ImageFormat::Jpeg
                | image::ImageFormat::Gif
                | image::ImageFormat::WebP
        ),
        "unsupported snapshot"
    );
    Ok(Some((format.to_mime_type(), BASE64_STANDARD.encode(bytes))))
}
fn embedded(dir: &Path, part: &Value) -> Result<String> {
    let Some((mime, data)) = image_data(dir, part)? else {
        return Ok("<p>[image unavailable]</p>".into());
    };
    Ok(format!(
        "<figure><img alt=\"attachment\" src=\"data:{mime};base64,{data}\"><figcaption>{}</figcaption></figure>",
        escape(part["label"].as_str().unwrap_or("Image"))
    ))
}
impl Session {
    pub fn html(&self) -> Result<String> {
        let title = escape(&self.info.title);
        let mut out = format!(
            r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer"><meta http-equiv="Content-Security-Policy" content="default-src 'none';img-src data:;style-src 'unsafe-inline'"><title>{title}</title><style>
:root{{color-scheme:light dark;font:16px/1.6 system-ui}}body{{max-width:52rem;margin:3em auto;padding:0 1em;overflow-wrap:anywhere}}dl{{display:grid;grid-template-columns:repeat(auto-fit,minmax(9rem,1fr));gap:.6rem}}dl div{{padding:.65rem;background:#8881;border-radius:.55rem}}dt{{font-size:.8rem;opacity:.8}}dd{{margin:0;font-weight:bold; font-variant-numeric:tabular-nums}}article{{border-top:1px solid #8885;padding:1em 0}}time,small,figcaption{{opacity:.7;font-size:.82em}}time{{float:right}}details,pre,blockquote{{background:#8881;padding:.65em 1em;border-radius:.6em}}summary{{cursor:pointer}}pre{{white-space:pre-wrap}}code{{font-size:.94em}}table{{border-collapse:collapse}}td,th{{border:1px solid #8886;padding:.35em .7em}}img{{max-width:100%}}h1,h2,h3{{line-height:1.25}}a{{color:light-dark(#4851ba,#aeb6ff)}}</style><main><h1>{title}</h1><p>{} · {} model calls · {} in · {} out</p>"#,
            escape(&self.info.model),
            self.info.calls(),
            self.info.input_tokens,
            self.info.output_tokens
        );
        let info = &self.info;
        let cache = if info.input_tokens > 0 {
            format!(
                "{:.1}%",
                100. * info.cached_tokens as f64 / info.input_tokens as f64
            )
        } else {
            "–".into()
        };
        let cost = info
            .cost_usd
            .map_or_else(|| "unknown".into(), |v| format!("${v:.4}"));
        let effort = info
            .selection
            .as_ref()
            .and_then(|s| s.effort.as_deref())
            .unwrap_or("default");
        let folder = info
            .cwd
            .as_ref()
            .map(|dir| dir.to_string_lossy())
            .unwrap_or_default();
        out += &format!(
            "<p>Effort {} · {} · Started {}</p><dl>",
            escape(effort),
            escape(&folder),
            info.created_at.format("%Y-%m-%d %H:%M UTC")
        );
        for (label, value) in [
            ("Model calls", info.calls().to_string()),
            ("Tool calls", info.tool_calls.to_string()),
            ("Context edits", info.context_edits.to_string()),
            ("Input tokens", info.input_tokens.to_string()),
            ("Cached", cache),
            ("Cache writes", info.cache_write_tokens.to_string()),
            ("Output tokens", info.output_tokens.to_string()),
            ("Cost (USD)", cost),
        ] {
            out += &format!("<div><dt>{label}</dt><dd>{value}</dd></div>");
        }
        out += "</dl>";
        let mut calls = std::collections::HashMap::new();
        let mut result = Ok(());
        self.visit_history(|item| {
            if result.is_err() {
                return;
            }
            let Some(html) = article(&self.transcript.dir, item, &mut calls) else {
                return;
            };
            out += &html;
            if let Some(parts) = item["content"].as_array() {
                for part in parts.iter().filter(|p| p["type"] == "input_image") {
                    match embedded(&self.transcript.dir, part) {
                        Ok(img) => out += &img,
                        Err(err) => {
                            result = Err(err);
                            return;
                        }
                    }
                }
            }
            out += "</article>";
        })?;
        result?;
        Ok(out + "</main></html>\n")
    }
}

// Use the same checked, redacted capture as Ctrl+O. Keep the exit status
// separate so that it doesn't count against the 400 lines of command output.
fn tool_text(dir: &Path, item: &Value, status: &str) -> String {
    let capture = item["output_file"]
        .as_str()
        .and_then(|name| crate::bash::capture(dir, name));
    let text = capture
        .as_deref()
        .or_else(|| item["output"].as_str())
        .unwrap_or_default();
    let body = text
        .rsplit_once('\n')
        .filter(|(_, last)| !status.is_empty() && *last == status)
        .map_or(text, |(body, _)| body);
    let count = body.lines().count();
    if count <= 400 {
        return body.to_owned();
    }
    let head = body.lines().take(200).collect::<Vec<_>>().join("\n");
    let tail = body
        .lines()
        .skip(count - 200)
        .collect::<Vec<_>>()
        .join("\n");
    format!("{head}\n… {} lines …\n{tail}", count - 400)
}

fn article(
    dir: &Path,
    item: &Value,
    calls: &mut std::collections::HashMap<String, ToolDisplay>,
) -> Option<String> {
    let id = item["call_id"].as_str().unwrap_or_default();
    let stamp = escape(item["recorded_at"].as_str().unwrap_or_default());
    let mut body = String::new();
    if item["type"] == "function_call" {
        calls.insert(id.to_string(), ToolDisplay::new(item, None));
        return None;
    } else if item["type"] == "function_call_output" {
        let display = calls.remove(id);
        let (cmd, desc) = match &display {
            Some(d) if d.name == "bash" => (
                format!("$ {}", escape(&d.command)),
                if d.description.is_empty() {
                    "Bash".into()
                } else {
                    escape(&d.description)
                },
            ),
            Some(d) => (escape(&d.command), escape(d.name)),
            None => ("[unknown command]".into(), "Tool".into()),
        };
        let text = item["output"].as_str().unwrap_or_default();
        let status = text
            .lines()
            .last()
            .filter(|s| s.starts_with('[') && s.ends_with(']'))
            .unwrap_or_default();
        let output = tool_text(dir, item, status);
        let status = escape(&display.map_or_else(|| status.into(), |d| d.status(status)));
        body += &format!(
            "<details><summary>{desc} <small>{status}</small></summary><pre><code>{cmd}</code></pre><pre>{}</pre></details>",
            escape(&output)
        );
    } else if item["role"] == "assistant" {
        body += "<b>novi</b>";
        body += &crate::markdown::html(&crate::session::content_text(&item["content"]));
    } else if item["role"] == "user" {
        let label = match item["source"].as_str() {
            Some("queue") => "You · queued",
            Some("shell") => "You · shared command",
            _ => "You",
        };
        body += &format!(
            "<b>{label}</b><pre>{}</pre>",
            escape(&crate::session::content_text(&item["content"]))
        );
    } else if let Some(note) = item["note"].as_str() {
        body += &if item["type"] == "summary" {
            format!(
                "<details><summary>Reasoning summary</summary>{}</details>",
                crate::markdown::html(note)
            )
        } else {
            format!("<small>{}</small>", escape(note))
        };
    } else {
        return None;
    }
    Some(format!("<article><time>{stamp}</time>{body}"))
}
