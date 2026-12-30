use super::{Agent, Limit};
use crate::{cli::events, tui};
use anyhow::{Result, ensure};
use std::path::PathBuf;

/// A submitted message borrows attachment data, never the editor or its cursor.
#[derive(Default)]
pub(crate) struct TaskInput<'a> {
    pub text: &'a str,
    pub images: Vec<(&'a str, String)>,
    pub history: String,
    pub skill_refs: &'a [PathBuf],
    pub queued: bool,
    pub shared_shell: bool,
}

impl<'a> From<&'a str> for TaskInput<'a> {
    fn from(text: &'a str) -> Self {
        Self {
            text,
            ..Self::default()
        }
    }
}

impl Agent {
    pub(super) fn start_task(&mut self, input: &TaskInput<'_>) -> Result<()> {
        ensure!(self.can_submit()?, Limit::Turns(self.max_turns));
        self.turn_skills.clear();
        self.turn_skills.extend_from_slice(input.skill_refs);
        let workspace = self.session.info.remote.as_ref().map(|remote| {
            let environment = if remote.active {
                let mode = if remote.portable {
                    " Portable mode: use read, edit, write, mkdir, move (requires exclusive rename), delete, search (Python regex), glob, view_image and bash directly. Search and glob do not honor .gitignore. No ast_search, symbols or n-prefixed Bash helpers."
                } else { "" };
                format!("Remote SSH workspace: {:?}. Project tools and Bash run there. Use project-relative paths, not ssh. Read referenced local SKILL.md files by their exact absolute paths in separate read calls. The session transcript, local MCP services and local skills are not available in remote Bash.{mode}", remote.label())
            } else {
                format!("SSH disconnected. All tools now run locally in {:?}.", self.session.info.cwd.as_deref().unwrap_or_else(|| std::path::Path::new(".")))
            };
            format!("<context>\n<environment>\n{environment} This replaces earlier workspace information.\n</environment>\n</context>\n\n")
        });
        self.session.start(
            &self.model,
            input,
            self.initial_context.as_deref().or(workspace.as_deref()),
            || {
                if input.queued {
                    events::applied(true)
                } else {
                    Ok(())
                }
            },
        )?;
        self.initial_context = None;
        tui::usage(self.footer());
        Ok(())
    }

    // Acknowledge only after the message or the containing tool batch is durable.
    pub(super) fn acknowledge_steering(&mut self, indices: &[usize]) {
        tui::consume_steered(indices, &mut self.turn_skills);
    }

    pub(super) fn receive_followups(&mut self) -> Result<()> {
        for item in tui::queued() {
            self.ui.user(item.display());
            let mut line = item.draft;
            line.queued = true;
            self.turn_skills.extend_from_slice(&line.skill_refs);
            for label in line.labels() {
                self.ui.notice(&label);
            }
            let input = line.submission(&item.message);
            self.session
                .start(&self.model, &input, None, || events::applied(false))?;
        }
        Ok(())
    }
}
