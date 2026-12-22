//! Opt-in Responses WebSocket. A queued message stays recoverable until a
//! continuation actually starts; never replay a request after response.create.
use super::*;
use crate::tui;
use futures_util::{SinkExt, StreamExt};
use std::collections::BTreeMap;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

impl Model {
    pub(super) async fn websocket(
        &self,
        mut body: Value,
        mut on_text: impl FnMut(&str) -> Result<()>,
    ) -> Result<Response> {
        let mut endpoint = self.config.endpoint.clone();
        let scheme = if endpoint.scheme() == "https" {
            "wss"
        } else {
            "ws"
        };
        endpoint
            .set_scheme(scheme)
            .map_err(|_| anyhow::anyhow!("invalid WebSocket URL"))?;
        let mut request = endpoint.as_str().into_client_request()?;
        if let Some(key) = &self.config.key {
            request
                .headers_mut()
                .insert("authorization", format!("Bearer {key}").parse()?);
        }
        let (mut socket, _) = timeout(Duration::from_secs(15), connect_async(request))
            .await
            .context("WebSocket connection timeout")?
            .map_err(|_| {
                anyhow::anyhow!("WebSocket handshake failed; disable mid_turn_steering for HTTP")
            })?;
        body.as_object_mut()
            .context("missing body")?
            .remove("stream");
        body["type"] = json!("response.create");
        self.trace(&body);
        timeout(TIMEOUT, socket.send(Message::text(body.to_string()))).await??;
        let mut current = None;
        let mut pending = None;
        let mut accepted = false;
        let mut rejected = false;
        let mut last: Option<Response> = None;
        let mut prior = vec![];
        let mut usage = vec![];
        let mut items = BTreeMap::new();
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        let mut deadline = Instant::now() + TIMEOUT;
        loop {
            let msg = tokio::select! {
                msg = timeout_at(deadline, socket.next()) => msg
                    .context("WebSocket idle timeout")?
                    .context("WebSocket closed before completion")??,
                _ = tick.tick(), if current.is_some() && pending.is_none() && !rejected && last.is_none() => {
                    if let Some(text) = tui::steer() {
                        let text = self.redact(text);
                        let msg = json!({
                            "type": "response.steer", "previous_response_id": current, "input": text
                        });
                        self.trace(&msg);
                        timeout_at(deadline, socket.send(Message::text(msg.to_string()))).await??;
                        pending = Some(text);
                    }
                    continue;
                }
            };
            let Message::Text(data) = msg else {
                ensure!(!msg.is_close(), "WebSocket closed before completion");
                continue;
            };
            let value: Value = serde_json::from_str(&data)?;
            let kind = value["type"]
                .as_str()
                .context("missing WebSocket event type")?
                .to_owned();
            deadline = Instant::now() + TIMEOUT;
            match kind.as_str() {
                "response.steer.accepted" => {
                    ensure!(pending.is_some(), "unexpected steer acknowledgement");
                    accepted = true;
                }
                "response.steer.failed" => {
                    pending = None;
                    accepted = false;
                    rejected = true;
                    tui::lock_steered(usage.len());
                }
                "response.created" => {
                    if current.is_some() {
                        ensure!(accepted, "unexpected continuation");
                        let previous = last.take().context("missing previous completion")?;
                        prior.extend(previous.output);
                        usage.push(previous.usage);
                        let text = pending.take().context("missing steered input")?;
                        prior.push(crate::transcript::message("user", &text));
                        accepted = false;
                    }
                    current = Some(
                        value["response"]["id"]
                            .as_str()
                            .context("missing response ID")?
                            .to_owned(),
                    );
                }
                _ => {
                    if let Some(result) =
                        self.response_event(&kind, value, &mut items, &mut on_text)?
                    {
                        ensure!(last.is_none(), "unexpected duplicate completion");
                        last = Some(result);
                    }
                }
            }
            if let Some(result) = &last
                && (pending.is_none()
                    || result.status != "completed"
                    || result.output.iter().any(|i| i["type"] == "function_call"))
            {
                let mut result = last.take().context("missing response")?;
                tui::lock_steered(usage.len());
                result.steered = usage.len();
                result.prior_usage = usage;
                prior.append(&mut result.output);
                result.output = prior;
                return Ok(result);
            }
        }
    }
}
