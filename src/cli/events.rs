//! One `-p --json` invocation. Only the outer driver writes the terminal result,
//! after the agent has saved the session and run its completion hooks.
use crate::{
    agent, bash,
    model::Model,
    session::{Info, Session},
    style,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    io::{self, Write},
};

#[derive(Default)]
struct Output {
    result: Value,
    legacy: bool,
    reasoning: bool,
    tool: Option<Value>,
    compaction: Option<Value>,
}
tokio::task_local! { static OUTPUT: RefCell<Output>; }

pub fn active() -> bool {
    OUTPUT.try_with(|_| ()).is_ok()
}
pub fn schema_v1() -> bool {
    OUTPUT.try_with(|o| !o.borrow().legacy).unwrap_or(false)
}
pub fn reasoning() -> bool {
    OUTPUT.try_with(|o| o.borrow().reasoning).unwrap_or(false)
}
fn write(event: &Value) -> io::Result<()> {
    if crate::acp::active() {
        return crate::acp::event(event);
    }
    let mut out = io::stdout().lock();
    writeln!(out, "{event}")?;
    out.flush()
}
pub fn emit(event: Value) -> io::Result<()> {
    if schema_v1() {
        write(&event)?;
    }
    Ok(())
}

impl Output {
    fn finish(&mut self, outcome: &Result<()>) -> io::Result<()> {
        if let Err(err) = outcome {
            let interrupted = err
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted);
            let error = style::clean(&bash::redact_output(&err.to_string()));
            if !self.legacy
                && let Some(mut tool) = self.tool.take()
            {
                tool["result"] = json!(if interrupted {
                    "Interrupted · result unknown"
                } else {
                    &error
                });
                tool["error"] = json!(true);
                write(&tool)?;
            }
            if let Some(event) = self.compaction.take() {
                write(&json!({"type":"compaction_failed","error":error,
                    "stage":if event["type"]=="compaction" {"validation"} else {"summary"}}))?;
            }
            self.result["status"] = json!(if interrupted {
                "interrupted"
            } else {
                agent::failure_status(err)
            });
            self.result["error"] = json!(error);
            if !self.legacy {
                self.result["summary"] = error.into();
            }
        }
        self.result["type"] = json!("result");
        write(&self.result)
    }
}

pub async fn acp<T>(task: impl Future<Output = T>) -> Result<T> {
    let output = Output {
        reasoning: crate::config::thinking()? != "off",
        ..Output::default()
    };
    Ok(OUTPUT.scope(RefCell::new(output), task).await)
}

pub async fn run(task: impl Future<Output = Result<()>>, legacy: bool) -> Result<()> {
    let output = RefCell::new(Output {
        legacy,
        ..Output::default()
    });
    OUTPUT
        .scope(output, async {
            let outcome = task.await;
            OUTPUT.with(|state| state.borrow_mut().finish(&outcome))?;
            outcome
        })
        .await
}

pub fn session(session: &Session, model: &Model, resumed: bool) -> Result<()> {
    if !active() {
        return Ok(());
    }
    if !schema_v1() {
        write(&json!({"type":"start","session":session.info.id,"model":model.config.model}))?;
        return Ok(());
    }
    let reasoning = crate::config::thinking()? != "off";
    let dir = &session.transcript.dir;
    OUTPUT.with(|o| {
        let mut out = o.borrow_mut();
        out.reasoning = reasoning;
        out.result = json!({"session":dir,"model":model.config.model,"status":if resumed {"replied"} else {"done"}});
    });
    usage(&session.info);
    emit(
        json!({"type":"session","schema":1,"version":env!("CARGO_PKG_VERSION"),"id":session.info.id,"path":dir,"resumed":resumed,"model":model.config.model}),
    )?;
    Ok(())
}

pub fn step_usage(input: u64, output: Option<u64>) -> io::Result<()> {
    if active() {
        write(&json!({"type":"usage","input_tokens":input,"output_tokens":output}))?;
    }
    Ok(())
}
pub fn usage(info: &Info) {
    if !schema_v1() {
        return;
    }
    OUTPUT.with(|o| o.borrow_mut().result["usage"] = json!({
        "model_calls":info.calls(),"tool_calls":info.tool_calls,"input_tokens":info.input_tokens,
        "cached_tokens":info.cached_tokens,"cache_write_tokens":info.cache_write_tokens,
        "output_tokens":info.output_tokens,"cost_usd":info.cost_usd
    }));
}
pub fn answer(text: String) {
    OUTPUT.with(|o| {
        let mut out = o.borrow_mut();
        if out.legacy {
            out.result["status"] = json!("ok");
        }
        out.result["summary"] = text.into();
    });
}

pub fn tool_start(call: &Value, model: &Model) -> Result<()> {
    if !active() {
        return Ok(());
    }
    let name = model.redact(call["name"].as_str().unwrap_or_default().to_owned());
    let id = model.redact(call["call_id"].as_str().unwrap_or_default().to_owned());
    if !schema_v1() {
        write(&json!({"type":"tool_request","call_id":id,"name":name}))?;
        OUTPUT.with(|o| o.borrow_mut().tool = Some(json!({"type":"tool_result","call_id":id})));
        return Ok(());
    }
    let args = tool_args(call, &name, model.config.key.as_deref());
    emit(json!({"type":"tool_start","call_id":id,"name":name,"args":args}))?;
    OUTPUT
        .with(|o| o.borrow_mut().tool = Some(json!({"type":"tool_end","call_id":id,"name":name})));
    Ok(())
}

