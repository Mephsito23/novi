use super::{Output, Versions};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;

const MAX_FILE: usize = 4_000_000;
pub(super) const MAX_OUTPUT: usize = 80_000;

// Reject links even inside the project. A nonexistent final component is allowed for create.
pub(super) fn target(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(!name.is_empty(), "empty path");
    let mut path = root.to_owned();
    let mut parts = Path::new(name).components().peekable();
    while let Some(part) = parts.next() {
        if part == Component::CurDir {
            continue;
        }
        let Component::Normal(part) = part else {
            bail!("use a project-relative path without ..")
        };
        let component = part.to_str().context("invalid path")?;
        ensure!(
            crate::project::allowed_component(component),
            "excluded path: {name}"
        );
        path.push(part);
        match path.symlink_metadata() {
            Ok(meta) => ensure!(
                meta.is_file() || meta.is_dir(),
                "links and special files are excluded: {name}"
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && parts.peek().is_none() => {}
            Err(e) => return Err(e).with_context(|| format!("resolve {name}")),
        }
    }
    Ok(path)
}

pub(super) fn text(path: &Path) -> Result<String> {
    let file = crate::platform::private_file().read(true).open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_FILE as u64,
        "expected a regular file up to 4 MB"
    );
    let mut text = String::with_capacity(meta.len() as usize);
    file.take(MAX_FILE as u64 + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() <= MAX_FILE && !text.contains('\0'),
        "binary or oversized file"
    );
    Ok(text)
}

pub(super) fn line(out: &mut String, prefix: &str, body: &str) {
    out.push_str(prefix);
    if body.len() > 2000 {
        out.push_str(&body[..body.floor_char_boundary(2000)]);
        out.push_str(" … [line truncated]");
    } else {
        out.push_str(body);
    }
    out.push('\n');
}

pub(super) fn read(
    root: &Path,
    skills: &[PathBuf],
    path: Option<String>,
    files: Option<Vec<String>>,
    offset: usize,
    limit: usize,
) -> Result<Output> {
    let names = match (path, files) {
        (Some(name), None) => vec![name],
        (None, Some(names)) if (1..=16).contains(&names.len()) => names,
        _ => bail!("provide path or 1–16 files"),
    };
    ensure!(
        offset > 0 && (1..=1000).contains(&limit),
        "offset starts at 1, limit must be 1–1000"
    );
    let mut output = Output::default();
    let out = &mut output.text;
    let mut any_read = false;
    for name in names {
        if out.len() >= MAX_OUTPUT {
            out.push_str("[batch truncated]\n");
            break;
        }
        // Skill references grant read access to that exact file, not its
        // directory. Reject a redirected parent and never grant edit credit.
        let skill = skills.iter().find(|p| p.as_os_str() == name.as_str());
        let result = if let Some(path) = skill {
            path.canonicalize()
                .map_err(anyhow::Error::from)
                .and_then(|actual| {
                    ensure!(actual == *path, "skill path changed");
                    Ok(actual)
                })
        } else {
            target(root, &name)
        }
        .and_then(|path| Ok((text(&path)?, path)));
        let (data, path) = match result {
            Ok(pair) => pair,
            Err(err) => {
                out.push_str(&format!("{name}: {err:#}\n"));
                continue;
            }
        };
        any_read = true;
        if skill.is_none() {
            output.versions.insert(path, Sha256::digest(&data).into());
        }
        let total = data.lines().count();
        out.push_str(&format!("{name} ({total} lines)\n"));
        for (i, body) in data.lines().enumerate().skip(offset - 1) {
            if i + 1 - offset >= limit || out.len() >= MAX_OUTPUT {
                out.push_str(&format!("[more at offset {}]\n", i + 1));
                break;
            }
            line(out, &format!("{} | ", i + 1), body);
        }
    }
    ensure!(any_read, "{}", out.trim_end());
    Ok(output)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    pub old: String,
    pub new: String,
}

pub(super) fn replace(original: &str, edits: Vec<Edit>) -> Result<String> {
    ensure!((1..=100).contains(&edits.len()), "provide 1–100 edits");
    let crlf = original.contains("\r\n") && !original.replace("\r\n", "").contains('\n');
    let normalize = |s: String| {
        if crlf {
            s.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            s
        }
    };
    let mut content = original.to_owned();
    for (index, edit) in edits.into_iter().enumerate() {
        let old = normalize(edit.old);
        let new = normalize(edit.new);
        ensure!(!old.is_empty(), "old must not be empty");
        let start = content
            .find(&old)
            .with_context(|| format!("edit {}: no match", index + 1))?;
        ensure!(
            content.rfind(&old) == Some(start),
            "edit {}: multiple matches",
            index + 1
        );
        content.replace_range(start..start + old.len(), &new);
        ensure!(content.len() <= MAX_FILE, "result exceeds 4 MB");
    }
    Ok(content)
}

pub(super) struct Change {
    path: PathBuf,
    before: Option<[u8; 32]>,
    staged: NamedTempFile,
}
impl Change {
    pub fn commit(self, versions: &Versions) -> Result<()> {
        let parent = self.path.parent().context("missing parent")?;
        ensure!(parent.canonicalize()? == parent, "target directory changed");
        if let Some(before) = self.before {
            ensure!(
                versions.get(&self.path) == Some(&before),
                "file changed or not read yet; read it before editing"
            );
            let latest: [u8; 32] = Sha256::digest(text(&self.path)?).into();
            ensure!(latest == before, "file changed during edit; read it again");
            self.staged.persist(self.path)?;
        } else {
            self.staged.persist_noclobber(self.path)?;
        }
        Ok(())
    }
}

pub(super) fn prepare(
    root: &Path,
    name: &str,
    overwrite: bool,
    build: impl FnOnce(&str) -> Result<String>,
) -> Result<Output> {
    let path = target(root, name)?;
    let parent = path.parent().context("missing parent")?;
    ensure!(
        path != root && parent.canonicalize()? == parent,
        "invalid parent"
    );
    let original = if overwrite {
        text(&path).with_context(|| format!("read {name}"))?
    } else {
        ensure!(
            !path.try_exists()?,
            "{name} already exists; read and use overwrite=true to replace"
        );
        String::new()
    };
    let content = build(&original)?;
    ensure!(
        content.len() <= MAX_FILE && !content.contains('\0'),
        "binary or oversized result"
    );
    let mut staged = NamedTempFile::new_in(parent)?;
    staged.write_all(content.as_bytes())?;
    let mut summary = format!("{name} · {} bytes", content.len());
    if overwrite {
        let perms = fs::metadata(&path)?.permissions();
        ensure!(!perms.readonly(), "read-only file");
        staged.as_file().set_permissions(perms)?;
        if original.len() + content.len() <= 500_000 {
            let diff = similar::TextDiff::configure()
                .timeout(Duration::from_millis(100))
                .diff_lines(&original, &content);
            summary.push('\n');
            summary.push_str(&diff.unified_diff().context_radius(2).to_string());
        } else {
            summary.push_str(" [diff omitted for large file]");
        }
    }
    let before = overwrite.then(|| Sha256::digest(&original).into());
    let versions = Versions::from([(path.clone(), Sha256::digest(&content).into())]);
    Ok(Output {
        text: summary,
        versions,
        change: Some(Change {
            path,
            before,
            staged,
        }),
        ..Output::default()
    })
}
