use super::*;
use crate::tui::Draft;
use base64::prelude::*;
use std::cell::RefCell;

pub(super) async fn prepare(blocks: Value, limit: usize) -> Result<(String, Draft)> {
    let Value::Array(parts) = blocks else {
        bail!("missing prompt")
    };
    if !parts
        .iter()
        .any(|b| b["type"] == "image" || b["resource"].get("blob").is_some())
    {
        return prompt(&parts, limit, || false);
    }
    // Bound decoded image memory across sessions. Keep the permit in the
    // worker until the current decode finishes, even if the prompt is cancelled.
    static DECODERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let permit = DECODERS.acquire().await?;
    let (tx, rx) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let result = prompt(&parts, limit, || tx.is_closed());
        let _ = tx.send(result);
    });
    rx.await?
}

fn prompt(blocks: &[Value], limit: usize, stopped: impl Fn() -> bool) -> Result<(String, Draft)> {
    let mut texts = Vec::new();
    let mut draft = Draft::default();
    for block in blocks {
        ensure!(!stopped(), "cancelled");
        match block["type"].as_str() {
            Some("text") => texts.push(block["text"].as_str().context("missing text")?.to_owned()),
            Some("resource_link") => texts.push(format!(
                "{}: {}",
                string(block, "name")?,
                string(block, "uri")?
            )),
            Some("resource" | "image") => {
                let resource = block["type"] == "resource";
                let (data, key) = if resource {
                    (&block["resource"], "blob")
                } else {
                    (block, "data")
                };
                let label = if resource {
                    string(data, "uri")?
                } else {
                    "image"
                };
                if resource && let Some(text) = data["text"].as_str() {
                    texts.push(format!("{label}:\n{text}"));
                    continue;
                }
                let bytes = BASE64_STANDARD.decode(string(data, key)?)?;
                let mime = data["mimeType"].as_str().unwrap_or_default();
                if mime.starts_with("image/") {
                    draft.attach_image(bytes, mime, limit)?;
                } else {
                    ensure!(resource, "missing image MIME type");
                    texts.push(format!("{label}:\n{}", String::from_utf8(bytes)?));
                }
            }
            _ => bail!("unsupported prompt block"),
        }
    }
    let text = texts.join("\n\n");
    ensure!(
        !text.trim().is_empty() || draft.images().next().is_some(),
        "empty prompt"
    );
    let mut message = Draft::from(text.clone());
    if draft.images().next().is_some() {
        message.append(draft);
    }
    Ok((text, message))
}

#[derive(Default)]
pub(super) struct Updates {
    sid: String,
    replay_writer: Option<tokio::sync::mpsc::Sender<Value>>,
    tool: RefCell<Option<Value>>,
    preview: RefCell<String>,
    summary: RefCell<String>,
    published: RefCell<String>,
}
tokio::task_local! {pub(super) static CURRENT: Updates;}
pub fn active() -> bool {
    CURRENT.try_with(|_| ()).is_ok()
}