pub fn tool_args(call: &Value, name: &str, key: Option<&str>) -> Value {
    let mut args = serde_json::from_str::<Value>(call["arguments"].as_str().unwrap_or_default())
        .unwrap_or_default();
    // Never forward malformed argument blobs or arbitrary extra fields.
    if let Some(obj) = args.as_object_mut() {
        let spec = crate::agent::tools::definition(name);
        obj.retain(|k, v| {
            let Some(field) = spec.and_then(|tool| tool["parameters"]["properties"].get(k)) else {
                return false;
            };
            // Never put the contents of edits or whole files in tool_start.
            match field["type"].as_str() {
                Some("string") => !matches!(k.as_str(), "content" | "old" | "new") && v.is_string(),
                Some("integer") => v.is_u64(),
                Some("boolean") => v.is_boolean(),
                Some("array") if k == "files" => v
                    .as_array()
                    .is_some_and(|a| a.len() <= 16 && a.iter().all(Value::is_string)),
                _ => false,
            }
        });
        crate::trace::sanitize(&mut args, key);
        args
    } else {
        Value::Null
    }
}
pub fn tool_end(output: &str) -> io::Result<()> {
    if !active() {
        return Ok(());
    }
    if let Some(mut event) = OUTPUT.with(|o| o.borrow_mut().tool.take()) {
        event[if schema_v1() { "result" } else { "output" }] = json!(output);
        write(&event)?;
    }
    Ok(())
}

// A proposed summary is provisional until the next request accepts it.
pub fn compaction_start(tokens: u64, reason: &str) -> io::Result<()> {
    if !schema_v1() {
        return Ok(());
    }
    let event = json!({"type":"compaction_start","tokens_before":tokens,"reason":reason});
    write(&event)?;
    OUTPUT.with(|o| o.borrow_mut().compaction = Some(event));
    Ok(())
}
// FreeHand reports the prepared replacement before model_call. Keep the
// validation pending until the service accepts it and the file is saved.
pub fn prepared(
    after: u64,
    old: usize,
    new: usize,
    archive: &std::path::Path,
    fallback: bool,
) -> io::Result<()> {
    if !schema_v1() {
        return Ok(());
    }
    OUTPUT.with(|o| {
        if let Some(event) = &mut o.borrow_mut().compaction {
            event["type"] = json!("compaction");
            event["estimated_tokens_after"] = json!(after);
            event["old_items"] = json!(old);
            event["new_items"] = json!(new);
            event["archive"] = json!(archive);
            event["fallback"] = json!(fallback);
            event["pending_validation"] = json!(true);
            write(event)?;
        }
        Ok(())
    })
}
pub fn compaction_end(error: Option<&str>) -> io::Result<()> {
    if schema_v1() {
        OUTPUT.with(|o| o.borrow_mut().compaction = None);
        if let Some(error) = error {
            write(&json!({"type":"compaction_failed","error":error,"stage":"summary"}))?;
        }
    }
    Ok(())
}

pub fn fallback(detail: &str) -> io::Result<()> {
    emit(
        json!({"type":"transport_fallback","message":"Falling back from WebSockets to HTTP streaming.","detail":detail}),
    )
}

// Keep a possible prefix of the configured secret across network chunks. An
// interrupted attempt drops the pending suffix rather than publishing it.
#[derive(Default)]
struct Channel {
    seen: bool,
    pending: String,
}
impl Channel {
    fn push(&mut self, model: &Model, name: &str, fragment: &str) -> io::Result<()> {
        self.seen |= !fragment.is_empty();
        self.pending.push_str(fragment);
        let mut safe = model.redact(std::mem::take(&mut self.pending));
        if let Some(key) = &model.config.key {
            let len = (1..key.len().min(safe.len() + 1))
                .rev()
                .find(|&n| safe.as_bytes().ends_with(&key.as_bytes()[..n]))
                .unwrap_or_default();
            self.pending = safe.split_off(safe.len() - len);
        }
        if !safe.is_empty() {
            write(&json!({"type":name,"delta":bash::redact_output(&safe)}))?;
        }
        Ok(())
    }
    fn flush(&self, name: &str) -> io::Result<()> {
        if !self.pending.is_empty() {
            write(&json!({"type":name,"delta":self.pending}))?;
        }
        Ok(())
    }
}
#[derive(Default)]
pub struct Deltas {
    text: Channel,
    reasoning: Channel,
}
impl Deltas {
    pub fn push(&mut self, model: &Model, d: crate::model::Delta<'_>) -> io::Result<()> {
        match d {
            crate::model::Delta::Text(s) => self.text.push(model, "text", s),
            crate::model::Delta::Reasoning(s) if reasoning() => {
                self.reasoning.push(model, "reasoning", s)
            }
            _ => Ok(()),
        }
    }
    pub fn published(&self) -> bool {
        self.text.seen || self.reasoning.seen
    }
    pub fn finish(&mut self, model: &Model, response: &crate::model::Response) -> io::Result<()> {
        if reasoning() && !self.reasoning.seen {
            for s in response.summaries() {
                self.reasoning.push(model, "reasoning", s)?;
            }
        }
        self.reasoning.flush("reasoning")?;
        self.text.flush("text")
    }
    pub fn has_text(&self) -> bool {
        self.text.seen
    }
}
