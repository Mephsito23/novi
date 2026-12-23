//! Keep older steps out of Markdown layout until Ctrl+O. Never replay tools.
use super::*;
use crate::session::{Session, content_text};
use serde_json::Value;
use std::collections::HashMap;

pub(super) enum Step {
    User(String, Vec<String>),
    Reply(String),
    Tool(String, String, String, Option<std::path::PathBuf>),
    Summary(String),
    Receipt(String),
    Notice(String),
}
impl Step {
    pub(super) fn show(self, screen: &mut Screen, ui: Ui) {
        match self {
            Self::User(text, labels) => {
                screen.append(&format!("{}\n", ui.user_text(&text)));
                for label in labels {
                    screen.append(&format!(" ◇ {}\n", single(&label)));
                }
            }
            Self::Summary(s) => show_summary(screen, ui, &s),
            Self::Reply(s) => screen.reply(s),
            Self::Tool(cmd, out, desc, file) => screen.tool(&cmd, &out, &desc, file),
            Self::Notice(note) => screen.append(&format!(" ◇ {}\n", single(&note))),
            Self::Receipt(note) => screen.append(&format!(
                "{}\n ╰─ {}\n\n",
                ui.paint(Rule, " │"),
                single(&note)
            )),
        }
    }
}
pub fn replay(session: &Session) -> Result<()> {
    let full = with(|v| v.thinking == "full").unwrap_or(false);
    let mut steps = Vec::new();
    let mut commands = HashMap::new();
    session.visit_history(|item| {
        let id = item["call_id"].as_str().unwrap_or_default();
        match item["type"].as_str() {
            Some("function_call") => {
                let args =
                    serde_json::from_str::<Value>(item["arguments"].as_str().unwrap_or_default())
                        .unwrap_or_default();
                commands.insert(id.to_owned(), args);
            }
            Some("function_call_output") => {
                if let Some(args) = commands.remove(id) {
                    steps.push(Step::Tool(
                        args["command"]
                            .as_str()
                            .unwrap_or("[invalid tool request]")
                            .into(),
                        item["output"].as_str().unwrap_or_default().into(),
                        args["description"].as_str().unwrap_or_default().into(),
                        item["output_file"]
                            .as_str()
                            .filter(|name| {
                                std::path::Path::new(name)
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    == Some(*name)
                            })
                            .map(|name| session.transcript.dir.join(name)),
                    ));
                }
            }
            Some(
                "view_image" | "context_edit" | "tool_result_repair" | "reasoning_strip"
                | "image_strip" | "compaction" | "compaction_failed",
            ) => {
                if let Some(note) = item["note"].as_str() {
                    steps.push(Step::Notice(note.into()));
                }
            }
            Some("summary") if full => {
                if let Some(note) = item["note"].as_str() {
                    steps.push(Step::Summary(note.into()));
                }
            }
            Some("receipt") => {
                if let Some(note) = item["note"].as_str() {
                    steps.push(Step::Receipt(note.into()));
                }
            }
            _ if item["role"] == "user" => {
                let labels = item["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["type"] == "input_image")
                    .filter_map(|p| {
                        p["label"]
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|| p["image_url"].as_str().map(crate::attachments::describe))
                    })
                    .collect();
                let text = content_text(&item["content"]);
                let text = match item["source"].as_str() {
                    Some("queue") => format!("Queued · {text}"),
                    Some("shell") => format!("Shared shell · {text}"),
                    _ => text,
                };
                steps.push(Step::User(text, labels));
            }
            _ if item["role"] == "assistant" => {
                steps.push(Step::Reply(content_text(&item["content"])))
            }
            _ => {}
        }
    })?;
    let mut cut = steps.len().saturating_sub(40);
    if cut > 0 {
        cut += steps[cut..]
            .iter()
            .take_while(|s| !matches!(s, Step::User(..)))
            .count();
    }
    with(|v| {
        let recent = steps.split_off(cut);
        if cut > 0 {
            v.screen.earlier = steps;
            v.screen
                .append(&format!(" … {cut} earlier steps · Ctrl+O shows them\n"));
        }
        for step in recent {
            step.show(&mut v.screen, v.ui);
        }
    });
    Ok(())
}
