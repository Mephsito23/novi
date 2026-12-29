//! Keep the session and the authorization boundary in Responses item format.
//! Translate only at the HTTP boundary, never execute a streamed argument.
use super::*;
use crate::config::Provider;
use std::collections::BTreeMap;

pub(super) fn rejects_stream_options(error: &Value) -> bool {
    if let Some(param) = error["param"].as_str().filter(|p| !p.is_empty()) {
        return param.split(['.', '[']).next() == Some("stream_options");
    }
    let message = error["message"]
        .as_str()
        .or_else(|| error.as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    message
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|w| w == "stream_options")
        && [
            "not supported",
            "unsupported",
            "unknown",
            "invalid",
            "unrecognized",
            "unexpected",
            "not allowed",
            "not permitted",
            "does not support",
            "extra inputs",
        ]
        .iter()
        .any(|p| message.contains(p))
}

// Mistral requires nine alphanumeric characters. Map only the wire copy,
// after continuation lookup, preserving original IDs in the local transcript.
pub(super) fn mistral_ids(body: &mut Value, host: &str) {
    use sha2::{Digest, Sha256};
    let name = body["model"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let slug = name.rsplit('/').next().unwrap_or_default();
    if !host.ends_with(".mistral.ai")
        && !["mistral", "codestral", "devstral", "ministral", "pixtral"]
            .iter()
            .any(|s| slug.starts_with(s))
    {
        return;
    }
    let mut ids = BTreeMap::<String, String>::new();
    let mut used = HashSet::new();
    let mut convert = |v: &mut Value| {
        let Some(raw) = v.as_str() else {
            return;
        };
        let mapped = ids.entry(raw.to_owned()).or_insert_with(|| {
            let mut id: String = raw
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(9)
                .collect();
            if id.len() < 9 {
                id.push_str(&format!("{:x}", Sha256::digest(raw))[..9 - id.len()]);
            }
            while !used.insert(id.clone()) {
                id = format!("{:x}", Sha256::digest(format!("{id}x")))[..9].to_owned();
            }
            id
        });
        *v = mapped.clone().into();
    };
    if let Some(messages) = body["messages"].as_array_mut() {
        for msg in messages {
            if let Some(calls) = msg["tool_calls"].as_array_mut() {
                for c in calls {
                    convert(&mut c["id"]);
                }
            }
            if msg["role"] == "tool" {
                convert(&mut msg["tool_call_id"]);
            }
        }
    }
}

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
                let text = crate::session::content_text(&item["content"]);
                let role = match item["role"].as_str() {
                    Some("assistant") => "assistant",
                    Some("user") => "user",
                    Some("developer") if text.starts_with("[harness]") => "user",
                    Some("developer" | "system") if anth => "user",
                    Some("developer" | "system") => "system",
                    _ => bail!("unsupported history item"),
                };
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
        let levels = crate::config::claude_efforts(body["model"].as_str().unwrap_or_default());
        if !levels.is_empty() {
            let effort = body["reasoning"]["effort"].as_str().unwrap_or("high");
            ensure!(
                levels.contains(&effort),
                "unsupported Anthropic reasoning effort"
            );
            if effort == "none" {
                req["thinking"] = json!({"type":"disabled"});
            } else {
                req["thinking"] = json!({"type":"adaptive"});
                if body["reasoning"]["summary"] == "auto" {
                    req["thinking"]["display"] = json!("summarized");
                }
                req["output_config"] = json!({"effort":effort});
            }
        }
        let default_limit = if levels.is_empty() { 64_000 } else { 128_000 };
        req["max_tokens"] = json!(body["max_output_tokens"].as_u64().unwrap_or(default_limit));
    } else {
        if body["stream"] == true {
            req["stream_options"] = json!({"include_usage":true});
        }
        if !body["reasoning"]["effort"].is_null() {
            req["reasoning_effort"] = body["reasoning"]["effort"].clone();
        }
        if !body["max_output_tokens"].is_null() {
            let model = body["model"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let slug = model.rsplit('/').next().unwrap_or_default();
            let modern = ["o1", "o3", "o4", "gpt-5", "gpt-6"]
                .iter()
                .any(|p| slug.starts_with(p));
            req[if modern {
                "max_completion_tokens"
            } else {
                "max_tokens"
            }] = body["max_output_tokens"].clone();
        }
    }
    if let Some(tools) = body["tools"].as_array().filter(|ts| !ts.is_empty()) {
        if body["parallel_tool_calls"] == false {
            if anth {
                req["tool_choice"] = json!({"type":"auto","disable_parallel_tool_use":true});
            } else {
                req["parallel_tool_calls"] = false.into();
            }
        }
        req["tools"] = tools.iter().map(|t| if anth {
            json!({"name":t["name"],"description":t["description"],"input_schema":t["parameters"]})
        } else {
            json!({"type":"function","function":{"name":t["name"],"description":t["description"],"parameters":t["parameters"]}})
        }).collect();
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
    summary: String,
    blocks: BTreeMap<u64, Value>,
    calls: BTreeMap<u64, Tool>,
    stop: Option<String>,
    refused: bool,
    usage: Value,
}
impl Parts {
    fn thinking(
        &mut self,
        s: &str,
        stream: bool,
        on_delta: &mut impl FnMut(Delta<'_>) -> Result<()>,
    ) -> Result<()> {
        self.summary += s;
        if stream && !s.is_empty() {
            on_delta(Delta::Reasoning(s))?;
        }
        Ok(())
    }
    fn chat(
        &mut self,
        v: &Value,
        stream: bool,
        on_delta: &mut impl FnMut(Delta<'_>) -> Result<()>,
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
        self.refused |= !msg["refusal"].is_null();
        if self.refused {
            self.stop = choice["finish_reason"].as_str().map(str::to_owned);
            return Ok(());
        }
        if let Some(details) = msg["reasoning_details"].as_array() {
            for (i, part) in details.iter().enumerate() {
                let index = part["index"].as_u64().unwrap_or(i as u64);
                let block = self.blocks.entry(index).or_insert_with(|| json!({}));
                if let Some(fields) = part.as_object() {
                    for (k, v) in fields {
                        if matches!(k.as_str(), "text" | "summary" | "data" | "signature")
                            && let Some(s) = v.as_str()
                        {
                            if let Value::String(content) = &mut block[k] {
                                content.push_str(s)
                            } else {
                                block[k] = v.clone();
                            }
                        } else {
                            block[k] = v.clone();
                        }
                    }
                }
            }
        }
        if let Some(piece) = msg["reasoning_content"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| msg["reasoning"].as_str())
        {
            self.thinking(piece, stream, on_delta)?;
        } else if let Some(details) = msg["reasoning_details"].as_array() {
            for detail in details {
                if let Some(piece) = detail["summary"]
                    .as_str()
                    .or_else(|| detail["text"].as_str())
                {
                    self.thinking(piece, stream, on_delta)?;
                }
            }
        }
        if let Some(s) = msg["content"].as_str().filter(|s| !s.is_empty()) {
            if stream && !self.summary.is_empty() && self.text.is_empty() {
                crate::tui::summary("", true);
            }
            self.text += s;
            on_delta(Delta::Text(s))?;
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
                let fragment = f["arguments"].as_str().unwrap_or_default();
                if !fragment.is_empty() {
                    crate::cli::events::activity();
                }
                call.args += fragment;
                call.closed = true;
            }
        }
        self.stop = choice["finish_reason"].as_str().map(str::to_owned);
        Ok(())
    }
    fn block(
        &mut self,
        i: u64,
        b: &Value,
        closed: bool,
        on_delta: &mut impl FnMut(Delta<'_>) -> Result<()>,
    ) -> Result<()> {
        if matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking")) {
            self.blocks.insert(i, b.clone());
        }
        if b["type"] == "thinking"
            && let Some(s) = b["thinking"].as_str()
        {
            self.thinking(s, !closed, on_delta)?;
        }
        if b["type"] == "text" {
            let text = b["text"].as_str().unwrap_or_default();
            self.text += text;
            if !closed && !text.is_empty() {
                on_delta(Delta::Text(text))?;
            }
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
        on_delta: &mut impl FnMut(Delta<'_>) -> Result<()>,
    ) -> Result<Option<Response>> {
        if provider == Provider::Chat {
            if kind == "[DONE]" {
                return self.finish(provider).map(Some);
            }
            self.chat(v, true, on_delta)?;
            return Ok(None);
        }
        let index = || v["index"].as_u64().context("missing block index");
        match kind {
            "message_start" => self.usage = v["message"]["usage"].clone(),
            "content_block_start" => self.block(index()?, &v["content_block"], false, on_delta)?,
            "content_block_delta" => {
                let d = &v["delta"];
                match d["type"].as_str() {
                    Some("thinking_delta" | "signature_delta") => {
                        let key = if d["type"] == "thinking_delta" {
                            "thinking"
                        } else {
                            "signature"
                        };
                        let piece = d[key].as_str().context("missing thinking fragment")?;
                        if let Some(b) = self.blocks.get_mut(&index()?)
                            && b["type"] == "thinking"
                        {
                            if let Value::String(content) = &mut b[key] {
                                content.push_str(piece)
                            } else {
                                b[key] = piece.into();
                            }
                        }
                        if key == "thinking" {
                            self.thinking(piece, true, on_delta)?;
                        }
                    }
                    Some("text_delta") => {
                        let s = d["text"].as_str().context("invalid text delta")?;
                        self.text += s;
                        on_delta(Delta::Text(s))?;
                    }
                    Some("input_json_delta") => {
                        let tool = self
                            .calls
                            .get_mut(&index()?)
                            .context("missing tool start")?;
                        ensure!(!tool.closed, "tool already closed");
                        let fragment = d["partial_json"]
                            .as_str()
                            .context("invalid JSON fragment")?;
                        if !fragment.is_empty() {
                            crate::cli::events::activity();
                        }
                        tool.args += fragment;
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                crate::tui::summary("", true);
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
                parts.block(i as u64, b, true, &mut |_| Ok(()))?;
            }
        }
        parts.finish(provider)
    }
    pub(super) fn text_finished(&self) -> bool {
        self.calls.is_empty()
            && !self.text.trim().is_empty()
            && matches!(
                self.stop.as_deref(),
                Some("stop" | "stop_sequence" | "end_turn")
            )
    }
    pub(super) fn finish(&mut self, provider: Provider) -> Result<Response> {
        let stop = if self.refused {
            "refusal"
        } else {
            self.stop.as_deref().context("missing finish reason")?
        };
        let refused = matches!(stop, "refusal" | "content_filter");
        if refused {
            self.calls.clear();
            self.summary.clear();
            self.text.clear();
        }
        let incomplete = matches!(
            stop,
            "length" | "max_tokens" | "model_context_window_exceeded"
        );
        let tool_stop = matches!(stop, "tool_calls" | "tool_use");
        ensure!(
            incomplete
                || refused
                || (tool_stop && !self.calls.is_empty())
                || (matches!(stop, "end_turn" | "stop" | "stop_sequence") && self.calls.is_empty()),
            "unexpected finish reason: {stop}"
        );
        let mut output = vec![];
        if !self.summary.is_empty() {
            output.push(
                json!({"type":"reasoning","summary":[{"type":"summary_text","text":self.summary}]}),
            );
        }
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
            anthropic_usage(u)
        };
        // Only a completed batch may need the provider's signed thinking blocks
        // or reasoning_content. Keep them outside the editable transcript.
        let continuation = self
            .calls
            .values()
            .next()
            .filter(|_| tool_stop)
            .map(|call| {
                let blocks = std::mem::take(&mut self.blocks)
                    .into_values()
                    .collect::<Vec<_>>();
                (
                    call.id.clone(),
                    json!({"blocks":blocks,"text":self.summary}),
                )
            });
        Ok(Response {
            streamed: false,
            continuation,
            cache: None,
            prior_usage: vec![],
            steered: vec![],
            status: if incomplete {
                "incomplete"
            } else {
                "completed"
            }
            .into(),
            output,
            usage,
            refusal: Value::Null,
            stop_reason: refused.then(|| "refusal".to_owned()),
        })
    }
}

pub(super) fn continue_tools(body: &mut Value, host: &str, ongoing: &BTreeMap<String, Value>) {
    let name = body["model"]
        .as_str()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let interleaved = ["deepseek-", "kimi-k", "qwen3", "qwen4", "glm-", "minimax-"]
        .iter()
        .any(|p| name.starts_with(p))
        || matches!(
            host,
            "api.deepseek.com"
                | "api.moonshot.cn"
                | "api.moonshot.ai"
                | "open.bigmodel.cn"
                | "api.z.ai"
        );
    let Some(messages) = body["messages"].as_array_mut() else {
        return;
    };
    for msg in messages.iter_mut().filter(|m| m["role"] == "assistant") {
        if let Some(id) = msg["tool_calls"][0]["id"].as_str() {
            if host == "openrouter.ai" {
                if let Some(row) = ongoing.get(id)
                    && row["blocks"].as_array().is_some_and(|a| !a.is_empty())
                {
                    msg["reasoning_details"] = row["blocks"].clone();
                }
            } else if interleaved {
                msg["reasoning_content"] = ongoing
                    .get(id)
                    .and_then(|r| r["text"].as_str())
                    .unwrap_or_default()
                    .into();
            }
        } else if let Some(parts) = msg["content"].as_array_mut()
            && let Some(id) = parts
                .iter()
                .find(|p| p["type"] == "tool_use")
                .and_then(|p| p["id"].as_str())
            && let Some(blocks) = ongoing.get(id).and_then(|r| r["blocks"].as_array())
        {
            parts.splice(0..0, blocks.iter().cloned());
        }
    }
}
// FreeHand providers._chat_effort. A compatible gateway may still use generic fields.
pub(super) fn chat_options(req: &mut Value, host: &str) {
    let Some(e) = req["reasoning_effort"].as_str().map(str::to_owned) else {
        return;
    };
    let model = req["model"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let slug = model.rsplit('/').next().unwrap_or_default();
    let off = e == "none";
    let toggle = if off { "disabled" } else { "enabled" };
    let Some(fields) = req.as_object_mut() else {
        return;
    };
    fields.remove("reasoning_effort");
    let extra = if host == "openrouter.ai" {
        json!({"reasoning":{"effort":e}})
    } else if host == "api.mistral.ai"
        && !slug.starts_with("deepseek-")
        && !slug.starts_with("mistral-medium-")
        && (!slug.starts_with("mistral-large-4") || off)
    {
        json!({})
    } else if host == "api.deepseek.com"
        || host != "api.mistral.ai"
            && (slug.starts_with("deepseek-v4")
                || slug.starts_with("deepseek-reasoner")
                || slug.starts_with("deepseek-v3.2"))
    {
        if !off && (slug.starts_with("deepseek-v4") || slug.starts_with("deepseek-flash")) {
            json!({"thinking":{"type":toggle},"reasoning_effort":e})
        } else {
            json!({"thinking":{"type":toggle}})
        }
    } else if host.ends_with(".aliyuncs.com") || host.ends_with(".qwencloud.com") {
        if !off && (slug.starts_with("qwen3.8") || slug.starts_with("qwen4")) {
            json!({"enable_thinking":true,"reasoning_effort":e})
        } else {
            json!({"enable_thinking":!off})
        }
    } else if slug.starts_with("kimi-k2.7") {
        json!({"thinking":{"type":"enabled"}})
    } else if slug.starts_with("kimi-k2.5") || slug.starts_with("kimi-k2.6") {
        json!({"thinking":{"type":toggle}})
    } else if slug.starts_with("glm-") {
        let always = slug
            .strip_prefix("glm-")
            .and_then(|v| v.split('-').next())
            .is_some_and(|v| {
                let mut numbers = v.split('.').filter_map(|s| s.parse::<u32>().ok());
                (
                    numbers.next().unwrap_or_default(),
                    numbers.next().unwrap_or_default(),
                ) >= (5, 3)
            });
        if !off && (always || slug.starts_with("glm-5.2")) {
            json!({"thinking":{"type":"enabled"},"reasoning_effort":e})
        } else {
            json!({"thinking":{"type":if always{"enabled"}else{toggle}}})
        }
    } else if slug.starts_with("minimax-m3") && !slug.starts_with("minimax-m3.1") {
        json!({"thinking":{"type":if off{"disabled"}else{"adaptive"}}})
    } else if slug.starts_with("minimax-m2")
        || slug.starts_with("kimi-k2")
        || off
            && (host == "generativelanguage.googleapis.com"
                || slug.starts_with("kimi-k3")
                || slug.starts_with("minimax-")
                || host == "api.groq.com" && slug.starts_with("gpt-oss"))
    {
        json!({})
    } else {
        json!({"reasoning_effort":e})
    };
    if let Value::Object(m) = extra {
        fields.extend(m);
    }
}
pub(super) fn anthropic_usage(u: &Value) -> Value {
    let n = |k: &str| u[k].as_u64().unwrap_or_default();
    let cached = n("cache_read_input_tokens");
    let written = n("cache_creation_input_tokens");
    json!({"input_tokens":n("input_tokens").saturating_add(cached).saturating_add(written),"input_tokens_details":{"cached_tokens":cached,"cache_write_tokens":written},"output_tokens":u["output_tokens"],"cost_usd":u["cost_usd"]})
}

#[cfg(test)]
mod effort_tests {
    use super::*;
    #[test]
    fn provider_refusals_are_typed_and_cannot_execute_tools() {
        for (provider, data) in [
            (
                Provider::Chat,
                json!({"choices":[{"message":{"refusal":"declined"},"finish_reason":"stop"}]}),
            ),
            (
                Provider::Chat,
                json!({"choices":[{"message":{},"finish_reason":"content_filter"}]}),
            ),
            (
                Provider::Anthropic,
                json!({"stop_reason":"refusal","content":[{"type":"tool_use","name":"bash","id":"a","input":{}}]}),
            ),
        ] {
            let response = Parts::decode(provider, &data).unwrap();
            let mut seen = HashSet::new();
            assert!(response.digest(&mut seen).is_err_and(|e| e.is::<Refusal>()));
            assert!(seen.is_empty());
        }
    }
    #[test]
    fn streamed_summaries_are_separate_from_text_and_tool_input() {
        for provider in [Provider::Chat, Provider::Anthropic] {
            let mut parts = Parts::default();
            for word in ["check ", "files"] {
                let event = if provider == Provider::Chat {
                    json!({"choices":[{"delta":{"reasoning_content":word}}]})
                } else {
                    json!({"index":0,"delta":{"type":"thinking_delta","thinking":word}})
                };
                parts
                    .event(provider, "content_block_delta", &event, &mut |d| {
                        assert!(matches!(d, Delta::Reasoning(s) if s==word));
                        Ok(())
                    })
                    .unwrap();
            }
            parts.stop = Some("stop".into());
            let response = parts.finish(provider).unwrap();
            assert_eq!(response.output[0]["summary"][0]["text"], "check files");
            assert!(
                response
                    .digest(&mut HashSet::new())
                    .unwrap()
                    .items
                    .is_empty()
            );
        }
    }
    #[test]
    fn provider_specific_effort_and_tool_round_trip() {
        let mut req = json!({"model":"deepseek-v4-pro","reasoning_effort":"high","messages":[{"role":"assistant","tool_calls":[{"id":"a"}]}]});
        chat_options(&mut req, "api.deepseek.com");
        assert_eq!(req["thinking"]["type"], "enabled");
        let ongoing = BTreeMap::from([(
            "a".into(),
            json!({"text":"summary","blocks":[{"type":"thinking","signature":"sig"}]}),
        )]);
        continue_tools(&mut req, "api.deepseek.com", &ongoing);
        assert_eq!(req["messages"][0]["reasoning_content"], "summary");
        let mut q = json!({"model":"qwen3.8-max","reasoning_effort":"none"});
        chat_options(&mut q, "dashscope.aliyuncs.com");
        assert_eq!(q["enable_thinking"], false);
        assert!(q.get("reasoning_effort").is_none());
        let mut a =
            json!({"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"a"}]}]});
        continue_tools(&mut a, "api.anthropic.com", &ongoing);
        assert_eq!(a["messages"][0]["content"][0]["signature"], "sig");
    }
    #[test]
    fn all_tool_schemas_reach_chat_and_anthropic() {
        let tools = crate::agent::tools::specs();
        let body = json!({"input":[],"tools":tools});
        for provider in [Provider::Chat, Provider::Anthropic] {
            let req = request(&body, provider).unwrap();
            for (i, tool) in tools.as_array().unwrap().iter().enumerate() {
                let wire = &req["tools"][i];
                if provider == Provider::Chat {
                    assert_eq!(wire["function"]["name"], tool["name"]);
                    assert_eq!(wire["function"]["parameters"], tool["parameters"]);
                } else {
                    assert_eq!(wire["name"], tool["name"]);
                    assert_eq!(wire["input_schema"], tool["parameters"]);
                }
            }
        }
    }
    #[test]
    fn claude_request_defaults_and_tool_policy() {
        let make = |model: &str| {
            request(&json!({"model":model,"input":[],"reasoning":{"summary":"auto"},"tools":[{"name":"bash"}],"parallel_tool_calls":false}),Provider::Anthropic).unwrap()
        };
        let req = make("claude-sonnet-4-6");
        assert_eq!(
            req["thinking"],
            json!({"type":"adaptive","display":"summarized"})
        );
        assert_eq!(req["output_config"]["effort"], "high");
        assert_eq!(req["max_tokens"], 128000);
        assert_eq!(req["tool_choice"]["disable_parallel_tool_use"], true);
        let explicit=request(&json!({"model":"claude-sonnet-4-6", "input":[], "max_output_tokens":1234, "reasoning":{"effort":"low"}}),Provider::Anthropic).unwrap();
        assert_eq!(explicit["max_tokens"], 1234);
        assert_eq!(explicit["output_config"]["effort"], "low");
        assert!(explicit["thinking"].get("display").is_none());
        let chat = request(
            &json!({"input":[],"tools":[{"name":"bash"}],"parallel_tool_calls":false}),
            Provider::Chat,
        )
        .unwrap();
        assert_eq!(chat["parallel_tool_calls"], false);
        let old = make("claude-3-5-sonnet");
        assert_eq!(old["max_tokens"], 64000);
        assert!(old.get("thinking").is_none());
    }
    #[test]
    fn anthropic_effort_and_disabled_thinking() {
        let make = |model: &str, effort: &str| {
            request(
                &json!({"input":[],"model":model,"reasoning":{"effort":effort,"summary":"auto"}}),
                Provider::Anthropic,
            )
            .unwrap()
        };
        let active = make("claude-sonnet-4-6", "high");
        assert_eq!(active["thinking"]["type"], "adaptive");
        assert_eq!(active["output_config"]["effort"], "high");
        let disabled = make("claude-sonnet-4-6", "none");
        assert_eq!(disabled["thinking"]["type"], "disabled");
        assert!(disabled.get("output_config").is_none());
        assert!(
            make("region/claude-haiku-4-5", "high")
                .get("thinking")
                .is_none()
        );
    }
}
