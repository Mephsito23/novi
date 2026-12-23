//! Retries belong to one model step and never rerun a tool.
use super::*;
use std::io::ErrorKind;

pub(super) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<f64> {
    let raw = headers.get("retry-after")?.to_str().ok()?.trim();
    let seconds = raw.parse::<f64>().ok().or_else(|| {
        let then = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
        Some((then.timestamp_millis() - chrono::Utc::now().timestamp_millis()) as f64 / 1000.)
    })?;
    seconds.is_finite().then_some(seconds.max(0.))
}

#[derive(Default)]
pub struct Retries {
    request: usize,
    stream: usize,
    connection: usize,
    waited: f64,
}
impl Retries {
    fn next(
        &mut self,
        err: &anyhow::Error,
        cfg: &Config,
    ) -> Option<(usize, usize, f64, &'static str)> {
        let (counter, limit, advice) = if let Some(cut) = err.downcast_ref::<stream::Interrupted>()
        {
            if !cut.retryable {
                return None;
            }
            self.request = 0;
            (&mut self.stream, cfg.stream_max_retries, cut.retry_after)
        } else if let Some(api) = err.downcast_ref::<ApiError>() {
            let status = api.status.unwrap_or_default();
            if api.kind != Rejection::Other
                || (api.code.starts_with("subscription_sharing_")
                    && api.code != "subscription_sharing_usage_unavailable")
                || matches!(
                    api.code.as_str(),
                    "chatpass_v2_scope_not_authorized"
                        | "chatpass_v2_invalid_authorization_context"
                        | "insufficient_quota"
                        | "quota_exceeded"
                        | "usage_limit_reached"
                        | "billing_hard_limit_reached"
                        | "invalid_api_key"
                        | "authentication_error"
                        | "permission_error"
                        | "invalid_request_error"
                        | "context_length_exceeded"
                        | "model_not_found"
                        | "content_policy_violation"
                        | "invalid_prompt"
                )
            {
                return None;
            }
            if status >= 500 && self.request < cfg.request_max_retries {
                (&mut self.request, cfg.request_max_retries, api.retry_after)
            } else if api.transient_stream
                || matches!(status, 408 | 409)
                || status == 429
                    && matches!(
                        api.code.as_str(),
                        "rate_limit_error" | "rate_limit_exceeded"
                    )
                || (status == 429 || status >= 500) && api.retry_after.is_some()
            {
                self.request = 0;
                (&mut self.stream, cfg.stream_max_retries, api.retry_after)
            } else {
                return None;
            }
        } else {
            let e = err.downcast_ref::<reqwest::Error>()?;
            if !e.is_connect() {
                return None;
            }
            let io = err
                .chain()
                .find_map(|e| e.downcast_ref::<std::io::Error>())
                .map(std::io::Error::kind);
            let local = cfg.endpoint.host_str().is_some_and(|h| {
                h == "localhost"
                    || h.trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            });
            if local && io == Some(ErrorKind::ConnectionRefused) {
                (&mut self.request, 2.min(cfg.request_max_retries), None)
            } else if self.request < cfg.request_max_retries {
                (&mut self.request, cfg.request_max_retries, None)
            } else if !local
                && !e.is_timeout()
                && cfg.unbounded_connection_retries
                && matches!(
                    io,
                    Some(
                        ErrorKind::NetworkUnreachable
                            | ErrorKind::HostUnreachable
                            | ErrorKind::NetworkDown
                            | ErrorKind::ConnectionRefused
                            | ErrorKind::ConnectionReset
                    )
                )
            {
                let delay = (5u64 << self.connection.min(4)).min(60);
                self.request = 0;
                (&mut self.connection, usize::MAX, Some(delay as f64))
            } else {
                self.request = 0;
                (&mut self.stream, cfg.stream_max_retries, None)
            }
        };
        if *counter >= limit {
            return None;
        }
        let wait = advice.unwrap_or_else(|| {
            let jitter = getrandom::u32().map_or(1., |r| 0.9 + 0.2 * r as f64 / u32::MAX as f64);
            0.2 * (1u64 << (*counter).min(32)) as f64 * jitter
        });
        *counter += 1;
        let attempt = *counter;
        let layer = if limit == usize::MAX {
            "connection"
        } else if self.request > 0 {
            "request"
        } else {
            "stream"
        };
        Some((attempt, limit, wait, layer))
    }
    pub async fn backoff(
        &mut self,
        err: &anyhow::Error,
        model: &Model,
        ui: crate::style::Ui,
    ) -> Result<bool> {
        let Some((attempt, limit, wait, layer)) = self.next(err, &model.config) else {
            // A zero limit disables all reconnections, including a transport change.
            if err
                .downcast_ref::<stream::Interrupted>()
                .is_some_and(|cut| cut.websocket && cut.retryable)
                && model.config.stream_max_retries > 0
                && !model.ws_off.replace(true)
            {
                crate::cli::events::fallback("WebSocket retries exhausted")?;
                self.stream = 0;
                crate::tui::discard_attempt();
                ui.notice(
                    "WebSocket retries exhausted · using HTTP streaming · follow-ups will queue",
                );
                return Ok(true);
            }
            return Ok(false);
        };
        if model
            .config
            .retry_budget_s
            .is_some_and(|cap| self.waited + wait > cap)
        {
            bail!(
                "retry_budget_s exhausted after {:.2}s: {}",
                self.waited,
                model.redact(err.to_string())
            );
        }
        let interval = Duration::try_from_secs_f64(wait).context("invalid Retry-After")?;
        let until = tokio::time::Instant::now()
            .checked_add(interval)
            .context("Retry-After out of range")?;
        self.waited += wait;
        let reason = if err.is::<stream::Interrupted>() {
            crate::tui::discard_attempt();
            err.to_string()
        } else if err.is::<ApiError>() {
            crate::style::single(&crate::bash::redact_output(&model.redact(err.to_string())))
        } else {
            format!(
                "Connection failed · check that {} is running",
                model.config.endpoint.origin().ascii_serialization()
            )
        };
        if crate::cli::events::schema_v1() {
            crate::cli::events::emit(json!({"type":"retry","reason":reason,
                "detail":reason.chars().take(2000).collect::<String>(),
                "status":err.downcast_ref::<ApiError>().and_then(|api|api.status),
                "layer":layer,"attempt":attempt,"max_retries":(limit!=usize::MAX).then_some(limit),
                "wait_s":wait,"retry_at":chrono::Utc::now().timestamp_millis() as f64/1000.+wait,
                "waiting_for_network":layer=="connection"}))?;
        }
        let count = if limit == usize::MAX {
            attempt.to_string()
        } else {
            format!("{attempt}/{limit}")
        };
        if !crate::tui::active() {
            ui.notice(&format!(
                "Network error · retry {count} in {wait:.2}s · {reason}"
            ));
            tokio::time::sleep_until(until).await;
        } else {
            loop {
                let left = until.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                crate::tui::retry(format!(
                    "Network error · retry {count} in {:.1}s · {reason}",
                    left.as_secs_f64()
                ));
                tokio::time::sleep(left.min(Duration::from_secs(1))).await;
            }
        }
        Ok(true)
    }
}
#[test]
fn retry_after_accepts_seconds_and_http_date() {
    let mut h = reqwest::header::HeaderMap::new();
    for (value, want) in [
        ("0.125", Some(0.125)),
        ("Wed, 21 Oct 2015 07:28:00 GMT", Some(0.)),
        ("NaN", None),
    ] {
        h.insert("retry-after", value.parse().unwrap());
        assert_eq!(retry_after(&h), want);
    }
}
