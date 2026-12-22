use crate::{bash, config::Config, model::Model, session::Session, transcript::message};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

pub struct Agent {
    model: Model,
    pub session: Session,
    yes: bool,
    terminal: bool,
    max_turns: usize,
    start: Instant,
    seen: HashSet<String>,
}

impl Agent {
    pub fn new(
        mut session: Session,
        config: Config,
        yes: bool,
        terminal: bool,
        max_turns: usize,
    ) -> Result<Self> {
        session.check_cwd()?;
        session.recover()?;
        let transcript = &session.transcript;
        let seen = session.seen_calls()?;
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
            session,
            yes,
            terminal,
            max_turns,
            start: Instant::now(),
            seen,
        })
    }

    pub async fn submit(&mut self, task: &str) -> Result<String> {
        self.session.start(
            &self.model.redact(task.to_owned()),
            &self.model.config.model,
        )?;
        let mut empty = 0;
        for _ in 0..self.max_turns {
            self.session.info.turns += 1;
            let response = match self.model.call(self.session.transcript.items()).await {
                Ok(response) => response,
                Err(e) => {
                    let status = e.downcast_ref::<reqwest::Error>().and_then(|e| e.status());
                    if matches!(status.map(|s| s.as_u16()), Some(400 | 422))
                        && self.session.transcript.revert()?
                    {
                        eprintln!("novi: rejected transcript edit; restored previous context");
                        continue;
                    }
                    return Err(e);
                }
            };
            self.session.transcript.accepted();
            let status = self.account(&response.usage);
            self.session.save_info()?;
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
            let tools = !turn.calls.is_empty();
            if tools {
                self.session.checkpoint(&turn.items)?;
            }
            for index in turn.calls {
                let call = &turn.items[index];
                let output =
                    bash::invoke(call, &self.session.transcript.dir, self.yes, self.terminal)
                        .await?;
                turn.items.push(json!({
                    "type": "function_call_output",
                    "call_id": call["call_id"],
                    "output": self.model.redact(output)
                }));
                self.session.checkpoint(&turn.items)?;
            }
            if turn.incomplete {
                turn.items.push(message(
                    "developer",
                    "[harness] Response cut off. No tools ran. Continue.",
                ));
            }
            turn.items.push(message("developer", &status));
            self.session.append(turn.items)?;
            if tools {
                self.session.finish_tools()?;
            }
            eprintln!("{status}");
            if done {
                return Ok(turn.reply);
            }
        }
        bail!("max_turns={} reached", self.max_turns)
    }

    fn account(&mut self, usage: &Value) -> String {
        let info = &mut self.session.info;
        let context = usage["input_tokens"].as_u64().unwrap_or_default();
        info.input_tokens += context;
        info.cached_tokens += usage["input_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or_default();
        info.output_tokens += usage["output_tokens"].as_u64().unwrap_or_default();
        info.cost_usd = info
            .cost_usd
            .zip(usage["cost_usd"].as_f64())
            .map(|(a, b)| a + b);
        let cost = info
            .cost_usd
            .map(|c| format!(" | ${c:.4}"))
            .unwrap_or_default();
        let window = self
            .model
            .config
            .context_window
            .map(|n| format!(" / {n}"))
            .unwrap_or_default();
        format!(
            "[harness] turn {} | context {context}{window} tokens | total in {} (cached {}) out {}{cost} | {:.1} min elapsed",
            info.turns,
            info.input_tokens,
            info.cached_tokens,
            info.output_tokens,
            self.start.elapsed().as_secs_f64() / 60.
        )
    }
}
