use super::*;
use anyhow::bail;
use base64::prelude::*;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use std::{
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
struct Block {
    start: usize,
    end: usize,
    data: Arc<str>,
    image: bool,
    source: Option<String>,
    details: Option<String>,
}
#[derive(Clone, Default)]
pub struct Draft {
    pub text: String,
    pub queued: bool,
    pub shared_shell: bool,
    pub skill_refs: Vec<PathBuf>,
    pub(super) pos: usize,
    blocks: Vec<Block>,
    next: [usize; 2],
}
impl From<String> for Draft {
    fn from(text: String) -> Self {
        Self {
            pos: text.len(),
            text,
            ..Self::default()
        }
    }
}
pub(super) fn tab(width: usize) -> &'static str {
    &"    "[..width.min(4)]
}
impl Draft {
    pub(crate) fn submission<'a>(&'a self, text: &'a str) -> crate::agent::TaskInput<'a> {
        let images: Vec<_> = self.images().zip(self.image_names()).collect();
        let history = if self.queued || !images.is_empty() {
            self.history_text()
        } else {
            String::new()
        };
        crate::agent::TaskInput {
            text,
            images,
            history,
            skill_refs: &self.skill_refs,
            queued: self.queued,
            shared_shell: self.shared_shell,
        }
    }
    pub fn shared(text: String) -> Self {
        Self {
            shared_shell: true,
            ..Self::from(text)
        }
    }
    pub(super) fn set(&mut self, s: &str) {
        *self = s.to_owned().into();
    }
    pub(super) fn replace(&mut self, start: usize, end: usize, s: &str) {
        // Offsets, not label matching: literal text can never resurrect a deleted attachment.
        self.blocks.retain_mut(|b| {
            if b.start >= end {
                b.start = b.start - (end - start) + s.len();
                b.end = b.end - (end - start) + s.len();
                true
            } else {
                b.end <= start
            }
        });
        self.text.replace_range(start..end, s);
        self.pos = start + s.len();
    }
    pub(super) fn insert(&mut self, s: &str) {
        self.replace(self.pos, self.pos, s);
    }
    pub fn append(&mut self, mut other: Self) {
        self.shared_shell = self.text.is_empty() && other.shared_shell;
        if !self.text.is_empty() {
            self.insert("\n\n");
        }
        for b in &mut other.blocks {
            b.start += self.pos;
            b.end += self.pos;
        }
        self.insert(&other.text);
        self.blocks.extend(other.blocks);
        self.skill_refs.extend(other.skill_refs);
        for i in 0..2 {
            self.next[i] = self.next[i].max(other.next[i]);
        }
    }
    // Only a bare command name at the start of typed text can dispatch a
    // local action. Slashes in paths and text inside folded pastes are data.
    pub fn command(&self) -> Option<&str> {
        let first = self
            .text
            .strip_prefix('/')?
            .split(char::is_whitespace)
            .next()?;
        (!first.is_empty()
            && first
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
        .then(|| &self.text[..first.len() + 1])
    }
    pub fn expanded(&self) -> String {
        let mut text = self.text.clone();
        for b in self.blocks.iter().rev().filter(|b| !b.image) {
            text.replace_range(b.start..b.end, &b.data);
        }
        text
    }
    pub fn attach_image(&mut self, data: Vec<u8>, mime: &str, limit: usize) -> Result<()> {
        ensure!(self.images().count() < 8, "8 images per message");
        ensure!(
            image::guess_format(&data)?.to_mime_type() == mime,
            "image MIME mismatch"
        );
        self.block(prepare(data, limit)?, true, 0);
        Ok(())
    }
    pub fn images(&self) -> impl Iterator<Item = &str> {
        self.blocks
            .iter()
            .filter(|b| b.image)
            .map(|b| b.data.as_ref())
    }
    fn block(&mut self, data: String, image: bool, lines: usize) {
        let n = &mut self.next[usize::from(image)];
        *n += 1;
        let label = if image {
            format!("[Image #{n}]")
        } else {
            format!("[Pasted text #{n} +{lines} lines]")
        };
        let start = self.pos;
        self.insert(&label);
        let i = self.blocks.partition_point(|b| b.start < start);
        self.blocks.insert(
            i,
            Block {
                start,
                end: self.pos,
                details: image.then(|| crate::attachments::describe(&data)),
                data: data.into(),
                image,
                source: None,
            },
        );
    }
    pub fn history_text(&self) -> String {
        let mut text = self.text.clone();
        for b in self.blocks.iter().rev() {
            if b.image {
                let value = b
                    .source
                    .as_deref()
                    .and_then(|s| shlex::try_quote(s).ok())
                    .unwrap_or_default();
                text.replace_range(b.start..b.end, &value);
            } else {
                text.replace_range(b.start..b.end, &b.data);
            }
        }
        // Recalling a folded paste or omitted clipboard image must not turn
        // literal message content into an executable local command.
        if text.starts_with(['!', '/']) && !self.text.starts_with(['!', '/']) {
            text.insert(0, ' ');
        }
        text
    }
    pub fn image_names(&self) -> impl Iterator<Item = String> {
        self.blocks
            .iter()
            .filter(|b| b.image)
            .enumerate()
            .map(|(i, b)| {
                let name = b
                    .source
                    .as_ref()
                    .and_then(|s| Path::new(s).file_name()?.to_str())
                    .unwrap_or("clipboard");
                format!("[Image #{}] {}", i + 1, single(name))
            })
    }
    pub fn labels(&self) -> impl Iterator<Item = String> {
        self.image_names()
            .zip(self.blocks.iter().filter_map(|b| b.details.as_deref()))
            .map(|(name, details)| format!("{name} · {details}"))
    }
    pub(super) fn attachment_hint(&self) -> Option<String> {
        let mut labels = self.labels().peekable();
        labels.peek()?;
        Some(labels.collect::<Vec<_>>().join("  "))
    }
    pub(super) fn edited(&self, text: String) -> Result<Self> {
        let mut draft = Self::from(text);
        draft.next = self.next;
        for b in self.blocks.iter().filter(|b| b.image) {
            let label = &self.text[b.start..b.end];
            ensure!(
                self.text.matches(label).count() == 1 && draft.text.matches(label).count() <= 1,
                "ambiguous image label; draft unchanged"
            );
            if let Some(start) = draft.text.find(label) {
                let mut block = b.clone();
                block.start = start;
                block.end = start + label.len();
                draft.blocks.push(block);
            }
        }
        draft.blocks.sort_by_key(|b| b.start);
        ensure!(draft.blocks.len() <= 8, "too many images");
        Ok(draft)
    }
    pub(super) fn paste(&mut self, text: String, limit: usize) -> Result<()> {
        let paths = if text.len() > 32768 {
            vec![]
        } else if image_path(text.trim()).is_some() {
            vec![text.trim().to_owned()]
        } else {
            shlex::split(text.trim()).unwrap_or_default()
        };
        if !self.text.starts_with('!')
            && crate::project::in_prose(&self.text[..self.pos])
            && !paths.is_empty()
            && paths.iter().all(|s| image_path(s).is_some())
        {
            ensure!(
                self.images().count() + paths.len() <= 8,
                "8 images per message"
            );
            let mut next = self.clone();
            for (i, path) in paths.into_iter().enumerate() {
                let actual = image_path(&path).context("image missing")?;
                let url = project_image(&actual, limit)?;
                if i > 0 {
                    next.insert(" ");
                }
                next.block(url, true, 0);
                if let Some(b) = next.blocks.iter_mut().find(|b| b.end == next.pos) {
                    b.source = Some(actual.to_string_lossy().into_owned());
                }
            }
            *self = next;
        } else {
            let lines = text.trim_end_matches('\n').split('\n').count();
            if lines > 20 || text.chars().count() > 1500 {
                self.block(text, false, lines);
            } else {
                self.insert(&text);
            }
        }
        Ok(())
    }
    pub(super) fn prepare_images(
        &mut self,
        project: &crate::project::Project,
        limit: usize,
    ) -> Result<()> {
        if !self.text.starts_with('!')
            && self.text.contains('.')
            && self.command().is_none_or(|n| {
                matches!(n, "/init" | "/review")
                    || project.commands.contains_key(&n.to_ascii_lowercase())
            })
        {
            self.attach_paths(limit)?;
        }
        Ok(())
    }
    // Only inspect user-typed prose. Never interpret a template, tool result, code
    // example or the body of a folded paste as an upload request.
    pub(super) fn attach_paths(&mut self, limit: usize) -> Result<()> {
        let mut found = vec![];
        let mut seen = std::collections::HashSet::new();
        let mut offset = 0;
        for line in self.text.split_inclusive('\n') {
            let mut token = None;
            let mut escape = false;
            let mut quote = None;
            for (i, c) in line
                .char_indices()
                .chain(std::iter::once((line.len(), ' ')))
            {
                if escape {
                    escape = false;
                    continue;
                }
                if c == '\\' {
                    escape = true;
                    token.get_or_insert(i);
                    continue;
                }
                if let Some(q) = quote {
                    if c == q {
                        quote = None;
                    }
                    continue;
                }
                if token.is_none() && matches!(c, '\'' | '"') {
                    quote = Some(c);
                    token = Some(i);
                    continue;
                }
                if matches!(
                    c,
                    ' ' | '\t' | '\n' | '，' | '。' | '、' | ',' | ';' | '!' | '?' | ')'
                ) {
                    let Some(start) = token.take() else { continue };
                    let raw = line[start..i].trim_end_matches('.');
                    let start = start + offset;
                    let end = start + raw.len();
                    if self.blocks.iter().any(|b| start < b.end && end > b.start)
                        || !raw.contains('.')
                    {
                        continue;
                    }

                    let Some(args) = shlex::split(raw.trim_start_matches('@')) else {
                        continue;
                    };
                    let [name] = args.as_slice() else { continue };
                    let Some(path) =
                        image_path(raw.trim_start_matches('@').trim_matches(['\'', '"']))
                            .or_else(|| image_path(name))
                    else {
                        continue;
                    };
                    if !crate::project::in_prose(&self.text[..start])
                        || !seen.insert(path.canonicalize()?)
                    {
                        continue;
                    }
                    ensure!(
                        found.len() + self.images().count() < 8,
                        "8 images per message"
                    );
                    let data = project_image(&path, limit)
                        .with_context(|| format!("Cannot attach {}", path.display()))?;
                    found.push(Block {
                        start,
                        end,
                        image: true,
                        details: Some(crate::attachments::describe(&data)),
                        data: data.into(),
                        source: Some(path.to_string_lossy().into_owned()),
                    });
                } else {
                    token.get_or_insert(i);
                }
            }
            offset += line.len();
        }
        self.blocks.extend(found);
        self.blocks.sort_by_key(|b| b.start);
        Ok(())
    }
    pub(super) fn clipboard(&mut self, limit: usize) -> Result<()> {
        ensure!(self.images().count() < 8, "8 images per message");
        let img = arboard::Clipboard::new()?.get_image()?;
        ensure!(
            img.width.saturating_mul(img.height) <= 40_000_000,
            "image exceeds 40 MP"
        );
        let img = image::RgbaImage::from_raw(
            img.width.try_into()?,
            img.height.try_into()?,
            img.bytes.into_owned(),
        )
        .context("invalid clipboard image")?;
        self.block(encode(img.into(), false, limit)?, true, 0);
        Ok(())
    }
    pub(super) fn left(&self) -> usize {
        if let Some(b) = self.blocks.iter().find(|b| b.end == self.pos) {
            return b.start;
        }
        let start = self
            .blocks
            .iter()
            .rev()
            .find(|b| b.end < self.pos)
            .map_or(0, |b| b.end);
        start
            + self.text[start..self.pos]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i)
    }
    pub(super) fn right(&self) -> usize {
        self.next_at(self.pos)
    }
    pub(super) fn next_at(&self, pos: usize) -> usize {
        if let Some(b) = self.blocks.iter().find(|b| b.start == pos) {
            return b.end;
        }
        pos + self.text[pos..].graphemes(true).next().map_or(0, str::len)
    }
    pub(super) fn has_block(&self, r: std::ops::Range<usize>) -> bool {
        self.blocks
            .iter()
            .any(|b| b.start < r.end && b.end > r.start)
    }
    pub(super) fn slice(&self, r: std::ops::Range<usize>) -> Self {
        let mut part = Draft::from(self.text[r.clone()].to_owned());
        for b in &self.blocks {
            if b.start >= r.start && b.end <= r.end {
                let mut b = b.clone();
                b.start -= r.start;
                b.end -= r.start;
                part.blocks.push(b);
            }
        }
        part.next = self.next;
        part
    }
    pub(super) fn splice(&mut self, other: &Draft) {
        let offset = self.pos;
        self.insert(&other.text);
        for b in &other.blocks {
            let mut b = b.clone();
            b.start += offset;
            b.end += offset;
            self.blocks.push(b);
        }
        self.blocks.sort_by_key(|b| b.start);
        for i in 0..2 {
            self.next[i] = self.next[i].max(other.next[i]);
        }
    }
    pub(super) fn word(&mut self, forward: bool) {
        let mut seen = false;
        while if forward {
            self.pos < self.text.len()
        } else {
            self.pos > 0
        } {
            let next = if forward { self.right() } else { self.left() };
            let blank = self.text[next.min(self.pos)..next.max(self.pos)]
                .trim()
                .is_empty();
            if seen && blank {
                break;
            }
            seen |= !blank;
            self.pos = next;
        }
    }
    // Return wrapped rows and the caret's row and column in terminal cells.
    pub(super) fn rows(&self, width: usize) -> (Vec<String>, usize, usize) {
        let mut rows = vec![String::new()];
        let (mut col, mut cursor) = (0, None);
        let mut glyphs = self.text.grapheme_indices(true).peekable();
        while let Some((i, g)) = glyphs.next() {
            // Keep byte offsets in the original draft for selections and submission.
            let display = if g == "\t" { tab(width) } else { g };
            let next = glyphs
                .peek()
                .map(|&(_, next)| next)
                .filter(|&next| next != "\n");
            if g != "\n" && screen::wrap_before(display, next, col, width, 0) {
                rows.push(String::new());
                col = 0;
            }
            if i >= self.pos && cursor.is_none() {
                cursor = Some((rows.len() - 1, col));
            }
            if g == "\n" {
                rows.push(String::new());
                col = 0;
            } else {
                let last = rows.len() - 1;
                rows[last].push_str(g);
                col += display.width();
            }
        }
        let (row, col) = cursor.unwrap_or((rows.len() - 1, col));
        (rows, row, col)
    }
}

