use super::{ApiError, Delta, Model, Provider, Response};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::BTreeMap;
use tokio::time::{Instant, timeout_at};

/// A transport interruption, distinct from a rejected or malformed response.
/// A retry restarts inference, never a tool or a live steering message.
#[derive(Debug)]
pub(crate) struct Interrupted {
    reason: &'static str,
    pub(super) websocket: bool,
    pub(super) retryable: bool,
    pub(super) retry_after: Option<f64>,
}
impl Interrupted {
    fn sse(reason: &'static str) -> Self {
        Self {
            reason,
            retry_after: None,
            websocket: false,
            retryable: true,
        }
    }
    pub(super) fn ws(reason: &'static str, retryable: bool) -> Self {
        Self {
            reason,
            retry_after: None,
            websocket: true,
            retryable,
        }
    }
}
impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason)?;
        if !self.retryable {
            f.write_str(" · unconfirmed stream state, not replayed")?;
        }
        Ok(())
    }
}
impl std::error::Error for Interrupted {}

// Allow only provisional model output. Unknown event types can carry server-side actions.
pub(super) fn provisional(provider: Provider, kind: &str, value: &Value) -> bool {
    match provider {
        Provider::Responses => match kind {
            "response.created"
            | "response.in_progress"
            | "response.queued"
            | "response.content_part.added"
            | "response.content_part.done"
            | "response.output_text.delta"
            | "response.output_text.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done" => true,
            "response.output_item.added" | "response.output_item.done" => matches!(
                value["item"]["type"].as_str(),
                Some("message" | "reasoning")
            ),
            _ => false,
        },
        Provider::Chat => value["choices"].as_array().is_some_and(|choices| {
            choices.iter().all(|c| {
                let delta = &c["delta"];
                (c["finish_reason"].is_null() || c["finish_reason"] == "stop")
                    && delta["tool_calls"].is_null()
                    && delta["function_call"].is_null()
                    && delta["refusal"].is_null()
            })
        }),
        Provider::Anthropic => match kind {
            "message_start" | "content_block_stop" => true,
            "message_delta" => matches!(
                value["delta"]["stop_reason"].as_str(),
                Some("end_turn" | "stop_sequence")
            ),
            "content_block_start" => matches!(
                value["content_block"]["type"].as_str(),
                Some("text" | "thinking" | "redacted_thinking")
            ),
            "content_block_delta" => matches!(
                value["delta"]["type"].as_str(),
                Some("text_delta" | "thinking_delta" | "signature_delta")
            ),
            _ => false,
        },
        Provider::Copilot => false,
    }
}

#[derive(Default)]
struct Event {
    name: String,
    data: String,
}

impl Event {
    // Decode only complete lines. An HTTP chunk can split a UTF-8 character.
    fn line(&mut self, bytes: &[u8]) -> Result<bool> {
        let line = std::str::from_utf8(bytes)?.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return Ok(true);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.name = value.to_owned(),
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            _ => {} // Comments and optional SSE fields.
        }
        Ok(false)
    }

    fn decode(self) -> Result<Option<(String, Value)>> {
        let data = self.data.trim();
        if data.is_empty() || matches!(self.name.as_str(), "ping" | "keepalive") {
            return Ok(None);
        }
        if data == "[DONE]" {
            return Ok(Some((data.into(), Value::Null)));
        }
        let value: Value = serde_json::from_str(data).context("invalid Responses stream event")?;
        ensure!(
            value.is_object(),
            "invalid Responses stream event: expected an object"
        );
        let kind = value["type"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or(self.name);
        if matches!(kind.as_str(), "ping" | "keepalive") {
            return Ok(None);
        }
        Ok(Some((kind, value)))
    }
}

pub(super) fn preamble(kind: &str) -> bool {
    matches!(
        kind,
        "response.created" | "response.in_progress" | "response.queued"
    )
}