impl Updates {
    pub(super) fn new(sid: String) -> Self {
        Self {
            sid,
            ..Default::default()
        }
    }
    fn send(&self, update: Value) -> io::Result<()> {
        let msg = json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":self.sid,"update":update}});
        if let Some(writer) = &self.replay_writer {
            writer
                .blocking_send(msg)
                .map_err(|_| io::ErrorKind::BrokenPipe.into())
        } else {
            wire::update(msg)
        }
    }
    fn text(&self, kind: &str, text: &str) -> io::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.send(json!({"sessionUpdate":kind,"content":{"type":"text","text":text}}))
    }
    fn start(&self, id: &Value, name: &str, args: &Value) -> io::Result<()> {
        let kind = match name {
            "bash" => "execute",
            "read" | "view_image" => "read",
            "edit" | "write" | "mkdir" => "edit",
            "delete" => "delete",
            "move" => "move",
            "search" | "ast_search" | "glob" | "symbols" => "search",
            _ => "other",
        };
        let title = args["description"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(name);
        self.send(json!({"sessionUpdate":"tool_call","toolCallId":id,"title":title,"kind":kind,"status":"in_progress","rawInput":args}))
    }
    fn status(&self, id: &Value, output: &str, status: &str) -> io::Result<()> {
        self.send(
            json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":status,
            "content":[{"type":"content","content":{"type":"text","text":output}}]}),
        )
    }
    fn end(&self, id: &Value, output: &str) -> io::Result<()> {
        let ok = output
            .lines()
            .last()
            .is_some_and(|s| s.starts_with("[exit 0,"));
        self.status(id, output, if ok { "completed" } else { "failed" })
    }
    pub(super) fn interrupt(&self, disabled: bool) -> io::Result<()> {
        if let Some(id) = self.tool.take() {
            let note = if disabled {
                "Tool not run: not authorized."
            } else {
                "Tool stopped. Check for partial effects before retrying."
            };
            self.status(&id, note, "failed")?;
        }
        Ok(())
    }
    pub(super) fn replay(
        &mut self,
        agent: &Agent,
        writer: tokio::sync::mpsc::Sender<Value>,
    ) -> Result<()> {
        self.replay_writer = Some(writer);
        let mut result = Ok(());
        let show_thinking = crate::config::thinking()? != "off";
        agent.session.visit_history(|item| {
            if result.is_ok() {
                result = self.replay_item(agent, item, show_thinking);
            }
        })?;
        result
    }
    fn replay_item(&self, agent: &Agent, item: &Value, show_thinking: bool) -> Result<()> {
        let safe = |s: &str| agent.model.redact(crate::bash::redact_output(s));
        let id = || {
            Value::String(
                agent
                    .model
                    .redact(item["call_id"].as_str().unwrap_or_default().to_owned()),
            )
        };
        match item["type"].as_str() {
            Some("summary") if show_thinking => self.text(
                "agent_thought_chunk",
                &safe(item["note"].as_str().unwrap_or_default()),
            )?,
            Some("function_call") => {
                let name = safe(item["name"].as_str().unwrap_or("tool"));
                let args = events::tool_args(item, &name, agent.model.config.key.as_deref());
                self.start(&id(), &name, &args)?;
            }
            Some("function_call_output") => {
                self.end(&id(), &safe(item["output"].as_str().unwrap_or_default()))?
            }
            _ => {
                let kind = match item["role"].as_str() {
                    Some("user") => "user_message_chunk",
                    Some("assistant") => "agent_message_chunk",
                    _ => return Ok(()),
                };
                self.text(kind, &safe(&crate::session::content_text(&item["content"])))?;
                for part in item["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["type"] == "input_image")
                {
                    match crate::attachments::image_data(&agent.session.transcript.dir, part) {
                        Ok(Some((mime, data))) => self.send(json!({
                            "sessionUpdate": kind,
                            "content": {"type":"image", "mimeType":mime, "data":data}
                        }))?,
                        _ => self.text(kind, "[image unavailable]")?,
                    }
                }
            }
        }
        Ok(())
    }
}

pub fn event(v: &Value) -> io::Result<()> {
    CURRENT.with(|out| {
        let delta = v["delta"].as_str().unwrap_or_default();
        match v["type"].as_str() {
            Some("text") => {
                out.published.borrow_mut().push_str(delta);
                out.text("agent_message_chunk", delta)
            }
            Some("reasoning") => {
                out.summary.borrow_mut().push_str(delta);
                out.text("agent_thought_chunk", delta)
            }
            Some("retry" | "transport_fallback") => {
                out.summary.borrow_mut().clear();
                out.published.borrow_mut().clear();
                out.text(
                    "agent_message_chunk",
                    "\n\n[Retrying the model request. Partial output may repeat.]\n\n",
                )
            }
            Some("tool_start") => {
                out.tool.replace(Some(v["call_id"].clone()));
                out.preview.borrow_mut().clear();
                out.start(
                    &v["call_id"],
                    v["name"].as_str().unwrap_or("tool"),
                    &v["args"],
                )
            }
            Some("tool_end") => {
                out.tool.take();
                out.status(
                    &v["call_id"],
                    v["result"].as_str().unwrap_or_default(),
                    if v["status"] == "succeeded" {
                        "completed"
                    } else {
                        "failed"
                    },
                )
            }
            _ => Ok(()),
        }
    })
}
// A provider can send just a prefix as deltas. Reconcile each model step,
// including messages before a tool call, against the redacted final text.
pub fn complete_text(reply: &str) -> io::Result<()> {
    CURRENT.with(|out| {
        let shown = out.published.take();
        if let Some(rest) = reply.strip_prefix(&shown) {
            out.text("agent_message_chunk", rest)
        } else if !reply.is_empty() {
            out.text("agent_message_chunk", &format!("\n\n{reply}"))
        } else {
            Ok(())
        }
    })
}
pub fn take_summary() -> Option<String> {
    CURRENT
        .try_with(|out| out.summary.take())
        .ok()
        .filter(|s| !s.is_empty())
}

pub fn tool_output(text: &str, replace: bool, clear: bool) -> io::Result<()> {
    CURRENT.with(|out| {
        let Some(id) = &*out.tool.borrow() else {
            return Ok(());
        };
        let mut preview = out.preview.borrow_mut();
        if clear {
            preview.clear();
        }
        if replace {
            let end = preview.rfind('\n').map_or(0, |i| i + 1);
            preview.truncate(end);
        }
        if preview.len() >= 40_000 {
            return Ok(());
        }
        let keep = text.floor_char_boundary(40_000 - preview.len());
        preview.push_str(&text[..keep]);
        out.status(id, &preview, "in_progress")
    })
}
