use super::*;
use anyhow::bail;
use base64::prelude::*;
use image::{DynamicImage, ImageFormat, ImageReader};
use std::{
    fs,
    io::{Cursor, Read},
    path::Path,
    sync::Arc,
};

#[derive(Clone)]
struct Block {
    start: usize,
    end: usize,
    data: Arc<str>,
    image: bool,
}
#[derive(Clone, Default)]
pub struct Draft {
    pub text: String,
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
impl Draft {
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
        if !self.text.is_empty() {
            self.insert("\n\n");
        }
        for b in &mut other.blocks {
            b.start += self.pos;
            b.end += self.pos;
        }
        self.insert(&other.text);
        self.blocks.extend(other.blocks);
        for i in 0..2 {
            self.next[i] = self.next[i].max(other.next[i]);
        }
    }
    pub fn expanded(&self) -> String {
        let mut text = self.text.clone();
        for b in self.blocks.iter().rev().filter(|b| !b.image) {
            text.replace_range(b.start..b.end, &b.data);
        }
        text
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
                data: data.into(),
                image,
            },
        );
    }
    pub(super) fn paste(&mut self, text: String) -> Result<()> {
        if let Some(path) = image_path(&text) {
            ensure!(self.images().count() < 8, "8 images per message");
            self.block(project_image(&path)?, true, 0);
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
    pub(super) fn clipboard(&mut self) -> Result<()> {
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
        self.block(encode(img.into(), false)?, true, 0);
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
        if let Some(b) = self.blocks.iter().find(|b| b.start == self.pos) {
            return b.end;
        }
        self.pos
            + self.text[self.pos..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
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
        for (i, g) in self.text.grapheme_indices(true) {
            if g != "\n" && col + g.width() > width {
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
                col += g.width();
            }
        }
        let (row, col) = cursor.unwrap_or((rows.len() - 1, col));
        (rows, row, col)
    }
}

fn image_path(text: &str) -> Option<std::path::PathBuf> {
    let text = text.trim();
    if text.contains('\n') || text.len() > 4096 {
        return None;
    }
    let args = shlex::split(text)?;
    let [path] = args.as_slice() else { return None };
    let p = Path::new(path);
    if !matches!(
        p.extension()?.to_str()?.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp"
    ) || !p.exists()
    {
        return None;
    }
    Some(p.into())
}
pub fn project_image(path: &Path) -> Result<String> {
    use std::os::unix::fs::OpenOptionsExt;
    let root = std::env::current_dir()?;
    let actual = path.canonicalize()?;
    ensure!(
        actual.starts_with(&root) && actual.is_file(),
        "image must be a project file"
    );
    let mut data = vec![];
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&actual)?;
    ensure!(file.metadata()?.is_file(), "image must be a regular file");
    file.take(20_000_001).read_to_end(&mut data)?;
    prepare(data)
}
fn prepare(data: Vec<u8>) -> Result<String> {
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
    let img = reader().decode()?;
    if data.len() <= 4_000_000 && w.max(h) <= 4096 {
        return Ok(url(format, &data));
    }
    encode(img, format == ImageFormat::Jpeg)
}
fn url(format: ImageFormat, data: &[u8]) -> String {
    format!(
        "data:{};base64,{}",
        format.to_mime_type(),
        BASE64_STANDARD.encode(data)
    )
}
fn encode(mut img: DynamicImage, jpeg: bool) -> Result<String> {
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
        if out.position() <= 4_000_000 {
            return Ok(url(format, out.get_ref()));
        }
        let scale = (4_000_000. / out.position() as f64).sqrt().min(0.9);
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
}
impl Index {
    pub fn matches(&mut self, q: &str) -> Vec<(String, String)> {
        if self.loaded.is_none_or(|t| t.elapsed().as_secs() > 15) {
            self.paths = scan(Path::new("."));
            self.loaded = Some(Instant::now());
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
fn scan(root: &Path) -> Vec<String> {
    ignore::WalkBuilder::new(root)
        .require_git(false)
        .parents(false)
        .git_global(false)
        .follow_links(false)
        .max_depth(Some(48))
        .filter_entry(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            !matches!(
                n.as_str(),
                "target"
                    | "dist"
                    | "build"
                    | "node_modules"
                    | "vendor"
                    | "id_rsa"
                    | "id_ed25519"
                    | "credentials.json"
            ) && !n.ends_with(".pem")
                && !n.ends_with(".key")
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
    fn folded_is_atomic() {
        let mut d = Draft::default();
        let s = "中\n".repeat(21);
        d.paste(s.clone()).unwrap();
        assert_eq!(d.text, "[Pasted text #1 +21 lines]");
        d.pos = d.left();
        assert_eq!(d.pos, 0);
        d.insert("abc");
        assert_eq!(d.expanded(), format!("abc{s}"));
        d.replace(3, d.right(), "");
        assert_eq!(d.expanded(), "abc");
    }
    #[test]
    fn ignores_secrets_and_generated() {
        let tmp = tempfile::tempdir().unwrap();
        for f in [".gitignore", ".env", "key.pem", "ignore.rs", "main.rs"] {
            fs::write(tmp.path().join(f), "ignore.rs").unwrap();
        }
        assert_eq!(scan(tmp.path()), ["main.rs"]);
    }
    #[test]
    fn invalid_image_rejected() {
        assert!(prepare(b"not an image".to_vec()).is_err());
        assert!(prepare(vec![0; 20_000_001]).is_err());
    }
}
