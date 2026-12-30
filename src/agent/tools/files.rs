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

#[derive(Debug)]
pub(super) struct ReadFailure {
    message: String,
    pub outcomes: Vec<&'static str>,
}

impl std::fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ReadFailure {}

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
                let missing = err
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                output
                    .reads
                    .push(if missing { "missing" } else { "failed" });
                out.push_str(&format!("{name}: {err:#}\n"));
                continue;
            }
        };
        output.reads.push("succeeded");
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
    if !output.reads.contains(&"succeeded") {
        return Err(ReadFailure {
            message: out.trim_end().to_owned(),
            outcomes: output.reads,
        }
        .into());
    }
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

pub(super) enum Change {
    Write {
        path: PathBuf,
        before: Option<[u8; 32]>,
        staged: NamedTempFile,
    },
    Manage {
        path: PathBuf,
        to: Option<PathBuf>,
        create: bool,
    },
}

pub(super) fn manage(root: &Path, name: &str, to: Option<&str>, create: bool) -> Result<Output> {
    let resolve = |s: &str| -> Result<PathBuf> {
        let path = target(root, s)?;
        ensure!(
            path != root && crate::policy::writable(s),
            "invalid management target"
        );
        Ok(path)
    };
    let path = resolve(name)?;
    let destination = to.map(resolve).transpose()?;
    Ok(Output {
        text: to.map_or_else(|| name.to_owned(), |dest| format!("{name} → {dest}")),
        change: Some(Change::Manage {
            path,
            to: destination,
            create,
        }),
        ..Output::default()
    })
}

fn check_parent(path: &Path) -> Result<()> {
    let parent = path.parent().context("missing parent")?;
    ensure!(parent.canonicalize()? == parent, "target directory changed");
    Ok(())
}

// Directory moves must respect every descendant's read version and both path policies.
fn verify_move_contents(
    from: &Path,
    to: &Path,
    versions: &Versions,
    stopped: impl Fn() -> bool,
) -> Result<()> {
    let root = std::env::current_dir()?.canonicalize()?;
    let mut pending = vec![from.to_owned()];
    let mut entries = 0;
    let mut bytes = 0;
    while let Some(dir) = pending.pop() {
        for child in fs::read_dir(&dir)? {
            ensure!(!stopped(), "directory verification cancelled");
            let path = child?.path();
            let dest = to.join(path.strip_prefix(from)?);
            for p in [&path, &dest] {
                let rel = p.strip_prefix(&root)?.to_str().context("invalid path")?;
                ensure!(
                    crate::policy::writable(rel),
                    "directory contains a protected path"
                );
            }
            let rel = path.strip_prefix(&root)?.to_str().context("invalid path")?;
            target(&root, rel)?;
            let meta = path.symlink_metadata()?;
            entries += 1;
            bytes += meta.len();
            ensure!(
                entries <= 1024 && bytes <= 16_000_000,
                "move a smaller subtree"
            );
            if meta.is_dir() {
                pending.push(path);
            } else {
                verify_file(&path, versions)?;
            }
        }
    }
    Ok(())
}
#[test]
fn late_change_after_worker_verification_prevents_move() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let path = root.join("source");
    let to = root.join("dest");
    fs::write(&path, "old").unwrap();
    let versions = Versions::from([(path.clone(), Sha256::digest("old").into())]);
    let change = Change::Manage {
        path: path.clone(),
        to: Some(to.clone()),
        create: false,
    };
    let plan = change.verify(&versions, || false).unwrap();
    fs::write(&path, "user revision").unwrap();
    assert!(plan.commit().unwrap_err().to_string().contains("changed"));
    assert_eq!(fs::read_to_string(path).unwrap(), "user revision");
    assert!(!to.exists());
}
#[test]
fn cancelled_tree_verification_never_moves_the_source() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("source");
    let to = tmp.path().join("dest");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("file"), "preserve").unwrap();
    let change = Change::Manage {
        path: path.clone(),
        to: Some(to.clone()),
        create: false,
    };
    let error = change.verify(&Versions::new(), || true).err().unwrap();
    assert!(error.to_string().contains("cancelled"));
    assert_eq!(fs::read_to_string(path.join("file")).unwrap(), "preserve");
    assert!(!to.exists());
}
fn verify_file(path: &Path, versions: &Versions) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && !meta.permissions().readonly(),
        "expected a writable regular file"
    );
    let hash: [u8; 32] = Sha256::digest(text(path)?).into();
    ensure!(
        versions.get(path) == Some(&hash),
        "file changed or not read yet; read it before moving or deleting"
    );
    Ok(())
}
fn move_exclusive(from: &Path, to: &Path) -> Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        ensure!(
            from.is_file(),
            "moving a directory is not supported on this platform"
        );
        fs::hard_link(from, to)?;
        fs::remove_file(from).context("destination created, source removal failed")?;
    }
    Ok(())
}
// Keep the slow tree walk and content checks in the worker. A dropped
// receiver discards this plan; the worker never renames or deletes paths.
pub(super) struct Verified {
    change: Change,
    original: Option<fs::Metadata>,
}
impl Change {
    pub fn verify(self, versions: &Versions, stopped: impl Fn() -> bool) -> Result<Verified> {
        let original = match &self {
            Self::Write {
                path,
                before: Some(before),
                ..
            } => {
                ensure!(
                    versions.get(path) == Some(before),
                    "file changed or not read yet; read it before editing"
                );
                let meta = path.symlink_metadata()?;
                let latest: [u8; 32] = Sha256::digest(text(path)?).into();
                ensure!(latest == *before, "file changed during edit; read it again");
                Some(meta)
            }
            Self::Manage {
                path,
                to,
                create: false,
            } => {
                let meta = path.symlink_metadata()?;
                if meta.is_dir() {
                    if let Some(dest) = to {
                        verify_move_contents(path, dest, versions, stopped)?;
                    }
                } else {
                    verify_file(path, versions)?;
                }
                Some(meta)
            }
            _ => None,
        };
        Ok(Verified {
            change: self,
            original,
        })
    }
}
impl Verified {
    pub fn commit(self) -> Result<()> {
        let path = match &self.change {
            Change::Write { path, .. } | Change::Manage { path, .. } => path,
        };
        check_parent(path)?;
        if let Some(before) = &self.original {
            let now = path.symlink_metadata()?;
            ensure!(
                before.file_type() == now.file_type()
                    && before.len() == now.len()
                    && before.modified()? == now.modified()?
                    && before.permissions() == now.permissions(),
                "target changed during verification"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(
                    (
                        before.dev(),
                        before.ino(),
                        before.ctime(),
                        before.ctime_nsec()
                    ) == (now.dev(), now.ino(), now.ctime(), now.ctime_nsec()),
                    "target replaced during verification"
                );
            }
        }
        let (path, before, staged) = match self.change {
            Change::Write {
                path,
                before,
                staged,
            } => (path, before, staged),
            Change::Manage { path, to, create } => {
                if create {
                    return Ok(fs::create_dir(path)?);
                }
                let meta = self.original.context("missing verification")?;
                if let Some(to) = to {
                    check_parent(&to)?;
                    move_exclusive(&path, &to)?;
                } else if meta.is_dir() {
                    fs::remove_dir(path)?;
                } else {
                    fs::remove_file(path)?;
                }
                return Ok(());
            }
        };
        if before.is_some() {
            staged.persist(path)?;
        } else {
            staged.persist_noclobber(path)?;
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
        change: Some(Change::Write {
            path,
            before,
            staged,
        }),
        ..Output::default()
    })
}
