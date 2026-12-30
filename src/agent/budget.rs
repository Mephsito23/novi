//! Request accounting and spend limits shared by normal calls, retries and summaries.
use super::Agent;
use crate::{cli::events, config::Config, model::ApiError, session::Info};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

// Convert at the provider/JSON boundary. Never accumulate binary fractions.
const SCALE: f64 = 1_000_000_000.;
fn nanos(usd: f64) -> Option<u64> {
    let n = (usd * SCALE).round();
    (usd >= 0. && n < u64::MAX as f64).then(|| (n as u64).max(u64::from(usd > 0.)))
}
fn dollars(n: u64) -> f64 {
    n as f64 / SCALE
}
#[derive(Debug)]
pub enum Limit {
    InvalidBudget,
    UnknownCost,
    Cost(u64),
    Turns(usize),
}
impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidBudget => f.write_str(
                "invalid max-cost-usd: expected a positive amount of at least 0.000000001 USD",
            ),
            Self::UnknownCost => {
                f.write_str("Cannot enforce max_cost_usd: past spending is unknown")
            }
            Self::Cost(cap) => write!(f, "max_cost_usd={} reached", dollars(*cap)),
            Self::Turns(cap) => write!(f, "max_turns={cap} reached"),
        }
    }
}
impl std::error::Error for Limit {}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct RunCost {
    spent: Option<u64>,
    cap: Option<u64>,
}
impl Default for RunCost {
    fn default() -> Self {
        Self {
            spent: Some(0),
            cap: None,
        }
    }
}
impl RunCost {
    pub fn new(limit: Option<f64>) -> Result<Self> {
        let cap = limit
            .map(|v| {
                nanos(v)
                    .filter(|_| v >= 1. / SCALE)
                    .context(Limit::InvalidBudget)
            })
            .transpose()?;
        Ok(Self {
            cap,
            ..Default::default()
        })
    }
    pub fn usd(&self) -> Option<f64> {
        self.spent.map(dollars)
    }
}

impl Info {
    pub fn check_cost(&self, session_limit: Option<f64>) -> Result<()> {
        let session_cap = session_limit
            .map(|v| nanos(v).context(Limit::InvalidBudget))
            .transpose()?;
        for (cost, limit) in [
            (self.cost_usd.and_then(nanos), session_cap),
            (self.run_cost.spent, self.run_cost.cap),
        ] {
            if let Some(cap) = limit {
                let spent = cost.context(Limit::UnknownCost)?;
                ensure!(spent < cap, Limit::Cost(cap));
            }
        }
        Ok(())
    }
    pub fn can_refresh(&self, session_limit: Option<f64>, estimate: f64) -> bool {
        let Some(extra) = nanos(estimate) else {
            return false;
        };
        let fits = |cost: Option<u64>, cap: u64| {
            cost.and_then(|v| v.checked_add(extra))
                .is_some_and(|n| n <= cap)
        };
        session_limit
            .is_none_or(|v| nanos(v).is_some_and(|cap| fits(self.cost_usd.and_then(nanos), cap)))
            && self
                .run_cost
                .cap
                .is_none_or(|cap| fits(self.run_cost.spent, cap))
    }

    // Persist the unknown total before the first poll. A hard stop skips Drop.
    pub(crate) async fn during_request<T>(
        &mut self,
        dir: &std::path::Path,
        request: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        self.with_pending_cost(dir, async |_| request.await).await
    }

