//! Keep older steps out of Markdown layout until Ctrl+O. Never replay tools.
use super::*;
use crate::session::{Session, content_text};
use serde_json::Value;
use std::collections::HashMap;

pub(super) enum Step {
    User(String, Vec<String>),
    Reply(String),
    Tool(String, String, String),
    Receipt(String),
}
impl Step {
    pub(super) fn show(self, screen: &mut Screen, ui: Ui) {
        match self {
            Self::User(text, labels) => {
                for (i, s) in clean(&text).lines().enumerate() {
                    let lead = if i == 0 {
                        ui.paint(Accent, " › ")
                    } else {
                        ui.paint(Rule, " │ ")
                    };
                    screen.append(&format!("{lead}{}\n", ui.paint(Bold, s)));
                }
                for label in labels {
                    screen.append(&format!(" ◇ {}\n", single(&label)));
                }
            }
            Self::Reply(s) => screen.reply(s),
            Self::Tool(cmd, out, desc) => screen.tool(&cmd, &out, &desc),
            Self::Receipt(note) => screen.append(&format!(" ╰─ {}\n", single(&note))),
        }
    }
}
pub fn replay(session: &Session) -> Result<()> {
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
                    ));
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
                steps.push(Step::User(content_text(&item["content"]), labels));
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
            .position(|s| matches!(s, Step::User(..)))
            .unwrap_or(0);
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
