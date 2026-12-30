//! Session actions outside the task loop.
use super::{Agent, TaskInput};
use crate::{bash, config::Config, tui};
use anyhow::Result;
use serde_json::json;
use std::collections::HashSet;

impl Agent {
    pub(super) fn schedule_title(&mut self, task: &str, reply: &str, remaining: usize) {
        if self.model.config.auto_titles
            && self.check_budget().is_ok()
            && tui::active()
            && remaining > 0
            && self.title_candidate
        {
            self.title_candidate = false;
            self.pending_title = Some((
                task.chars().take(512).collect(),
                reply.chars().take(512).collect(),
            ));
        }
    }
    pub async fn title_while_idle(&mut self) {
        let Some((asked, said)) = self.pending_title.take() else {
            return;
        };
        let request = self.model.title(&asked, &said);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            self.session
                .info
                .during_request(&self.session.transcript.dir, request),
        )
        .await;
        if let Ok(Ok(response)) = result {
            self.account(&response.usage);
            if let Ok(turn) = response.digest(&mut HashSet::new())
                && turn.calls.is_empty()
                && !turn.incomplete
                && !turn.reply.trim().is_empty()
            {
                let name = self.model.redact(turn.reply);
                match self.session.rename(&name) {
                    Ok(()) => {
                        self.ui
                            .notice(&format!("Session title: {}", self.session.info.title));
                        tui::usage(self.footer());
                        return;
                    }
                    Err(err) => self.ui.notice(&format!("Title not saved: {err}")),
                }
            }
        }
        if let Err(err) = self.session.save_info() {
            self.ui.notice(&format!("Title usage not saved: {err}"));
        }
        tui::usage(self.footer());
    }
    pub fn switch_model(&mut self, mut cfg: Config) {
        cfg.progress_updates = self.model.config.progress_updates;
        if self.session.info.model != cfg.model || self.model.config.provider != cfg.provider {
            self.session.info.clear_context_usage();
            self.context_estimate = None;
            self.warned = false;
        }
        self.model.config = cfg;
    }
    pub fn keep_interrupted(&mut self) -> Result<()> {
        let partial = tui::interrupted();
        if partial.trim().is_empty() {
            return Ok(());
        }
        let partial = self.model.redact(partial);
        self.session.append(vec![json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":format!("{partial}\n[interrupted]")} ]})])
    }
    pub fn workspace_changed(&mut self) {
        self.versions.clear();
        self.initial_context = None;
    }
    pub async fn shell(&mut self, cmd: &str) -> Result<()> {
        let out = self
            .ui
            .activity("Running Bash")
            .wait(bash::execute(
                cmd,
                Some(&self.session.transcript.dir),
                120,
                self.model.config.key.as_deref(),
                self.session.info.ssh(),
            ))
            .await?;
        let cmd = self.model.redact(cmd.to_owned());
        let out = self.model.redact(out);
        let file = bash::archive(&self.session.transcript.dir, &out);
        if self.ui.live && !tui::active() {
            self.ui.result(&out, None);
        } else {
            tui::shell_output(out.clone());
        }
        let text = format!(
            "I ran this command myself:\n$ {cmd}\n{}",
            bash::truncate_middle(
                out,
                self.model.config.tool_output_max_chars,
                file.as_deref()
            )
        );
        self.session.start(
            &self.model,
            &TaskInput {
                text: &text,
                shared_shell: true,
                ..Default::default()
            },
            None,
            || Ok(()),
        )?;
        self.ui
            .notice("The model will see the output with your next message");
        Ok(())
    }
}
