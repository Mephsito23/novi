//! Keep the exact Anthropic prefix only for the tool batch that produced it.
use super::*;
use crate::session::Session;
use std::time::Instant;

pub struct Cache {
    wire: Value,
    since: Instant,
    read: f64,
    savings: f64,
}
impl Cache {
    pub(super) fn new(
        cfg: &Config,
        mut wire: Value,
        since: Instant,
        usage: &Value,
    ) -> Option<Self> {
        if cfg.provider != Provider::Anthropic
            || cfg.cache_keepalive_s <= 0.
            || cfg.cache_keepalive_s >= 300.
            || cfg.cache_keepalive_max == 0
            || cfg.key.is_none()
            || wire.get("model").is_none()
        {
            return None;
        }
        let details = &usage["input_tokens_details"];
        let tokens = details["cached_tokens"]
            .as_u64()?
            .checked_add(details["cache_write_tokens"].as_u64()?)? as f64;
        let (read, write) = cfg.metadata.cache_rates()?;
        if tokens == 0. || !(0. < read && read < write) {
            return None;
        }
        wire.as_object_mut()?.remove("stream");
        wire["max_tokens"] = json!(0);
        Some(Self {
            wire,
            since,
            read: tokens * read,
            savings: tokens * (write - read),
        })
    }
    async fn refresh(&self, model: &Model) -> Result<Value> {
        let cfg = &model.config;
        let req = auth(
            model.client.post(cfg.endpoint.clone()).json(&self.wire),
            cfg,
        );
        let res = req
            .timeout(cfg.idle_timeout.min(Duration::from_secs(30)))
            .send()
            .await?;
        if matches!(res.status().as_u16(), 400 | 404 | 422) {
            model.cache_off.set(true);
        }
        let value: Value = res.error_for_status()?.json().await?;
        let usage = protocol::anthropic_usage(&value["usage"]);
        ensure!(usage["output_tokens"] == 0, "unexpected generation");
        Ok(usage)
    }
    pub async fn during<T>(
        (slot, remaining): (&mut Option<Self>, &mut usize),
        model: &Model,
        session: &mut Session,
        command: impl Future<Output = T>,
    ) -> T {
        let Some(cache) = slot.as_mut() else {
            return command.await;
        };
        let cfg = &model.config;
        let interval = Duration::from_secs_f64(cfg.cache_keepalive_s);
        let mut saved = cache.savings;
        tokio::pin!(command);
        for _ in 0..cfg.cache_keepalive_max {
            // A refresh consumes a request. Reserve the last step for the reply.
            if *remaining <= 1
                || cache.read >= saved
                || !session.info.can_refresh(cfg.max_cost_usd, cache.read)
            {
                break;
            }
            tokio::select! {biased;
                result=&mut command=>return result,
                _=tokio::time::sleep(interval.saturating_sub(cache.since.elapsed()))=>{}
            }
            if cache.since.elapsed().as_secs() >= 300 {
                break;
            }
            cache.since = Instant::now();
            *remaining -= 1;
            if session.info.goal_id.is_some() {
                session.info.turns = session.info.turns.saturating_add(1);
            }
            let refreshed = tokio::select! {biased;
                result=&mut command=>{*slot=None;return result},
                usage=session.info.during_request(&session.transcript.dir, cache.refresh(model))=>usage
            };
            let Ok(usage) = refreshed else {
                *slot = None;
                break;
            };
            let cost = cfg.metadata.cost(&usage);
            session.info.account(&usage, cfg);
            if session.save_info().is_err()
                || usage["input_tokens_details"]["cached_tokens"] == 0
                || cost.is_none()
            {
                *slot = None;
                break;
            }
            saved -= cost.unwrap_or_default();
        }
        command.await
    }
}
