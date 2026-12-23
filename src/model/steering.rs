//! Interactive Responses WebSocket. A queued message stays recoverable until a
//! continuation actually starts. Once steering begins the chain cannot restart.
use super::stream::Interrupted;
use super::*;
use crate::tui;
use futures_util::{SinkExt, StreamExt};
use std::collections::BTreeMap;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest, error::ProtocolError},
};

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
impl Model {
    pub(super) fn steerable(&self) -> bool {
        self.config.steering.unwrap_or_else(|| {
            self.config.endpoint.host_str() == Some("api.openai.com")
                && supports_steering(&self.config.model)
        })
    }
    // A rejected upgrade can fall back without submitting response.create.
    pub(super) async fn connect_ws(&self) -> Result<Option<Socket>> {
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
        if self.config.prompt_cache_key {
            request
                .headers_mut()
                .insert("session_id", self.session_id.parse()?);
        }
        match timeout(
            self.config.idle_timeout.min(Duration::from_secs(15)),
            connect_async(request),
        )
        .await
        {
            Ok(Ok((socket, _))) => Ok(Some(socket)),
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp)))
                if matches!(resp.status().as_u16(), 401 | 429 | 500..=599) =>
            {
                let code = resp.status().as_u16();
                let body: Value = resp
                    .body()
                    .as_deref()
                    .and_then(|b| serde_json::from_slice(b).ok())
                    .unwrap_or_default();
                let mut err = self.api_error(
                    &format!("WebSocket HTTP {code}"),
                    Some(code),
                    &body["error"],
                );
                err.retry_after = super::retry::retry_after(resp.headers());
                Err(err.into())
            }
            _ => Ok(None),
        }
    }
    pub(super) async fn websocket(
        &self,
        mut socket: Socket,
        mut body: Value,
        mut on_delta: impl FnMut(Delta<'_>) -> Result<()>,
    ) -> Result<Response> {
        body.as_object_mut()
            .context("missing body")?
            .remove("stream");
        body["type"] = json!("response.create");
        self.trace(&body);
        timeout(
            self.config.idle_timeout,
            socket.send(Message::text(body.to_string())),
        )
        .await??;
        let mut retryable = true;
        let mut started = false;
        let mut current = None;
        let mut pending = std::collections::VecDeque::new();
        let mut accepted = Vec::new();
        let mut consumed = Vec::new();
        let mut last: Option<Response> = None;
        let mut prior = vec![];
        let mut usage = vec![];
        let mut items = BTreeMap::new();
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        let grace = self.config.idle_timeout.saturating_mul(4);
        let mut stall = Instant::now() + grace;
        let mut idle = Instant::now() + self.config.idle_timeout;
        loop {
            let deadline = stall.min(idle);
            let closed = || Interrupted::ws("WebSocket closed before completion", retryable);
            let msg = tokio::select! {
                msg = timeout_at(deadline, socket.next()) => msg,
                _ = tick.tick(), if current.is_some() && last.is_none() => {
                    if let Some((index,text)) = tui::steer() {
                        retryable=false;
                        let text = self.redact(text);
                        let msg = json!({
                            "type": "response.steer", "previous_response_id": current, "input": text
                        });
                        self.trace(&msg);
                        timeout_at(deadline, socket.send(Message::text(msg.to_string()))).await??;
                        pending.push_back((index,text));
                    }
                    continue;
                }
            };
            let msg = msg
                .context(Interrupted::ws("WebSocket idle timeout", retryable))?
                .with_context(closed)?
                .map_err(|err| {
                    if matches!(
                        err,
                        Error::Io(_)
                            | Error::ConnectionClosed
                            | Error::AlreadyClosed
                            | Error::Protocol(ProtocolError::ResetWithoutClosingHandshake)
                    ) {
                        anyhow::Error::new(err).context(closed())
                    } else {
                        err.into()
                    }
                })?;
            idle = Instant::now() + self.config.idle_timeout;
            let Message::Text(data) = msg else {
                if msg.is_close() {
                    bail!(closed());
                }
                if msg.is_binary() {
                    retryable = false;
                }
                continue;
            };
            let value: Value = serde_json::from_str(&data)?;
            let kind = value["type"]
                .as_str()
                .context("missing WebSocket event type")?
                .to_owned();
            if matches!(kind.as_str(), "ping" | "keepalive") {
                continue;
            }
            if !started
                && retryable
                && let Some(error) = self.stream_rejection(&kind, &value, None)
            {
                bail!(error);
            }
            started |= !stream::preamble(&kind);
            retryable &= stream::provisional(Provider::Responses, &kind, &value);
            stall = Instant::now() + grace;
            match kind.as_str() {
                "response.steer.accepted" => {
                    accepted.push(
                        pending
                            .pop_front()
                            .context("unexpected steer acknowledgement")?,
                    );
                }
                "response.steer.failed" => {
                    pending.pop_front().context("unexpected steer rejection")?;
                    crate::tui::line!("  Live steering refused · message kept in queue");
                }
                "response.created" => {
                    if current.is_some() {
                        ensure!(!accepted.is_empty(), "unexpected continuation");
                        let previous = last.take().context("missing previous completion")?;
                        prior.extend(previous.output);
                        usage.push(previous.usage);
                        for (index, text) in accepted.drain(..) {
                            consumed.push(index);
                            let mut message = crate::transcript::message("user", &text);
                            message["source"] = json!("queue");
                            prior.push(message);
                        }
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
                        self.response_event(&kind, value, &mut items, &mut on_delta)?
                    {
                        ensure!(last.is_none(), "unexpected duplicate completion");
                        last = Some(result);
                    }
                }
            }
            if let Some(result) = &last
                && (pending.is_empty() && accepted.is_empty()
                    || result.status != "completed"
                    || result.output.iter().any(|i| i["type"] == "function_call"))
            {
                let mut result = last.take().context("missing response")?;
                result.steered = consumed;
                result.prior_usage = usage;
                prior.append(&mut result.output);
                result.output = prior;
                return Ok(result);
            }
        }
    }
}

fn supports_steering(model: &str) -> bool {
    let slug = model
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    slug.strip_prefix("gpt-")
        .and_then(|v| v.split(['.', '-']).next())
        .is_some_and(|n| {
            n.bytes().all(|b| b.is_ascii_digit())
                && (n.len() >= 2 || matches!(n, "6" | "7" | "8" | "9"))
        })
}
#[test]
fn auto_steering_models() {
    for model in ["gpt-6", "openai/GPT-7.1", "gpt-10-mini"] {
        assert!(supports_steering(model));
    }
    for model in ["gpt-5", "gpt-6x", "gpt-6foo-mini"] {
        assert!(!supports_steering(model));
    }
}
