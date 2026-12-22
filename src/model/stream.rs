use super::{Model, Response, TIMEOUT};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::BTreeMap;
use tokio::time::{Instant, timeout_at};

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

impl Model {
    pub(super) async fn read_stream(
        &self,
        response: reqwest::Response,
        mut on_text: impl FnMut(&str) -> Result<()>,
    ) -> Result<Response> {
        let mut items = BTreeMap::new();
        let mut parts = super::protocol::Parts::default();
        read_events(response, |kind, value| {
            if !value["error"].is_null() {
                bail!(self.api_error("stream error", None, &value["error"]));
            }
            if self.config.provider != super::Provider::Responses {
                return parts.event(self.config.provider, kind, &value, &mut on_text);
            }
            self.response_event(kind, value, &mut items, &mut on_text)
        })
        .await
    }
    pub(super) fn response_event(
        &self,
        kind: &str,
        mut value: Value,
        items: &mut BTreeMap<(u64, bool), Value>,
        on_text: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<Option<Response>> {
        if !value["error"].is_null() {
            bail!(self.api_error("stream error", None, &value["error"]));
        }
        ensure!(kind != "[DONE]", "stream ended before response.completed");
        match kind {
            "response.reasoning_summary_text.delta" => {
                if let Some(s) = value["delta"].as_str() {
                    crate::tui::summary(s, false);
                }
            }
            "response.reasoning_summary_part.done" => crate::tui::summary("", true),
            "response.output_text.delta" => {
                if let Some(text) = value["delta"].as_str() {
                    on_text(text)?;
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
                if !items.is_empty() {
                    final_response["output"] =
                        Value::Array(std::mem::take(items).into_values().collect());
                }
                let mut result = self.decode_response(final_response)?;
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
async fn read_events(
    mut response: reqwest::Response,
    mut handle: impl FnMut(&str, Value) -> Result<Option<Response>>,
) -> Result<Response> {
    let mut line = Vec::new();
    let mut event = Event::default();
    let mut deadline = Instant::now() + TIMEOUT;
    while let Some(chunk) = timeout_at(deadline, response.chunk())
        .await
        .context("Responses stream idle timeout")?
        .context("reading Responses stream")?
    {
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
                deadline = Instant::now() + TIMEOUT;
                if let Some(result) = handle(&kind, data)? {
                    return Ok(result);
                }
            }
        }
    }
    // Some gateways omit the last blank line before closing the connection.
    event.line(&line)?;
    if let Some((kind, data)) = event.decode()?
        && let Some(result) = handle(&kind, data)?
    {
        return Ok(result);
    }
    bail!("stream ended before response.completed")
}