pub(super) fn image_path(text: &str) -> Option<std::path::PathBuf> {
    if text.len() > 4096 || text.chars().any(char::is_control) {
        return None;
    }
    let ext = Path::new(text).extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif") {
        return None;
    }
    let path = if let Some(p) = text.strip_prefix("~/") {
        crate::platform::home().ok()?.join(p)
    } else {
        text.into()
    };
    if path.is_file() {
        return Some(path);
    }
    if let [drive, b':', b'\\' | b'/', ..] = text.as_bytes()
        && drive.is_ascii_alphabetic()
        && cfg!(target_os = "linux")
        && std::env::var_os("WSL_DISTRO_NAME").is_some()
    {
        let translated = std::path::PathBuf::from(format!(
            "/mnt/{}/{}",
            (*drive as char).to_ascii_lowercase(),
            text[3..].replace('\\', "/")
        ));
        return translated.is_file().then_some(translated);
    }
    #[cfg(windows)]
    if let [b'/', drive, b'/', ..] = text.as_bytes()
        && drive.is_ascii_alphabetic()
    {
        let translated = std::path::PathBuf::from(format!("{}:{}", *drive as char, &text[2..]));
        return translated.is_file().then_some(translated);
    }
    for suffix in ["AM.", "PM."] {
        let alternate = path
            .to_string_lossy()
            .replace(&format!(" {suffix}"), &format!("\u{202f}{suffix}"));
        if Path::new(&alternate).is_file() {
            return Some(alternate.into());
        }
    }
    None
}
pub fn project_image(path: &Path, limit: usize) -> Result<String> {
    let root = std::env::current_dir()?.canonicalize()?;
    let actual = path.canonicalize()?;
    ensure!(
        actual.starts_with(&root) && actual.is_file(),
        "image must be a project file"
    );
    let mut data = vec![];
    let file = crate::platform::private_file().read(true).open(&actual)?;
    ensure!(file.metadata()?.is_file(), "image must be a regular file");
    file.take(20_000_001).read_to_end(&mut data)?;
    prepare(data, limit)
}
pub fn fit_image(url: &str, limit: usize) -> Result<std::borrow::Cow<'_, str>> {
    if let Some((_, encoded)) = url
        .strip_prefix("data:image/")
        .and_then(|s| s.split_once(";base64,"))
    {
        let bytes = encoded.trim_end_matches('=').len() * 3 / 4;
        if bytes > limit {
            ensure!(bytes <= 20_000_000, "image exceeds 20 MB");
            return Ok(prepare(BASE64_STANDARD.decode(encoded)?, limit)?.into());
        }
    }
    Ok(url.into())
}
fn prepare(data: Vec<u8>, limit: usize) -> Result<String> {
    ensure!(data.len() <= 20_000_000, "image exceeds 20 MB");
    let format = image::guess_format(&data)?;
    ensure!(
        matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
        ),
        "unsupported image"
    );
    let reader = || ImageReader::with_format(Cursor::new(&data), format);
    let (w, h) = reader().into_dimensions()?;
    ensure!(w as u64 * h as u64 <= 40_000_000, "image exceeds 40 MP");
    let mut decoder = reader().into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut img = DynamicImage::from_decoder(decoder)?;
    if data.len() <= limit
        && w.max(h) <= 4096
        && orientation == image::metadata::Orientation::NoTransforms
    {
        return Ok(url(format, &data));
    }
    img.apply_orientation(orientation);
    encode(img, format == ImageFormat::Jpeg, limit)
}
fn url(format: ImageFormat, data: &[u8]) -> String {
    format!(
        "data:{};base64,{}",
        format.to_mime_type(),
        BASE64_STANDARD.encode(data)
    )
}
fn encode(mut img: DynamicImage, jpeg: bool, limit: usize) -> Result<String> {
    let format = if jpeg {
        ImageFormat::Jpeg
    } else {
        ImageFormat::Png
    };
    if img.width().max(img.height()) > 4096 {
        img = img.thumbnail(4096, 4096);
    }
    for _ in 0..8 {
        let mut out = Cursor::new(vec![]);
        img.write_to(&mut out, format)?;
        if out.position() <= limit as u64 {
            return Ok(url(format, out.get_ref()));
        }
        let scale = (limit as f64 / out.position() as f64).sqrt().min(0.9);
        img = img.thumbnail(
            ((img.width() as f64 * scale) as u32).max(1),
            ((img.height() as f64 * scale) as u32).max(1),
        );
    }
    bail!("image too large after resizing")
}

