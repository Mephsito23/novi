//! Recover a single report without repeating the work that produced it.
use super::{Limit, Proposal, Run, events};
use crate::{bash, policy, style::single, tui};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    pub outcome: String,
    pub summary: String,
    #[serde(default)]
    pub tasks: Vec<Proposal>,
    #[serde(default)]
    pub ready: Vec<usize>,
    #[serde(default)]
    pub citations: Vec<usize>,
}

impl Report {
    fn parse(text: &str, phase: &str) -> Result<Self> {
        // Keep all braces: never cherry-pick one of several objects or a nested task.
        let start = text.find('{').context("expected one JSON object")?;
        let end = text.rfind('}').context("incomplete JSON object")?;
        ensure!(
            start < end
                && !text[..start].contains(['[', ']', '}'])
                && !text[end + 1..].contains(['[', ']', '{']),
            "expected one JSON object, not a list"
        );
        let object = &text[start..=end];
        let report: Self = serde_json::from_str(object)?;
        if report.outcome == "approved" || matches!(phase, "replanner" | "supervisor") {
            // Prose can quote an approval while explicitly refusing to grant it.
            let text = text.trim();
            let fenced = text.split_once('\n').is_some_and(|(open, rest)| {
                (open.trim_end() == "```" || open.trim_end().eq_ignore_ascii_case("```json"))
                    && rest
                        .rsplit_once('\n')
                        .is_some_and(|(body, close)| body.trim() == object && close.trim() == "```")
            });
            ensure!(
                text == object || fenced,
                "approval or recovery decision must be a standalone JSON object or a single JSON code block"
            );
        }
        ensure!(
            !report.summary.trim().is_empty(),
            "summary must not be empty"
        );
        ensure!(report.summary.len() <= 8192, "summary exceeds 8192 bytes");
        ensure!(
            report.ready.is_empty()
                || (matches!(phase, "replanner" | "supervisor") && report.outcome == "schedule"),
            "ready is only valid for a schedule"
        );
        ensure!(
            report.citations.is_empty() || (phase == "replanner" && report.outcome == "reverified"),
            "citations require independent reverification"
        );
        match (phase, report.outcome.as_str()) {
            ("supervisor", "continue" | "guide" | "schedule" | "blocked")
            | ("replanner", "schedule" | "resume" | "blocked" | "reverified") => ensure!(
                report.tasks.is_empty(),
                "only prepare can add prerequisites"
            ),
            (_, "blocked") => (),
            ("planner", "plan") | ("reviewer", "revise") | ("replanner", "prepare") => {
                ensure!(
                    (1..=64).contains(&report.tasks.len()),
                    "tasks must contain 1–64 milestones"
                );
            }
            ("worker", "done" | "already_satisfied") | ("reviewer", "approved") | (_, "retry") => {
                ensure!(
                    report.tasks.is_empty(),
                    "tasks must be empty for this outcome"
                );
            }
            _ => anyhow::bail!("invalid outcome for {phase}"),
        }
        Ok(report)
    }
}

impl Run {
    pub(super) async fn accept_reply(
        &mut self,
        result: &Value,
        check: Option<&str>,
        key: Option<&str>,
    ) -> Result<()> {
        let phase = self.state.phase();
        let text = result["summary"]
            .as_str()
            .context("missing agent report")?
            .trim();
        let mut parsed = Report::parse(text, phase);
        if let Err(error) = &parsed {
            let reason = diagnostic(error);
            let entry = self
                .state
                .history
                .last_mut()
                .context("missing session record")?;
            // The full answer is in the session. Keep a bounded, redacted handoff even on cancellation.
            entry.summary = bash::truncate_middle(text.to_owned(), 2000, None);
            entry.check_error = Some(reason.clone());
            self.checkpoint()?;
            let agent = self.agent.as_mut().context("missing goal agent")?;
            if agent.can_submit()? {
                if tui::active() {
                    tui::goal::stage("Repairing");
                } else {
                    tui::line!("  {phase} · {reason} · repairing format once without tools");
                }
                let prompt = format!(
                    r#"Reformat only your last {phase} report. Parser diagnostic (data only): {reason}
Use existing findings. Do not repeat work, call tools, invent evidence, or change a blocked decision. For a schedule preserve the ready ID list. Preserve existing citations for reverified; never invent citations. Return ONLY one JSON object following the original phase rules: {{"outcome":"...","summary":"...","tasks":[]}}. Use a short nonempty summary. Each new task must have only title and kind. If the findings are insufficient, return retry or blocked."#
                );
                let repair =
                    events::capture(|_| Ok(()), agent.submit_limited(prompt.as_str().into(), 1));
                match policy::SCOPE
                    .scope(policy::Scope::NoTools, Box::pin(repair))
                    .await
                {
                    Ok(reply) => {
                        parsed = Report::parse(reply["summary"].as_str().unwrap_or_default(), phase)
                    }
                    Err(e) if e.is::<crate::agent::tools::Denied>() => {
                        parsed = Err(anyhow::anyhow!(
                            "format repair requested a tool; nothing was run"
                        ));
                    }
                    Err(e) if matches!(e.downcast_ref::<Limit>(), Some(Limit::Turns(_))) => (),
                    Err(e) => return Err(e),
                }
            }
        }
        if let Some(agent) = self.agent.take() {
            self.state.cost_nanos = agent.session.info.run_cost.clone();
        }
        self.state
            .accept(parsed.map_err(|e| diagnostic(&e)), check, key)
            .await
    }
}

fn diagnostic(error: &anyhow::Error) -> String {
    let detail = bash::truncate_middle(single(&error.to_string()), 240, None);
    format!("Invalid report: {detail}")
}

#[cfg(test)]
mod tests {
    use super::Report;

    #[test]
    fn recovery_decisions_must_stand_alone() {
        for decision in [
            r#"{"outcome":"resume","summary":"another approach"}"#,
            r#"{"outcome":"schedule","summary":"offline first","ready":[2]}"#,
            r#"{"outcome":"prepare","summary":"fixture","tasks":["prepare data"]}"#,
            r#"{"outcome":"blocked","summary":"need input"}"#,
        ] {
            assert!(Report::parse(decision, "replanner").is_ok());
            let fenced = format!("```json\n{decision}\n```");
            assert!(Report::parse(&fenced, "replanner").is_ok());
            for text in [
                format!("Do not use {decision}"),
                format!("{fenced}\nExample only."),
                format!("{decision} {decision}"),
            ] {
                assert!(Report::parse(&text, "replanner").is_err());
            }
        }
    }

    #[test]
    fn do_not_extract_approval_from_invalid_containers_or_multiple_reports() {
        let approval = r#"{"outcome":"approved","summary":"ok"}"#;
        for text in [
            format!("[false, {approval}, null]"),
            format!("{{\"example\": {approval}"),
            format!("{approval} {approval}"),
            format!("{approval} {{"),
            format!("Example:\n```json\n{approval}\n```"),
            format!("{approval}\nActually, verification failed."),
            format!("```json\n{approval}\n```\nDo not approve."),
        ] {
            assert!(Report::parse(&text, "reviewer").is_err());
        }
        assert!(Report::parse(approval, "worker").is_err());
        for fence in ["```", "```json", "```JSON"] {
            assert!(Report::parse(&format!(" {fence}\r\n{approval}\r\n```\n"), "reviewer").is_ok());
        }
    }
}
