//! Keep only redacted tool metadata, never whole commands, file bodies or tool output.
use crate::{bash, policy, project};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::PathBuf, time::SystemTime};

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Evidence {
    pub succeeded: usize,
    #[serde(default)]
    pub bash_succeeded: bool,
    #[serde(default)]
    pub inspected: bool,
    pub failed: usize,
    pub changed: Vec<String>,
    pub unresolved: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    reverified: BTreeMap<String, String>,
    #[serde(skip)]
    pub(super) probes: Option<super::probes::Probes>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    missing_reads: Vec<String>,
    recent: Vec<String>,
    #[serde(skip)]
    active: Option<(String, String, Vec<String>)>,
    #[serde(skip)]
    pub ran_bash: bool,
}

impl Evidence {
    pub(super) fn observe(&mut self, event: &Value) -> std::io::Result<()> {
        self.record(event);
        if event["type"] == "tool_end"
            && matches!(event["status"].as_str(), Some("unknown" | "timeout"))
        {
            return Err(std::io::Error::other(
                "uncertain tool outcome; inspect changes before resuming",
            ));
        }
        Ok(())
    }
    fn record(&mut self, event: &Value) {
        match event["type"].as_str() {
            Some("tool_start") => {
                let name = event["name"].as_str().unwrap_or_default();
                let args = &event["args"];
                let mut paths = Vec::new();
                for field in ["path", "from", "to"] {
                    if let Some(path) = args[field].as_str() {
                        paths.push(if name == "read" {
                            path.to_owned()
                        } else {
                            path.chars().take(384).collect()
                        });
                    }
                }
                let (identity, label) = if let Some(cmd) = args["command"].as_str() {
                    if name == "bash"
                        && let Some(probes) = &mut self.probes
                    {
                        probes.start(cmd);
                    }
                    (
                        cmd.to_owned(),
                        format!("bash {}", bash::command_names(cmd, None).join(",")),
                    )
                } else {
                    // An edit and a replacement of the same target can repair one another.
                    let tool = if matches!(name, "edit" | "write") {
                        "write"
                    } else {
                        name
                    };
                    (
                        format!(
                            "{tool}:{}",
                            if paths.is_empty() {
                                args.to_string()
                            } else {
                                paths.join(" -> ")
                            }
                        ),
                        if let Some(files) = args["files"].as_array() {
                            let names = files.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                            format!("{name} [{}]", names.join(", "))
                        } else if paths.is_empty() {
                            name.to_owned()
                        } else {
                            format!("{name} {}", paths.join(" -> "))
                        },
                    )
                };
                let id = format!("{:x}", Sha256::digest(identity));
                if name == "read"
                    && let Some(files) = args["files"].as_array()
                {
                    paths.extend(files.iter().filter_map(Value::as_str).map(str::to_owned));
                }
                self.active = Some((id, label.chars().take(256).collect(), paths));
            }
            Some("tool_end") => {
                let Some((id, label, paths)) = self.active.take() else {
                    return;
                };
                let status = event["status"].as_str().unwrap_or("unknown");
                if event["name"] == "bash"
                    && let Some(probes) = &mut self.probes
                {
                    probes.finish(&id, event);
                }
                if let Some(reads) = event["read_results"].as_array() {
                    self.record_reads(&id, &paths, reads);
                    return;
                }
                self.ran_bash |=
                    event["name"] == "bash" && matches!(status, "succeeded" | "failed");
                let code = event["exit_code"]
                    .as_i64()
                    .map(|n| format!(" exit {n}"))
                    .unwrap_or_default();
                let detail = format!("{label}: {status}{code}");
                if status == "succeeded" {
                    self.succeeded += 1;
                    self.bash_succeeded |= event["name"] == "bash";
                    self.inspected |= event["name"]
                        .as_str()
                        .is_some_and(|name| policy::READ_TOOLS.contains(&name));
                    self.unresolved.remove(&id);
                    if event["change"].is_string() {
                        for path in paths {
                            self.record_change(path);
                        }
                    }
                } else {
                    self.failed += 1;
                    self.unresolved.insert(id, detail.clone());
                }
                self.note(detail);
            }
            _ => {}
        }
    }
    fn note(&mut self, detail: String) {
        if self.recent.len() == 12 {
            self.recent.remove(0);
        }
        self.recent.push(detail);
    }
    fn record_reads(&mut self, batch: &str, paths: &[String], reads: &[Value]) {
        // Count a mixed call once in each category. Only attempted paths can clear failures.
        if reads.iter().any(|r| r == "succeeded") {
            self.inspected = true;
            self.succeeded += 1;
        }
        if reads.iter().any(|r| r != "succeeded") {
            self.failed += 1;
        } else if reads.len() == paths.len() {
            self.unresolved.remove(batch); // Older checkpoints keyed failures by the entire batch.
        }
        for (path, outcome) in paths.iter().zip(reads) {
            let id = format!("{:x}", Sha256::digest(format!("read:{path}")));
            let label = path.chars().take(240).collect::<String>();
            let detail = match outcome.as_str() {
                Some("succeeded") => {
                    self.unresolved.remove(&id);
                    format!("read {label}: succeeded")
                }
                Some("missing") => {
                    let detail = format!("read {label}: not found");
                    if self.missing_reads.len() < 16 && !self.missing_reads.contains(&detail) {
                        self.missing_reads.push(detail.clone());
                    }
                    detail
                }
                _ => {
                    let detail = format!("read {label}: failed");
                    self.unresolved.insert(id, detail.clone());
                    detail
                }
            };
            self.note(detail);
        }
    }
    pub(super) fn inherit(&mut self, prev: &Self, analysis: bool) {
        self.unresolved.clone_from(&prev.unresolved);
        // Older batches had no path or error kind. Retire only their anonymous read
        // markers after a clean independent analysis. Keep the original history intact.
        if analysis && prev.failed == 0 && prev.succeeded > 0 {
            self.unresolved.retain(|_, label| label != "read ");
        }
    }
    pub(super) fn accept_rechecks(&mut self) -> Option<super::probes::Dispute> {
        if self.bash_succeeded
            && self.changed.is_empty()
            && let Some(mut probes) = self.probes.take()
        {
            for (failed, replacement) in probes.resolved() {
                if !self.unresolved.contains_key(&replacement)
                    && self.unresolved.remove(&failed).is_some()
                {
                    self.reverified.insert(failed, replacement);
                }
            }
            return probes.dispute(&self.unresolved);
        }
        None
    }
    pub(super) fn failure_reason(&self) -> String {
        let mut details = self
            .unresolved
            .values()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        if self.unresolved.len() > 3 {
            details.push_str(&format!(" (+{} more)", self.unresolved.len() - 3));
        }
        format!("Unresolved tool failures: {details}. Verify the fix before reporting completion.")
    }
    fn record_change(&mut self, path: String) {
        if self.changed.len() < 64 && !self.changed.contains(&path) {
            self.changed.push(path);
        }
    }
    pub fn compare(&mut self, before: Snapshot, after: Snapshot, key: Option<&str>) {
        for path in before.keys().chain(after.keys()) {
            if before.get(path) != after.get(path) {
                let mut safe = bash::redact_output(path);
                if let Some(k) = key {
                    safe = safe.replace(k, "[redacted]");
                }
                self.record_change(safe.chars().take(384).collect());
                if self.changed.len() == 64 {
                    break;
                }
            }
        }
    }
}

