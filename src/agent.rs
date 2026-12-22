use crate::{
    bash,
    config::Config,
    model::Model,
    transcript::{Transcript, message},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

pub struct Agent {
    model: Model,
    transcript: Transcript,
    yes: bool,
    terminal: bool,
    max_turns: usize,
    turn: usize,
    start: Instant,
    input: u64,
    cached: u64,
    output: u64,
    cost: Option<f64>,
    seen: HashSet<String>,
}

impl Agent {
    pub fn new(yes: bool, terminal: bool, max_turns: usize) -> Result<Self> {
        let config = Config::load()?;
        let transcript = Transcript::new()?;
        let model = Model::new(
            config,
            transcript
                .path()
                .to_str()
                .context("session path isn't UTF-8")?,
        )?;
        eprintln!(
            "model: {} | session: {}",
            model.config.model,
            transcript.path().display()
        );
        Ok(Self {
            model,
            transcript,
            yes,
            terminal,
            max_turns,
            turn: 0,
            start: Instant::now(),
            input: 0,
            cached: 0,
            output: 0,
            cost: Some(0.),
            seen: HashSet::new(),
        })
    }

    pub async fn submit(&mut self, task: &str) -> Result<String> {
        self.transcript
            .append(vec![message("user", &self.model.redact(task.to_owned()))])?;
        let mut empty = 0;
        for _ in 0..self.max_turns {
            self.turn += 1;
            let response = match self.model.call(self.transcript.items()).await {
                Ok(response) => response,
                Err(e) => {
                    let status = e.downcast_ref::<reqwest::Error>().and_then(|e| e.status());
                    if matches!(status.map(|s| s.as_u16()), Some(400 | 422))
                        && self.transcript.revert()?
                    {
                        eprintln!("novi: rejected transcript edit; restored previous context");
                        continue;
                    }
                    return Err(e);
                }
            };
            self.transcript.accepted();
            let status = self.account(&response.usage);
            let mut turn = response.digest(&mut self.seen)?;
            let done = turn.calls.is_empty() && !turn.incomplete;
            if done && turn.reply.trim().is_empty() {
                empty += 1;
                ensure!(empty < 3, "model returned 3 empty responses");
                continue;
            }
            empty = 0;
            if !done && !turn.reply.is_empty() {
                eprintln!("{}", turn.reply);
            }
            for index in turn.calls {
                let call = &turn.items[index];
                let output =
                    bash::invoke(call, &self.transcript.dir, self.yes, self.terminal).await?;
                turn.items.push(json!({
                    "type": "function_call_output",
                    "call_id": call["call_id"],
                    "output": self.model.redact(output)
                }));
            }
            if turn.incomplete {
                turn.items.push(message(
                    "developer",
                    "[harness] Response cut off. No tools ran. Continue.",
                ));
            }
            turn.items.push(message("developer", &status));
            self.transcript.append(turn.items)?;
            eprintln!("{status}");
            if done {
                return Ok(turn.reply);
            }
        }
        bail!("max_turns={} reached", self.max_turns)
    }

    fn account(&mut self, usage: &Value) -> String {
        let context = usage["input_tokens"].as_u64().unwrap_or_default();
        self.input += context;
        self.cached += usage["input_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or_default();
        self.output += usage["output_tokens"].as_u64().unwrap_or_default();
        self.cost = self
            .cost
            .zip(usage["cost_usd"].as_f64())
            .map(|(a, b)| a + b);
        let cost = self.cost.map(|c| format!(" | ${c:.4}")).unwrap_or_default();
        let window = self
            .model
            .config
            .context_window
            .map(|n| format!(" / {n}"))
            .unwrap_or_default();
        format!(
            "[harness] turn {} | context {context}{window} tokens | total in {} (cached {}) out {}{cost} | {:.1} min elapsed",
            self.turn,
            self.input,
            self.cached,
            self.output,
            self.start.elapsed().as_secs_f64() / 60.
        )
    }
}