    pub(super) async fn request_with_retries<T>(
        &mut self,
        dir: &std::path::Path,
        goal: Option<&super::goal::Goal>,
        left: &mut usize,
        request: impl AsyncFnOnce(crate::model::RetryBudget<'_>) -> Result<T>,
    ) -> Result<T> {
        self.with_pending_cost(dir, async |info| {
            let mut reserve = || {
                if let Some(goal) = goal {
                    let _guard = goal.admit()?.context(crate::model::RetryDeferred)?;
                    info.turns = info.turns.saturating_add(1);
                    info.save(dir)?;
                }
                Ok(())
            };
            request(crate::model::RetryBudget {
                left,
                before_retry: Some(&mut reserve),
            })
            .await
        })
        .await
    }

    async fn with_pending_cost<T>(
        &mut self,
        dir: &std::path::Path,
        request: impl AsyncFnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let before = self.cost_usd.take();
        if (before.is_some() || self.goal_id.is_some())
            && let Err(err) = self.save(dir)
        {
            self.cost_usd = before;
            return Err(err.context("could not save pending request cost"));
        }
        let run_before = self.run_cost.spent.take();
        let result = request(self).await;
        // Only a failure before generation can restore the old total. Late stream
        // errors have no status, and a malformed success may already be billable.
        if result.as_ref().is_err_and(|e| {
            if e.is::<crate::model::RetryDeferred>() {
                return false;
            }
            if let Some(api) = e.downcast_ref::<ApiError>() {
                return api.status.is_none();
            }
            !e.downcast_ref::<reqwest::Error>()
                .is_some_and(|err| err.is_connect() || err.is_builder() || err.is_status())
        }) {
            events::usage(self);
        } else {
            self.cost_usd = before;
            self.run_cost.spent = run_before;
            if result.is_err() && before.is_some() {
                self.save(dir)?;
            }
        }
        result
    }

    pub(crate) fn account(&mut self, usage: &Value, cfg: &Config) {
        let calls = self.model_calls.get_or_insert(0);
        *calls = calls.saturating_add(1);
        let context = input_tokens(usage);
        let details = &usage["input_tokens_details"];
        let cached = details["cached_tokens"].as_u64().unwrap_or_default();
        let written = details["cache_write_tokens"].as_u64().unwrap_or_default();
        let output = usage["output_tokens"].as_u64().unwrap_or_default();
        if let Err(e) = self.record_usage(&cfg.model, context, cached, output) {
            crate::tui::line!("novi: could not save usage breakdown: {e}");
        }
        self.input_tokens = self.input_tokens.saturating_add(context);
        self.cached_tokens = self.cached_tokens.saturating_add(cached);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(written);
        self.output_tokens = self.output_tokens.saturating_add(output);
        let charge = usage["cost_usd"]
            .as_f64()
            .filter(|v| *v >= 0.)
            .or_else(|| cfg.metadata.cost(usage))
            .and_then(nanos);
        let add = |total: u64| total.checked_add(charge?);
        self.cost_usd = self.cost_usd.and_then(nanos).and_then(add).map(dollars);
        self.run_cost.spent = self.run_cost.spent.and_then(add);
        events::usage(self);
    }
}

pub(super) fn input_tokens(usage: &Value) -> u64 {
    let input = &usage["input_tokens"];
    input
        .as_u64()
        .or_else(|| input.as_str()?.trim().parse().ok())
        .unwrap_or_default()
}

impl Agent {
    pub(super) fn check_budget(&self) -> Result<()> {
        self.session.info.check_cost(self.model.config.max_cost_usd)
    }
    pub(crate) fn can_submit(&self) -> Result<bool> {
        self.check_budget()?;
        Ok(self.run_remaining > 0)
    }
    pub(super) fn cost_limited(&self) -> bool {
        self.model.config.max_cost_usd.is_some() || self.session.info.run_cost.cap.is_some()
    }
    pub(super) fn account(&mut self, usage: &Value) -> String {
        let info = &mut self.session.info;
        let context = input_tokens(usage);
        info.account(usage, &self.model.config);
        let cost = info
            .cost_usd
            .map(|c| format!(" | ${c:.4}"))
            .unwrap_or_default();
        let window = self
            .model
            .config
            .context_window
            .map(|n| format!(" / {n}"))
            .unwrap_or_default();
        format!(
            "[harness] turn {} | context {context}{window} tokens | total in {} (cached {}) out {}{cost} | {:.1} min elapsed",
            info.turns,
            info.input_tokens,
            info.cached_tokens,
            info.output_tokens,
            self.start.elapsed().as_secs_f64() / 60.
        )
    }
}
