//! Restore the conversation through the live display paths without executing tools.
use super::*;
use crate::session::{Session, content_text};
use std::collections::HashMap;

enum Step {
    User(String, Vec<String>),
    Shell(String),
    Reply(String),
    Tool(ToolDisplay, String, Option<std::path::PathBuf>),
    Summary(String),
    Receipt(String),
    Notice(String),
}
impl Step {
    fn show(self, screen: &mut Screen, ui: Ui) {
        match self {
            Self::User(text, labels) => {
                screen.prompt(ui.user_text(&text), true);
                for label in labels {
                    screen.append(&format!(" ◇ {}\n", single(&label)));
                }
            }
            Self::Shell(text) => {
                let (command, output) = tools::shared_shell(&text);
                let (body, time) = tools::split_exit(output);
                screen.prompt(ui.user_text(&format!("Shared shell · {command}")), true);
                screen.shell_result(body, time, false);
            }
            Self::Summary(s) => show_summary(screen, ui, &s),
            Self::Reply(s) => screen.reply(s),
            Self::Tool(display, out, file) => screen.tool(display, &out, file),
            Self::Notice(note) => screen.append(&format!(" ◇ {}\n", single(&note))),
            Self::Receipt(note) => screen.append(&ui.tui_receipt(&note)),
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
                commands.insert(id.to_owned(), ToolDisplay::new(item, None));
            }
            Some("function_call_output") => {
                if let Some(display) = commands.remove(id) {
                    steps.push(Step::Tool(
                        display,
                        item["output"].as_str().unwrap_or_default().into(),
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
                    Some("shell") => {
                        steps.push(Step::Shell(text));
                        return;
                    }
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
    with(|v| {
        for step in steps {
            step.show(&mut v.screen, v.ui);
        }
    });
    Ok(())
}
