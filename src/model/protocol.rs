//! Keep the session and the authorization boundary in Responses item format.
//! Translate only at the HTTP boundary, never execute a streamed argument.
use super::*;
use crate::config::Provider;
use std::collections::BTreeMap;

pub fn request(body: &Value, provider: Provider) -> Result<Value> {
    let anth = provider == Provider::Anthropic;
    let mut messages: Vec<Value> = vec![];
    if !anth {
        messages.push(json!({"role":"system","content":body["instructions"]}));
    }
    for item in body["input"].as_array().context("missing input")? {
        match item["type"].as_str() {
            Some("reasoning") => continue,
            Some("function_call") => {
                let id = &item["call_id"];
                let name = &item["name"];
                let args = &item["arguments"];
                if anth {
                    let input: Value =
                        serde_json::from_str(args.as_str().context("missing tool input")?)?;
                    push(
                        &mut messages,
                        "assistant",
                        json!({"type":"tool_use","id":id,"name":name,"input":input}),
                    )?;
                } else {
                    if messages.last().is_none_or(|m| m["role"] != "assistant") {
                        messages.push(json!({"role":"assistant","content":null}));
                    }
                    let msg = messages.last_mut().context("missing assistant")?;
                    if msg["tool_calls"].is_null() {
                        msg["tool_calls"] = json!([]);
                    }
                    msg["tool_calls"].as_array_mut().context("invalid calls")?.push(json!({"id":id,"type":"function","function":{"name":name,"arguments":args}}));
                }
            }
            Some("function_call_output") => {
                if anth {
                    push(
                        &mut messages,
                        "user",
                        json!({"type":"tool_result","tool_use_id":item["call_id"],"content":item["output"]}),
                    )?;
                } else {
                    messages.push(json!({"role":"tool","tool_call_id":item["call_id"],"content":item["output"]}));
                }
            }
            _ => {
                let role = match item["role"].as_str() {
                    Some("assistant") => "assistant",
                    Some("user") => "user",
                    Some("developer" | "system") if anth => "user",
                    Some("developer" | "system") => "system",
                    _ => bail!("unsupported history item"),
                };
                let text = crate::session::content_text(&item["content"]);
                let mut parts = vec![];
                if !text.is_empty() {
                    parts.push(json!({"type":"text","text":text}));
                }
                if let Some(content) = item["content"].as_array() {
                    for p in content.iter().filter(|p| p["type"] == "input_image") {
                        let url = p["image_url"].as_str().context("missing image URL")?;
                        if anth {
                            let (mime, data) = url
                                .strip_prefix("data:")
                                .and_then(|s| s.split_once(";base64,"))
                                .context("Anthropic needs embedded images")?;
                            parts.push(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}}));
                        } else {
                            parts.push(json!({"type":"image_url","image_url":{"url":url}}));
                        }
                    }
                }
                if anth {
                    for part in parts {
                        push(&mut messages, role, part)?;
                    }
                } else if parts.iter().any(|p| p["type"] == "image_url") {
                    messages.push(json!({"role":role,"content":parts}));
                } else {
                    messages.push(json!({"role":role,"content":text}));
                }
            }
        }
    }
    let mut req = json!({"model":body["model"],"stream":body["stream"],"messages":messages});
    if anth {
        req["system"] = body["instructions"].clone();
        req["max_tokens"] = json!(body["max_output_tokens"].as_u64().unwrap_or(8192));
    } else {
        if body["stream"] == true {
            req["stream_options"] = json!({"include_usage":true});
        }
        if !body["reasoning"]["effort"].is_null() {
            req["reasoning_effort"] = body["reasoning"]["effort"].clone();
        }
        if !body["max_output_tokens"].is_null() {
            req["max_completion_tokens"] = body["max_output_tokens"].clone();
        }
    }
    if let Some(t) = body["tools"].get(0) {
        req["tools"] = if anth {
            json!([{"name":t["name"],"description":t["description"],"input_schema":t["parameters"]}])
        } else {
            json!([{"type":"function","function":{"name":t["name"],"description":t["description"],"parameters":t["parameters"]}}])
        };
    }
    Ok(req)
}
fn push(messages: &mut Vec<Value>, role: &str, part: Value) -> Result<()> {
    if messages.last().is_none_or(|m| m["role"] != role) {
        messages.push(json!({"role":role,"content":[]}));
    }
    messages.last_mut().context("missing message")?["content"]
        .as_array_mut()
        .context("invalid message")?
        .push(part);
    Ok(())
}
#[derive(Default)]
struct Tool {
    id: String,
    name: String,
    args: String,
    closed: bool,
}
#[derive(Default)]
pub(super) struct Parts {
    text: String,
    calls: BTreeMap<u64, Tool>,
    stop: Option<String>,
    usage: Value,
}
impl Parts {
    fn chat(
        &mut self,
        v: &Value,
        stream: bool,
        on_text: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        if v["usage"].is_object() {
            self.usage = v["usage"].clone();
        }
        let Some(choice) = v["choices"].get(0) else {
            ensure!(v["usage"].is_object(), "missing chat choices");
            return Ok(());
        };
        ensure!(self.stop.is_none(), "unexpected chat delta after finish");
        let msg = &choice[if stream { "delta" } else { "message" }];
        ensure!(msg["refusal"].is_null(), "model refused");
        if let Some(s) = msg["content"].as_str() {
            self.text += s;
            on_text(s)?;
        }
        if let Some(tools) = msg["tool_calls"].as_array() {
            for (i, t) in tools.iter().enumerate() {
                let index = if stream {
                    t["index"].as_u64().context("missing tool index")?
                } else {
                    i as u64
                };
                let call = self.calls.entry(index).or_default();
                if let Some(id) = t["id"].as_str() {
                    ensure!(call.id.is_empty() || call.id == id, "conflicting tool ID");
                    call.id = id.into();
                }
                let f = &t["function"];
                call.name += f["name"].as_str().unwrap_or_default();
                call.args += f["arguments"].as_str().unwrap_or_default();
                call.closed = true;
            }
        }
        self.stop = choice["finish_reason"].as_str().map(str::to_owned);
        Ok(())
    }
    fn block(&mut self, i: u64, b: &Value, closed: bool) -> Result<()> {
        if b["type"] == "text" {
            self.text += b["text"].as_str().unwrap_or_default();
        }
        if b["type"] == "tool_use" {
            ensure!(!self.calls.contains_key(&i), "duplicate content block");
            self.calls.insert(
                i,
                Tool {
                    id: b["id"].as_str().context("missing id")?.into(),
                    name: b["name"].as_str().context("missing tool name")?.into(),
                    args: if closed {
                        b["input"].to_string()
                    } else {
                        String::new()
                    },
                    closed,
                },
            );
        }
        Ok(())
    }
    pub fn event(
        &mut self,
        provider: Provider,
        kind: &str,
        v: &Value,
        on_text: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<Option<Response>> {
        if provider == Provider::Chat {
            if kind == "[DONE]" {
                return self.finish(provider).map(Some);
            }
            self.chat(v, true, on_text)?;
            return Ok(None);
        }
        let index = || v["index"].as_u64().context("missing block index");
        match kind {
            "message_start" => self.usage = v["message"]["usage"].clone(),
            "content_block_start" => self.block(index()?, &v["content_block"], false)?,
            "content_block_delta" => {
                let d = &v["delta"];
                match d["type"].as_str() {
                    Some("text_delta") => {
                        let s = d["text"].as_str().context("invalid text delta")?;
                        self.text += s;
                        on_text(s)?;
                    }
                    Some("input_json_delta") => {
                        let tool = self
                            .calls
                            .get_mut(&index()?)
                            .context("missing tool start")?;
                        ensure!(!tool.closed, "tool already closed");
                        tool.args += d["partial_json"]
                            .as_str()
                            .context("invalid JSON fragment")?;
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(c) = self.calls.get_mut(&index()?) {
                    c.closed = true;
                }
            }
            "message_delta" => {
                self.stop = v["delta"]["stop_reason"].as_str().map(str::to_owned);
                ensure!(self.usage.is_object(), "missing initial Anthropic usage");
                if let Some(usage) = v["usage"].as_object() {
                    for (k, value) in usage {
                        self.usage[k] = value.clone();
                    }
                }
            }
            "message_stop" => return self.finish(provider).map(Some),
            _ => {}
        }
        Ok(None)
    }
    pub fn decode(provider: Provider, v: &Value) -> Result<Response> {
        let mut parts = Self::default();
        if provider == Provider::Chat {
            parts.chat(v, false, &mut |_| Ok(()))?;
        } else {
            parts.stop = v["stop_reason"].as_str().map(str::to_owned);
            parts.usage = v["usage"].clone();
            for (i, b) in v["content"]
                .as_array()
                .context("missing content")?
                .iter()
                .enumerate()
            {
                parts.block(i as u64, b, true)?;
            }
        }
        parts.finish(provider)
    }
    fn finish(&mut self, provider: Provider) -> Result<Response> {
        let stop = self.stop.as_deref().context("missing finish reason")?;
        let incomplete = matches!(
            stop,
            "length" | "max_tokens" | "model_context_window_exceeded"
        );
        let tool_stop = matches!(stop, "tool_calls" | "tool_use");
        ensure!(
            incomplete
                || (tool_stop && !self.calls.is_empty())
                || (matches!(stop, "end_turn" | "stop" | "stop_sequence") && self.calls.is_empty()),
            "unexpected finish reason: {stop}"
        );
        let mut output = vec![];
        if !self.text.is_empty() {
            output.push(json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":self.text}]}));
        }
        if !incomplete {
            for c in self.calls.values() {
                ensure!(
                    c.closed
                        && !c.name.is_empty()
                        && !c.id.is_empty()
                        && serde_json::from_str::<Value>(&c.args).is_ok_and(|v| v.is_object()),
                    "incomplete tool call"
                );
                output.push(
                    json!({"type":"function_call","name":c.name,"arguments":c.args,"call_id":c.id}),
                );
            }
        }
        let u = &self.usage;
        let usage = if provider == Provider::Chat {
            json!({"input_tokens":u["prompt_tokens"],"output_tokens":u["completion_tokens"],"input_tokens_details":u["prompt_tokens_details"],"cost_usd":u["cost_usd"]})
        } else {
            let n = |k: &str| u[k].as_u64().unwrap_or_default();
            let cached = n("cache_read_input_tokens");
            json!({"input_tokens":n("input_tokens").saturating_add(cached).saturating_add(n("cache_creation_input_tokens")),"input_tokens_details":{"cached_tokens":cached},"output_tokens":u["output_tokens"],"cost_usd":u["cost_usd"]})
        };
        Ok(Response {
            prior_usage: vec![],
            steered: 0,
            status: if incomplete {
                "incomplete"
            } else {
                "completed"
            }
            .into(),
            output,
            usage,
            refusal: Value::Null,
            stop_reason: None,
        })
    }
}