#[test]
fn only_attempted_paths_can_clear_batch_failures() {
    let mut evidence = Evidence::default();
    let prefix = "parent/".repeat(60);
    let file = format!("{prefix}first");
    let other = format!("{prefix}second");
    let mut read = |args: Value, outcomes: Value| {
        evidence.record(&serde_json::json!({"type":"tool_start", "name":"read", "args":args}));
        evidence.record(
            &serde_json::json!({"type":"tool_end", "name":"read", "read_results":outcomes}),
        );
        evidence.unresolved.len()
    };
    assert_eq!(
        read(
            serde_json::json!({"path":file}),
            serde_json::json!(["failed"])
        ),
        1
    );
    assert_eq!(
        read(
            serde_json::json!({"files":[other,file]}),
            serde_json::json!(["succeeded"])
        ),
        1
    );
    assert_eq!(
        read(
            serde_json::json!({"files":[file]}),
            serde_json::json!(["succeeded"])
        ),
        0
    );
}

#[test]
fn only_expire_anonymous_legacy_reads_after_clean_analysis() {
    let mut prior = Evidence {
        succeeded: 2,
        failed: 1,
        unresolved: BTreeMap::from([
            ("batch".into(), "read ".into()),
            ("single".into(), "read rules.md".into()),
            ("denied".into(), "read [rules.md]: denied".into()),
            ("command".into(), "bash cargo".into()),
            ("write".into(), "edit lib.rs".into()),
        ]),
        ..Default::default()
    };
    let mut next = Evidence::default();
    next.inherit(&prior, true);
    assert_eq!(next.unresolved, prior.unresolved);
    prior.failed = 0;
    next.inherit(&prior, false);
    assert_eq!(next.unresolved, prior.unresolved);
    next.inherit(&prior, true);
    prior.unresolved.remove("batch");
    assert_eq!(next.unresolved, prior.unresolved);
}

// Bash doesn't emit native file events. Compare project metadata, not Git HEAD:
// pre-existing edits are not progress, and the workspace need not be a repository.
pub(super) type Snapshot = BTreeMap<String, (u64, SystemTime)>;
pub(super) async fn snapshot(root: PathBuf) -> Result<Snapshot> {
    if !policy::allows("bash") || !policy::allows("glob") {
        return Ok(Snapshot::new());
    }
    Ok(tokio::task::spawn_blocking(move || {
        let mut files = Snapshot::new();
        for entry in ignore::WalkBuilder::new(&root)
            .require_git(false)
            .parents(false)
            .git_global(false)
            .follow_links(false)
            .filter_entry(|e| {
                e.depth() == 0 || e.file_name().to_str().is_some_and(project::safe_name)
            })
            .build()
            .flatten()
        {
            if entry.file_type().is_some_and(|ty| ty.is_file())
                && let Ok(m) = entry.metadata()
                && let Ok(time) = m.modified()
                && let Ok(path) = entry.path().strip_prefix(&root)
                && let Some(name) = path.to_str()
            {
                files.insert(name.to_owned(), (m.len(), time));
            }
        }
        files
    })
    .await?)
}
