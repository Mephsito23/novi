//! A journal references private image snapshots. An editable transcript never
//! supplies a filesystem path to the exporter outside the session image folder.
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
pub fn describe(url: &str) -> String {
    let Some((_, bytes)) = decode(url) else {
        return "image".into();
    };
    let size = image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok())
        .map_or(String::new(), |(w, h)| format!("{w}×{h} · "));
    format!("{size}{} KB", bytes.len().div_ceil(1024))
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
fn embedded(dir: &Path, part: &Value) -> Result<String> {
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
        return Ok("<p>[image unavailable]</p>".into());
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
    Ok(format!(
        "<figure><img alt=\"attachment\" src=\"data:{};base64,{}\"><figcaption>{}</figcaption></figure>",
        format.to_mime_type(),
        BASE64_STANDARD.encode(bytes),
        escape(part["label"].as_str().unwrap_or("Image"))
    ))
}
impl Session {
    pub fn html(&self) -> Result<String> {
        let title = escape(&self.info.title);
        let mut out = format!(
            r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none';img-src data:;style-src 'unsafe-inline'"><title>{title}</title><style>body{{color-scheme:light dark;font:16px/1.55 system-ui;margin:3em auto;max-width:54em;padding:0 1em}}article{{border-top:1px solid #8886;padding:1em 0}}pre{{white-space:pre-wrap;overflow-wrap:anywhere}}img{{max-width:100%}}figcaption{{opacity:.7}}</style><main><h1>{title}</h1>"#
        );
        let mut result = Ok(());
        self.visit_history(|item| {
            if result.is_err() {
                return;
            }
            let mut text = String::new();
            crate::session::render(&mut text, item);
            out += &format!("<article><pre>{}</pre>", escape(&text));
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
