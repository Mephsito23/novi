use crate::config::Config;
use anyhow::{Context, Result, bail, ensure};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};

pub struct Model {
    client: Client,
    pub config: Config,
    instructions: String,
}

#[derive(Deserialize)]
pub struct Response {
    status: String,
    output: Vec<Value>,
    #[serde(default)]
    pub usage: Value,
}

impl Model {
    pub fn new(config: Config, transcript: &str) -> Result<Self> {
        let instructions = include_str!("prompt.md")
            .replace("{image_part}", "an input_image part")
            .replace("{transcript_path}", transcript);
        let client = Client::builder()
            .user_agent(concat!("novi/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(300))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self {
            client,
            config,
            instructions,
        })
    }

    pub fn redact(&self, text: String) -> String {
        match &self.config.key {
            Some(key) => text.replace(key, "[redacted]"),
            None => text,
        }
    }

    pub async fn call(&self, items: &[Value]) -> Result<Response> {
        let mut body = json!({
            "model": self.config.model, "instructions": self.instructions, "input": items,
            "store": false, "stream": false, "include": ["reasoning.encrypted_content"],
            "parallel_tool_calls": true, "tools": [crate::bash::spec()]
        });
        if let Some(effort) = &self.config.reasoning_effort {
            body["reasoning"] = json!({"effort": effort});
        }
        // Keep provider IDs on disk. With store=false, replay the content and
        // the tool pairing key (call_id) without provider-side item references.
        if let Some(input) = body["input"].as_array_mut() {
            for item in input {
                if matches!(
                    item["type"].as_str(),
                    Some("message" | "function_call" | "reasoning")
                ) && let Some(fields) = item.as_object_mut()
                {
                    fields.remove("id");
                    fields.remove("status");
                }
            }
        }
        let mut request = self.client.post(self.config.endpoint.clone()).json(&body);
        if let Some(key) = &self.config.key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await?;
        if let Err(error) = response.error_for_status_ref() {
            let status = response.status();
            let body = response.json::<Value>().await.unwrap_or_default();
            let message = body["error"]["message"]
                .as_str()
                .unwrap_or("request rejected");
            return Err(anyhow::Error::new(error.without_url()).context(format!(
                "HTTP {status}: {}",
                self.redact(message.chars().take(512).collect())
            )));
        }
        let response = response.json::<Response>().await?;
        ensure!(
            matches!(response.status.as_str(), "completed" | "incomplete"),
            "model response did not complete"
        );
        Ok(response)
    }
}

// Indices point into items so the tool arguments are retained exactly once.
pub struct Turn {
    pub items: Vec<Value>,
    pub calls: Vec<usize>,
    pub reply: String,
    pub incomplete: bool,
}

impl Response {
    pub fn digest(self, seen: &mut HashSet<String>) -> Result<Turn> {
        let incomplete = self.status == "incomplete"
            || self.output.iter().any(|item| {
                item.get("status")
                    .is_some_and(|status| status != "completed")
            });
        let mut reply = String::new();
        let mut items = vec![];
        let mut calls = vec![];
        for item in self.output {
            match item["type"].as_str() {
                Some("message") => {
                    for part in item["content"]
                        .as_array()
                        .context("missing message content")?
                    {
                        if let Some(reason) = part["refusal"].as_str() {
                            bail!("model refused: {reason}");
                        }
                        if let Some(text) = part["text"].as_str() {
                            reply.push_str(text);
                        }
                    }
                }
                Some("function_call") => {
                    if incomplete {
                        continue;
                    }
                    let id = item["call_id"].as_str().context("missing call_id")?;
                    ensure!(
                        !id.is_empty() && seen.insert(id.to_owned()),
                        "missing or duplicate call_id; stopped before executing tools"
                    );
                    calls.push(items.len());
                }
                Some("reasoning") if item["encrypted_content"].is_string() => {}
                _ => continue,
            }
            items.push(item);
        }
        Ok(Turn {
            items,
            calls,
            reply,
            incomplete,
        })
    }
}