impl Model {
    // SSE and WebSocket can both report a rejected request before generating
    // output. After that point, neither transport may initiate history repair.
    pub(super) fn stream_rejection(
        &self,
        kind: &str,
        value: &Value,
        after: Option<f64>,
    ) -> Option<ApiError> {
        let reason = match kind {
            "response.failed" => &value["response"]["error"],
            "error" => value.get("error").unwrap_or(value),
            _ if !value["error"].is_null() => &value["error"],
            _ => return None,
        };
        if super::generated(value) || super::generated(&value["response"]) {
            return None;
        }
        let mut error = self.api_error(kind, Some(200), reason);
        let advice = reason["retry_after_ms"]
            .as_f64()
            .map(|ms| ms.max(0.) / 1000.)
            .or(after);
        let code = error.code.as_str();
        error.transient_stream = matches!(
            code,
            "rate_limit_exceeded"
                | "rate_limit_error"
                | "server_error"
                | "overloaded_error"
                | "subscription_sharing_usage_unavailable"
        ) || advice.is_some()
            && matches!(code, "server_overloaded" | "policy_capacity_unavailable")
            || code == "unknown_error"
                && reason["message"].as_str().is_some_and(|s| {
                    let msg = s.to_ascii_lowercase();
                    msg.contains("image service temporarily unavailable")
                        || msg.contains("could not process image")
                });
        error.retry_after = advice;
        Some(error)
    }

