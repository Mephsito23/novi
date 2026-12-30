//! Recover rejected context once per category. Never replay an uncertain request.
use super::{Agent, Limit, context::Compacted};
use crate::model::{ApiError, Rejection};
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;

pub fn failure_status(err: &anyhow::Error) -> &'static str {
    if let Some(limit) = err.downcast_ref::<Limit>() {
        return match limit {
            Limit::Turns(_) => "stopped_max_turns",
            Limit::UnknownCost | Limit::Cost(_) => "stopped_max_cost",
            Limit::InvalidBudget => "error",
        };
    }
    match err.downcast_ref::<ApiError>().map(|e| e.kind) {
        Some(Rejection::UsageLimit) => "stopped_usage_limit",
        Some(Rejection::ContextFull) => "context_full",
        _ => "error",
    }
}

#[derive(Default)]
pub(super) struct Repairs {
    tools: bool,
    reasoning: bool,
    images: bool,
}

impl Repairs {
    // Ok means retry with the repaired transcript or the returned replacement.
    pub(super) async fn recover(
        &mut self,
        agent: &mut Agent,
        error: anyhow::Error,
        compacted: bool,
        summary_requested: bool,
        remaining: &mut usize,
        ongoing: &mut BTreeMap<String, Value>,
    ) -> Result<Option<Compacted>> {
        if compacted {
            agent.session.event(
                "compaction_failed",
                "Compacted request failed · original context retained",
            );
            let note = if matches!(
                failure_status(&error),
                "context_full" | "stopped_usage_limit"
            ) {
                format!("compacted request failed; original context retained · {error}")
            } else {
                "compacted request failed; original context retained".into()
            };
            return Err(error.context(note));
        }
        let Some(api) = error.downcast_ref::<ApiError>() else {
            return Err(error);
        };
        if api.kind == Rejection::ContextFull {
            // Never pay twice for a summary or replay after a partial stream.
            if !summary_requested
                && api.status.is_some()
                && let Some(replacement) = agent.compact(true, remaining).await?
            {
                return Ok(Some(replacement));
            }
            return Err(error);
        }
        if *remaining == 0 {
            return Err(error);
        }
        let Some((event, note)) = self.apply(api, &mut agent.session.transcript, ongoing)? else {
            return Err(error);
        };
        crate::tui::discard_attempt();
        agent.context_estimate = None;
        crate::tui::usage(agent.footer());
        agent.session.event(event, &note);
        agent.ui.notice(&note);
        Ok(None)
    }

    fn apply(
        &mut self,
        api: &ApiError,
        history: &mut crate::transcript::Transcript,
        ongoing: &mut BTreeMap<String, Value>,
    ) -> Result<Option<(&'static str, String)>> {
        let (event, note) = if api.rejects_edit() && history.revert()? {
            (
                "context_edit",
                "Service rejected context edit · restored previous context".to_owned(),
            )
        } else {
            match api.kind {
                Rejection::ToolPairs if !self.tools => {
                    let Some((added, removed)) = history.repair_tool_pairs()? else {
                        return Ok(None);
                    };
                    self.tools = true;
                    (
                        "tool_result_repair",
                        format!(
                            "Repaired tool history · {added} missing results marked unknown · {removed} orphan results omitted · no commands rerun"
                        ),
                    )
                }
                Rejection::Reasoning if !self.reasoning => {
                    let stripped = history.strip_rejected_reasoning()?;
                    if !stripped && ongoing.is_empty() {
                        return Ok(None);
                    }
                    ongoing.clear();
                    self.reasoning = true;
                    (
                        "reasoning_strip",
                        "Omitted rejected reasoning · kept messages and tool results".to_owned(),
                    )
                }
                Rejection::Image if !self.images && history.strip_rejected_images()? => {
                    self.images = true;
                    ("image_strip", "Service rejected image input · omitted images from context · snapshots kept".to_owned())
                }
                _ => return Ok(None),
            }
        };
        Ok(Some((event, note)))
    }
}
