//! Stable IDs come from the controller, not from task titles or model-generated IDs.
use super::{Evidence, State};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    #[default]
    Change,
    Analysis,
    Verify,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Proposal {
    Title(String),
    Detail {
        title: String,
        id: Option<usize>,
        kind: Option<Kind>,
    },
}

#[derive(Serialize, Deserialize)]
pub(super) struct Task {
    pub id: usize,
    pub title: String,
    pub kind: Kind,
    changed: bool,
    #[serde(default)]
    pub reopens: usize,
    // One-based session number of the blocker, even after other work intervenes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_at: Option<usize>,
}
impl Task {
    pub fn record(&mut self, evidence: &Evidence) {
        self.changed |= !evidence.changed.is_empty();
    }
    pub fn missing_evidence(
        &self,
        evidence: &Evidence,
        already_satisfied: bool,
    ) -> Option<&'static str> {
        if already_satisfied {
            return if self.kind != Kind::Change {
                Some("Only a change milestone can report already_satisfied.")
            } else if self.changed {
                Some(
                    "already_satisfied requires an unchanged workspace. Use done for completed edits.",
                )
            } else if !evidence.inspected {
                Some("already_satisfied requires a successful native inspection in this session.")
            } else {
                None
            };
        }
        match self.kind {
            Kind::Change if !self.changed => Some(
                "No file change recorded for this milestone. Inspect the workspace and use native tools.",
            ),
            Kind::Verify if !evidence.bash_succeeded => {
                Some("Verification needs a successful authorized Bash command.")
            }
            _ => None,
        }
    }
}

// Validate the whole decision before moving work. Never drop omitted gates.
pub(super) fn schedule(pending: &mut [Task], ready: &[usize]) -> Result<()> {
    ensure!(
        !ready.is_empty() && ready.len() <= pending.len(),
        "Expected pending IDs in ready"
    );
    for (i, &id) in ready.iter().enumerate() {
        ensure!(
            pending.iter().any(|t| t.id == id),
            "Unknown pending task ID"
        );
        ensure!(!ready[..i].contains(&id), "Duplicate ready task ID");
    }
    pending.sort_by_key(|t| {
        ready
            .iter()
            .position(|&id| t.id == id)
            .unwrap_or(ready.len())
    });
    for task in &mut pending[..ready.len()] {
        task.deferred_at = None;
    }
    Ok(())
}

pub(super) fn prepare(
    pending: &mut Vec<Task>,
    done: &[Task],
    proposals: Vec<Proposal>,
) -> Result<()> {
    let parent = pending
        .first()
        .context("Prerequisites need a pending milestone")?;
    // No reopening, renaming, or escalating a read-only task via a prerequisite.
    let mut tasks = queue(&mut Vec::new(), proposals)?;
    let existing = done.iter().chain(pending.iter());
    let last = existing.clone().map(|t| t.id).max().unwrap_or_default();
    for task in &mut tasks {
        ensure!(
            task.kind == Kind::Analysis || task.kind == parent.kind,
            "Prerequisite must be analysis or the original kind"
        );
        ensure!(
            !existing.clone().any(|t| t.title == task.title),
            "Duplicate milestone"
        );
        task.id = last.checked_add(task.id).context("milestone ID overflow")?;
    }
    pending.splice(..0, tasks);
    Ok(())
}

// Older checkpoints held arrays of titles only.
pub(super) fn load<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Vec<Task>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Title(String),
        Task(Task),
    }
    Ok(Vec::<Saved>::deserialize(de)?
        .into_iter()
        .map(|s| match s {
            Saved::Task(t) => t,
            Saved::Title(title) => Task {
                id: 0,
                title,
                kind: Kind::Change,
                changed: false,
                reopens: 0,
                deferred_at: None,
            },
        })
        .collect())
}

pub(super) fn queue(done: &mut Vec<Task>, proposals: Vec<Proposal>) -> Result<Vec<Task>> {
    ensure!(
        (1..=64).contains(&proposals.len()),
        "Expected 1–64 milestones"
    );
    let mut next = done.iter().map(|t| t.id).max().unwrap_or_default();
    let mut tasks = Vec::<Task>::new();
    for p in proposals {
        let (title, id, kind) = match p {
            Proposal::Title(title) => (title, None, None),
            Proposal::Detail { title, id, kind } => (title, id, kind),
        };
        let title = title.trim().to_owned();
        ensure!(
            !title.is_empty() && title.len() <= 1024,
            "Invalid milestone title"
        );
        let prior = match id {
            Some(id) => Some(
                done.iter()
                    .find(|t| t.id == id)
                    .context("Only completed milestone IDs may be reopened")?,
            ),
            None => done.iter().find(|t| t.title == title),
        };
        let (id, kind) = if let Some(prior) = prior {
            ensure!(
                kind.is_none_or(|k| k == prior.kind),
                "Reopened milestone cannot change kind"
            );
            (prior.id, prior.kind)
        } else {
            next = next.checked_add(1).context("milestone ID overflow")?;
            (next, kind.unwrap_or_default())
        };
        ensure!(
            !tasks.iter().any(|t| t.id == id || t.title == title),
            "Duplicate milestone"
        );
        tasks.push(Task {
            id,
            title,
            kind,
            changed: false,
            reopens: prior.map_or(0, |t| t.reopens.saturating_add(1)),
            deferred_at: None,
        });
    }
    // Validate the whole report before moving any completed item back to pending.
    done.retain(|d| !tasks.iter().any(|t| t.id == d.id));
    Ok(tasks)
}

impl State {
    pub(super) fn upgrade_tasks(&mut self) {
        for (i, task) in self.done.iter_mut().chain(&mut self.pending).enumerate() {
            if task.id == 0 {
                task.id = i + 1;
            }
        }
    }
    // Keep compact decision and failure notes in addition to the last four full reports.
    pub(super) fn memory(&self) -> Vec<Value> {
        let mut notes = Vec::new();
        let mut remaining = 12_000;
        for e in self
            .history
            .iter()
            .filter(|e| e.phase == "worker" && e.outcome.is_some())
        {
            let note = json!({"id":e.task_id,"note":e.summary.chars().take(256).collect::<String>(),
                "error":e.check_error.as_deref().map(|s|s.chars().take(128).collect::<String>()),
                "changes":e.evidence.changed.len(),"failures":e.evidence.failed});
            let len = note.to_string().len();
            if len > remaining {
                break;
            }
            remaining -= len;
            notes.push(note);
        }
        notes
    }
}
