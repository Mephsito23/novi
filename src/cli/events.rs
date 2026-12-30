//! One `-p --json` invocation. Only the outer driver writes the terminal result,
//! after the agent has saved the session and run its completion hooks.
use super::automation;
pub(crate) use super::automation::{activity, applied, boundary, phase, queued, run_id, stage};
pub(crate) fn failure_phase(phase: &'static str) {
    let _ = OUTPUT.try_with(|o| o.borrow_mut().result["phase"] = phase.into());
}
use crate::{
    agent, bash,
    model::Model,
    session::{Info, Session},
    style,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::{cell::RefCell, io};

#[derive(Default)]
struct Output {
    result: Value,
    baseline: Value,
    tool_started: Option<std::time::Instant>,
    reasoning: bool,
    tool: Option<Value>,
    compaction: Option<Value>,
}
tokio::task_local! { static OUTPUT: RefCell<Output>; }

// In-process consumers receive the same redacted events without opening stdout.
type Observer = Box<dyn Fn(&Value) -> io::Result<()>>;
tokio::task_local! { static CAPTURE: Observer; }
pub(super) async fn capture(
    observe: impl Fn(&Value) -> io::Result<()> + 'static,
    task: impl Future<Output = Result<()>>,
) -> Result<Value> {
    CAPTURE
        .scope(
            Box::new(observe),
            OUTPUT.scope(RefCell::default(), async {
                task.await?;
                Ok(OUTPUT.with(|o| o.take().result))
            }),
        )
        .await
}

pub fn active() -> bool {
    OUTPUT.try_with(|_| ()).is_ok()
}
pub fn shared_budget() -> bool {
    active() && !crate::acp::active()
}
pub fn reasoning() -> bool {
    OUTPUT.try_with(|o| o.borrow().reasoning).unwrap_or(false)
}
fn write(event: &Value) -> io::Result<()> {
    if crate::acp::active() {
        return crate::acp::event(event);
    }
    if let Ok(delivery) = CAPTURE.try_with(|observe| observe(event)) {
        return delivery;
    }
    automation::write(event)
}
pub fn emit(event: Value) -> io::Result<()> {
    if active() {
        write(&event)?;
    }
    Ok(())
}

impl Output {
    fn close_tool(&mut self, output: &str) -> io::Result<()> {
        if let Some(mut tool) = self.tool.take() {
            let status = tool["status"].as_str().unwrap_or("unknown");
            let counts = &mut self.result["tool_summary"];
            for key in [status]
                .into_iter()
                .chain((tool["executed"] == true).then_some("executed"))
            {
                counts[key] = json!(counts[key].as_u64().unwrap_or(0) + 1);
            }
            if let Some(change) = tool["change"].as_str() {
                let changes = &mut self.result["native_file_changes"];
                changes[change] = json!(changes[change].as_u64().unwrap_or(0) + 1);
            }
            tool["error_code"] = json!(match status {
                "denied" => Some("TOOL_DENIED"),
                "invalid" => Some("INVALID_TOOL_CALL"),
                "timeout" => Some("TOOL_TIMEOUT"),
                "unknown" => Some("SIDE_EFFECT_UNKNOWN"),
                "cancelled" => Some("INTERRUPTED"),
                "failed" => Some("TOOL_FAILED"),
                _ => None,
            });
            tool["result"] = json!(output);
            tool["duration_ms"] = json!(self.tool_started.take().map(|s| s.elapsed().as_millis()));
            write(&tool)?;
        }
        Ok(())
    }
    fn finish(&mut self, outcome: &Result<()>) -> io::Result<()> {
        if let Err(err) = outcome {
            let interrupted = err
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted);
            let error = style::clean(&bash::redact_output(&err.to_string()));
            let code = automation::error_code(err);
            if self.result["phase"].is_null() {
                self.result["phase"] = automation::phase().into();
            }
            self.result["error_code"] = code.into();
            self.result["stop_reason"] = code.into();
            if let Some(tool) = self.tool.as_mut()
                && tool["executed"] == false
            {
                tool["status"] = if code == "TOOL_DENIED" {
                    "denied"
                } else {
                    "cancelled"
                }
                .into();
            }
            // A broken stdout must not prevent the final result reaching the local journal.
            let _ = self.close_tool(&error);
            let safe_to_retry = matches!(
                code,
                "RATE_LIMITED" | "PROVIDER_UNAVAILABLE" | "NETWORK_ERROR"
            ) && self.result["tool_summary"]["executed"] == 0
                && self.result["session_usage"]["cost_usd"].is_number();
            self.result["retryable"] = json!(code == "SESSION_BUSY" || safe_to_retry);
            if let Some(event) = self.compaction.take() {
                let _ = write(&json!({"type":"compaction_failed","error":error,
                    "stage":if event["type"]=="compaction" {"validation"} else {"summary"}}));
            }
            self.result["status"] = json!(if interrupted {
                "interrupted"
            } else {
                agent::failure_status(err)
            });
            self.result["error"] = json!(error);
            self.result["summary"] = error.into();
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

pub async fn run(task: impl Future<Output = Result<()>>) -> Result<()> {
    let output = RefCell::new(Output::default());
    OUTPUT
        .scope(output, async {
            let outcome = task.await;
            automation::release_snapshot();
            let delivery = OUTPUT.with(|state| state.borrow_mut().finish(&outcome));
            outcome?;
            Ok(delivery?)
        })
        .await
}

pub fn session(session: &Session, model: &Model, resumed: bool) -> Result<()> {
    if !active() {
        return Ok(());
    }
    if CAPTURE.try_with(|_| ()).is_err() {
        automation::bind(session)?;
    }
    let reasoning = crate::config::thinking()? != "off";
    let dir = &session.transcript.dir;
    OUTPUT.with(|o| {
        let mut out = o.borrow_mut();
        out.reasoning = reasoning;
        out.result = json!({
            "session_path":dir,"model":model.config.model,"status":if resumed {"replied"} else {"done"},
            "stop_reason":"end_turn",
            "tool_summary":{"requested":0,"executed":0,"succeeded":0,"failed":0,"denied":0,
                            "invalid":0,"timeout":0,"unknown":0,"cancelled":0,"skipped":0},
            "native_file_changes":{"created":0,"modified":0,"moved":0,"deleted":0,"directories_created":0}
        });
    });
    usage(&session.info);
    emit(
        json!({"type":"session","version":env!("CARGO_PKG_VERSION"),"session_path":dir,"resumed":resumed,"model":model.config.model}),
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
    if !active() {
        return;
    }
    automation::counters(info);
    let total = json!({
        "model_calls":info.calls(),"tool_calls":info.tool_calls,"input_tokens":info.input_tokens,
        "cached_tokens":info.cached_tokens,"cache_write_tokens":info.cache_write_tokens,
        "output_tokens":info.output_tokens,"cost_usd":info.cost_usd
    });
    OUTPUT.with(|o| {
        let mut out = o.borrow_mut();
        if out.baseline.is_null() {
            out.baseline = total.clone();
        }
        let mut delta = json!({});
        if let Some(fields) = total.as_object() {
            for (k, v) in fields {
                delta[k] = if k == "cost_usd" {
                    json!(info.run_cost.usd())
                } else {
                    json!(
                        v.as_u64()
                            .zip(out.baseline[k].as_u64())
                            .map(|(n, b)| n.saturating_sub(b))
                    )
                };
            }
        }
        out.result["run_usage"] = delta;
        out.result["session_usage"] = total;
    });
}
pub fn answer(text: String) {
    OUTPUT.with(|o| {
        let mut out = o.borrow_mut();
        out.result["summary"] = text.into();
    });
}

pub fn requested(count: usize) {
    if count == 0 || crate::acp::active() {
        return;
    }
    let _ = OUTPUT.try_with(|o| {
        let mut o = o.borrow_mut();
        let summary = &mut o.result["tool_summary"];
        for key in ["requested", "skipped"] {
            summary[key] = json!(summary[key].as_u64().unwrap_or(0) + count as u64);
        }
    });
}

pub fn tool_start(call: &Value, model: &Model) -> Result<()> {
    if !active() {
        return Ok(());
    }
    let name = model.redact(call["name"].as_str().unwrap_or_default().to_owned());
    let id = model.redact(call["call_id"].as_str().unwrap_or_default().to_owned());
    let args = tool_args(call, &name, model.config.key.as_deref());
    emit(json!({"type":"tool_start","call_id":id,"name":name,"args":args}))?;
    OUTPUT.with(|o| {
        let mut o = o.borrow_mut();
        if !crate::acp::active() {
            let skipped = &mut o.result["tool_summary"]["skipped"];
            *skipped = json!(skipped.as_u64().unwrap_or(0).saturating_sub(1));
        }
        o.tool_started = Some(std::time::Instant::now());
        o.tool = Some(
            json!({"type":"tool_end","call_id":id,"name":name,"status":"invalid",
                           "executed":false,"exit_code":null,"timed_out":false}),
        );
    });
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
    OUTPUT.with(|o| o.borrow_mut().close_tool(output))
}
fn update_tool(f: impl FnOnce(&mut Value)) {
    let _ = OUTPUT.try_with(|o| {
        if let Some(t) = o.borrow_mut().tool.as_mut() {
            f(t)
        }
    });
}
pub fn read_results(outcomes: &[&str]) {
    if !outcomes.is_empty() && CAPTURE.try_with(|_| ()).is_ok() {
        update_tool(|t| t["read_results"] = json!(outcomes));
    }
}
pub fn tool_denied() {
    update_tool(|t| t["status"] = "denied".into());
}
pub fn tool_executing() {
    update_tool(|t| {
        t["executed"] = true.into();
        t["status"] = "unknown".into();
    });
}
pub fn tool_timeout() {
    update_tool(|t| {
        t["timed_out"] = true.into();
        t["status"] = "timeout".into();
    });
}
pub fn tool_completed(code: Option<i32>, change: Option<&str>) {
    update_tool(|t| {
        if let Some(code) = code
            && t["timed_out"] != true
        {
            t["exit_code"] = code.into();
            t["status"] = if code == 0 { "succeeded" } else { "failed" }.into();
            if code == 0
                && let Some(c) = change
            {
                t["change"] = c.into();
            }
        }
    });
}
pub fn tool_output(text: &str, replace: bool, clear: bool) -> io::Result<()> {
    OUTPUT.with(|o|{
        if let Some(t)=&o.borrow().tool {
            write(&json!({"type":"tool_output","call_id":t["call_id"],"delta":text,"replace_last":replace,"clear":clear}))?;
        }
        Ok(())
    })
}

// A proposed summary is provisional until the next request accepts it.
pub fn compaction_start(tokens: u64, reason: &str) -> io::Result<()> {
    if !active() {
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
    if !active() {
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
    if active() {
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
    shown: String,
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
            let delta = bash::redact_output(&safe);
            if name == "text" && !crate::acp::active() {
                self.shown.push_str(&delta);
            }
            write(&json!({"type":name,"delta":delta}))?;
        }
        Ok(())
    }
    fn flush(&mut self, name: &str) -> io::Result<()> {
        if !self.pending.is_empty() {
            self.shown.push_str(&self.pending);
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
        // Hidden reasoning still counts as model activity for the idle deadline.
        activity();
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
    pub fn complete_text(&self, reply: &str) -> io::Result<()> {
        match reply.strip_prefix(&self.text.shown) {
            Some("") => Ok(()),
            Some(rest) => emit(json!({"type":"text","delta":rest})),
            None => emit(json!({"type":"text","delta":reply,"replace":true})),
        }
    }
}