    pub(super) async fn read_stream(
        &self,
        response: reqwest::Response,
        mut on_delta: impl FnMut(Delta<'_>) -> Result<()>,
    ) -> Result<Response> {
        let mut items = BTreeMap::new();
        let mut started = false;
        let mut retryable = true;
        let after = super::retry::retry_after(response.headers());
        let mut parts = super::protocol::Parts::default();
        let result = read_events(
            response,
            usize::MAX,
            self.config.idle_timeout,
            async |kind: &str, value: Value| {
                if !started && let Some(error) = self.stream_rejection(kind, &value, after) {
                    bail!(error);
                }
                if kind == "[DONE]" && self.config.provider == Provider::Responses {
                    bail!(Interrupted::sse("stream ended before response.completed"));
                }
                retryable &= provisional(self.config.provider, kind, &value);
                started |= !preamble(kind);
                if !value["error"].is_null() {
                    bail!(self.api_error("stream error", None, &value["error"]));
                }
                if self.config.provider != super::Provider::Responses {
                    return parts.event(self.config.provider, kind, &value, &mut on_delta);
                }
                self.response_event(kind, value, &mut items, &mut on_delta)
            },
        )
        .await;
        match result {
            Ok(Some(response)) => Ok(response),
            // Some gateways close cleanly after finish_reason/stop_reason. That
            // confirms plain text, never permission to act on a tool fragment.
            Ok(None) if retryable && parts.text_finished() => parts.finish(self.config.provider),
            Ok(None) => {
                let reason = match self.config.provider {
                    Provider::Responses => "stream ended before response.completed",
                    Provider::Anthropic => "stream ended before message_stop",
                    _ => "stream ended before final chat chunk",
                };
                bail!(Interrupted {
                    retryable,
                    retry_after: after,
                    ..Interrupted::sse(reason)
                })
            }
            Err(mut err) => {
                if let Some(cut) = err.downcast_mut::<Interrupted>() {
                    cut.retryable &= retryable;
                    cut.retry_after = after;
                } else if !err.is::<ApiError>() {
                    // A clean HTTP close can still split a UTF-8 character or JSON event.
                    // There is no confirmed usage and replaying malformed input is unsafe.
                    return Err(err.context(Interrupted {
                        retryable: false,
                        ..Interrupted::sse("invalid Responses stream event")
                    }));
                }
                Err(err)
            }
        }
    }
    pub(super) fn response_event(
        &self,
        kind: &str,
        mut value: Value,
        items: &mut BTreeMap<(u64, bool), Value>,
        on_delta: &mut impl FnMut(Delta<'_>) -> Result<()>,
    ) -> Result<Option<Response>> {
        if !value["error"].is_null() {
            bail!(self.api_error("stream error", None, &value["error"]));
        }
        ensure!(kind != "[DONE]", "stream ended before response.completed");
        match kind {
            "response.function_call_arguments.delta" | "response.reasoning_text.delta"
                if value["delta"].as_str().is_some_and(|s| !s.is_empty()) =>
            {
                crate::cli::events::activity();
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(s) = value["delta"].as_str() {
                    on_delta(Delta::Reasoning(s))?;
                }
            }
            "response.reasoning_summary_part.done" => crate::tui::summary("", true),
            "response.output_text.delta" => {
                if let Some(text) = value["delta"].as_str() {
                    on_delta(Delta::Text(text))?;
                }
            }
            "response.output_item.done" => {
                ensure!(value["item"].is_object(), "invalid completed output item");
                // Only indexed items can replace a replay at the same position.
                let key = match value.get("output_index") {
                    None | Some(Value::Null) => (items.len() as u64, true),
                    Some(i) => (i.as_u64().context("invalid output_index")?, false),
                };
                items.insert(key, value["item"].take());
            }
            "response.completed" | "response.incomplete" => {
                let incomplete = kind == "response.incomplete";
                let mut final_response = value["response"].take();
                ensure!(final_response.is_object(), "missing final stream response");
                // Some gateways emit only a subset of item.done events. Never
                // replace a final answer (or revive a superseded tool call).
                let collected = std::mem::take(items);
                if !collected.is_empty()
                    && (final_response["output"].is_null()
                        || final_response["output"]
                            .as_array()
                            .is_some_and(Vec::is_empty))
                {
                    final_response["output"] = Value::Array(collected.into_values().collect());
                }
                let mut result = self.decode_response(final_response, None)?;
                if incomplete {
                    result.status = "incomplete".into();
                }
                return Ok(Some(result));
            }
            "response.failed" => {
                bail!(self.api_error("response.failed", None, &value["response"]["error"]))
            }
            "error" => bail!(self.api_error("stream error", None, &value)),
            _ => {} // Argument deltas and added items are never executable.
        }
        Ok(None)
    }
}

// Keep-alives alone must not extend the idle deadline. A long answer that
// continues producing events can take longer than a single JSON request.
pub(crate) async fn read_events<T>(
    mut response: reqwest::Response,
    mut remaining: usize,
    idle: std::time::Duration,
    mut handle: impl AsyncFnMut(&str, Value) -> Result<Option<T>>,
) -> Result<Option<T>> {
    let mut line = Vec::new();
    let mut event = Event::default();
    // reqwest enforces the byte-idle limit; only real events reset this second clock.
    let grace = idle.saturating_mul(4);
    let mut deadline = Instant::now() + grace;
    while let Some(chunk) = timeout_at(deadline, response.chunk())
        .await
        .with_context(|| Interrupted {
            retryable: line.is_empty() && event.data.is_empty() && event.name.is_empty(),
            ..Interrupted::sse("SSE stream idle timeout")
        })?
        .map_err(|e| {
            let reason = if e.is_timeout() {
                "SSE stream idle timeout"
            } else {
                "connection lost while reading SSE stream"
            };
            anyhow::Error::new(e.without_url()).context(Interrupted {
                retryable: line.is_empty() && event.data.is_empty() && event.name.is_empty(),
                ..Interrupted::sse(reason)
            })
        })?
    {
        remaining = remaining
            .checked_sub(chunk.len())
            .context("stream size limit exceeded")?;
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            ensure!(
                line.len() + part.len() + event.data.len() <= 16_000_000,
                "stream event exceeds 16 MB"
            );
            line.extend_from_slice(part);
            if !line.ends_with(b"\n") {
                continue;
            }
            let end = event.line(&line)?;
            line.clear();
            if end && let Some((kind, data)) = std::mem::take(&mut event).decode()? {
                deadline = Instant::now() + grace;
                if let Some(result) = handle(&kind, data).await? {
                    return Ok(Some(result));
                }
            }
        }
    }
    // Some gateways omit the last blank line before closing the connection.
    event.line(&line)?;
    if let Some((kind, data)) = event.decode()?
        && let Some(result) = handle(&kind, data).await?
    {
        return Ok(Some(result));
    }
    Ok(None)
}