#[derive(Default)]
pub(super) struct Index {
    paths: Vec<String>,
    loaded: Option<Instant>,
    pending: Option<oneshot::Receiver<Vec<String>>>,
}
impl Index {
    pub fn matches(&mut self, q: &str) -> Vec<(String, String)> {
        if self.loaded.is_none_or(|t| t.elapsed().as_secs() > 15) {
            let (mut tx, rx) = oneshot::channel();
            self.pending = Some(rx);
            self.loaded = Some(Instant::now());
            tokio::spawn(async move {
                let files = tokio::select! {
                    _=tx.closed()=>return,
                    result=git_index(Path::new("."))=>result,
                };
                let files = match files {
                    Some(paths) => paths,
                    None => tokio::task::spawn_blocking(|| scan(Path::new(".")))
                        .await
                        .unwrap_or_default(),
                };
                let _ = tx.send(files);
            });
        }
        if let Some(pending) = &mut self.pending
            && let Ok(files) = pending.try_recv()
        {
            self.paths = files;
            self.pending = None;
        }
        let q = q.to_lowercase();
        let mut matches: Vec<_> = self
            .paths
            .iter()
            .filter_map(|p| {
                let lower = p.to_lowercase();
                if q.ends_with('/') && (lower == q || !lower.starts_with(&q)) {
                    return None;
                }
                let base = lower.trim_end_matches('/').rsplit('/').next()?;
                let rank = if lower.starts_with(&q) {
                    0
                } else if base.starts_with(&q) {
                    1
                } else if base.contains(&q) {
                    2
                } else if lower.contains(&q) {
                    3
                } else {
                    let mut it = lower.chars();
                    if !q.chars().all(|c| it.any(|v| c == v)) {
                        return None;
                    }
                    4
                };
                Some((rank, p.len(), p))
            })
            .collect();
        matches.sort_unstable();
        matches
            .into_iter()
            .take(30)
            .map(|(_, _, s)| (format!("@{}", s.replace(' ', "\\ ")), s.clone()))
            .collect()
    }
}
async fn git_index(root: &Path) -> Option<Vec<String>> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    if !root
        .canonicalize()
        .ok()?
        .ancestors()
        .any(|p| p.join(".git").exists())
    {
        return None;
    }
    // Do not run a repository's fsmonitor command or inherit credentials.
    let mut git = crate::bash::ProcessGroup::spawn(
        tokio::process::Command::new("git")
            .current_dir(root)
            .args([
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "ls-files",
                "-z",
                "-co",
                "--exclude-standard",
            ])
            .env_clear()
            .env("PATH", std::env::var_os("PATH")?)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .ok()?;
    let mut buf = vec![];
    tokio::time::timeout(Duration::from_secs(5), async {
        git.0
            .stdout
            .take()?
            .take(4_000_001)
            .read_to_end(&mut buf)
            .await
            .ok()?;
        (buf.len() <= 4_000_000 && git.0.wait().await.ok()?.success()).then_some(())
    })
    .await
    .ok()??;
    let mut found = std::collections::BTreeSet::new();
    for path in std::str::from_utf8(&buf)
        .ok()?
        .split_terminator('\0')
        .take(30000)
    {
        if path.is_empty()
            || path.starts_with('/')
            || !path.split('/').all(crate::project::safe_name)
        {
            continue;
        }
        if !root
            .join(path)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
        {
            continue;
        }
        found.insert(path.to_owned());
        for (i, _) in path.match_indices('/').take(48) {
            found.insert(path[..=i].to_owned());
        }
        if found.len() >= 30000 {
            break;
        }
    }
    Some(found.into_iter().collect())
}
fn scan(root: &Path) -> Vec<String> {
    ignore::WalkBuilder::new(root)
        .require_git(false)
        .parents(false)
        .git_global(false)
        .follow_links(false)
        .max_depth(Some(48))
        .filter_entry(|e| {
            e.depth() == 0 || crate::project::safe_name(&e.file_name().to_string_lossy())
        })
        .build()
        .take(30000)
        .filter_map(|e| {
            let e = e.ok()?;
            let ty = e.file_type()?;
            if e.depth() == 0 || !(ty.is_file() || ty.is_dir()) {
                return None;
            }
            let s = e.path().strip_prefix(root).ok()?.to_str()?;
            if s.chars().any(char::is_control) || s.contains('\\') {
                return None;
            }
            Some(format!("{s}{}", if ty.is_dir() { "/" } else { "" }))
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folded_history_keeps_literal_command_prefixes() {
        for prefix in ["!echo ", "/review "] {
            let mut d = Draft::default();
            let text = prefix.to_owned() + &"a".repeat(1501);
            d.paste(text.clone(), 4000000).unwrap();
            let recalled = Draft::from(d.history_text());
            assert!(recalled.command().is_none() && !recalled.text.starts_with('!'));
            assert_eq!(recalled.text.trim(), text);
        }
    }
    #[test]
    fn folded_is_atomic() {
        let mut d = Draft::default();
        let s = "中\n".repeat(21);
        d.paste(s.clone(), 4000000).unwrap();
        assert_eq!(d.text, "[Pasted text #1 +21 lines]");
        d.pos = d.left();
        assert_eq!(d.pos, 0);
        d.insert("abc");
        assert_eq!(d.expanded(), format!("abc{s}"));
        d.replace(3, d.right(), "");
        assert_eq!(d.expanded(), "abc");
    }
    #[tokio::test]
    async fn git_completion_includes_tracked_ignored_paths_but_not_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let git = |args: &[&str]| {
            let result = std::process::Command::new("git")
                .current_dir(root)
                .env_clear()
                .env("HOME", root)
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
        };
        git(&["init", "-q"]);
        std::fs::create_dir(root.join("src")).unwrap();
        for name in [
            ".env",
            ".env.local",
            "src/tracked.ts",
            "src/untracked.ts",
            "secret.key",
            "ignore.ts",
        ] {
            std::fs::write(root.join(name), "").unwrap();
        }
        git(&["add", "src/tracked.ts"]);
        std::fs::write(root.join(".gitignore"), "ignore.ts\nsrc/tracked.ts\n").unwrap();
        assert_eq!(
            git_index(root).await.unwrap(),
            [".gitignore", "src/", "src/tracked.ts", "src/untracked.ts"]
        );
    }
    #[test]
    fn ignores_secrets_and_generated() {
        let tmp = tempfile::tempdir().unwrap();
        for f in [".gitignore", ".env", "key.pem", "ignore.rs", "main.rs"] {
            std::fs::write(tmp.path().join(f), "ignore.rs").unwrap();
        }
        assert_eq!(scan(tmp.path()), ["main.rs"]);
    }
    #[test]
    fn invalid_image_rejected() {
        assert!(prepare(b"not an image".to_vec(), 4000000).is_err());
        assert!(prepare(vec![0; 20_000_001], 4000000).is_err());
    }
}

#[cfg(test)]
mod orientation_tests {
    use super::*;
    #[test]
    fn rotated_jpeg_is_oriented_before_transmission() {
        let mut jpeg = Cursor::new(vec![]);
        DynamicImage::new_rgb8(8, 4)
            .write_to(&mut jpeg, ImageFormat::Jpeg)
            .unwrap();
        // EXIF IFD0 with orientation tag 0x0112 set to 6 (90° clockwise).
        let exif=b"\xff\xe1\x00\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let mut data = jpeg.into_inner();
        data.splice(2..2, exif.iter().copied());
        let url = prepare(data, 4_000_000).unwrap();
        let encoded = url.split_once(',').unwrap().1;
        let image = image::load_from_memory(&BASE64_STANDARD.decode(encoded).unwrap()).unwrap();
        assert_eq!((image.width(), image.height()), (4, 8));
    }
}
