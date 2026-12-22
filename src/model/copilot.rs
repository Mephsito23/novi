//! Optional isolated SDK worker. Only the Rust task loop can execute tools.
use super::*;
use std::{env, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

pub(super) async fn invoke(
    cfg: &Config,
    request: Value,
    mut on_text: impl FnMut(&str) -> Result<()>,
) -> Result<Value> {
    let python=env::var_os("NOVI_COPILOT_PYTHON").context("set NOVI_COPILOT_PYTHON to an absolute path to Python 3.11+ with microsoft-copilot-sdk==2.0.6")?;
    ensure!(
        std::path::Path::new(&python).is_absolute(),
        "expected an absolute Python path"
    );
    let cwd = tempfile::tempdir()?;
    let mut group =
        crate::bash::ProcessGroup(
            Command::new(python)
                .args([
                    "-I",
                    "-c",
                    include_str!("../../integrations/copilot/bridge.py"),
                ])
                .current_dir(cwd.path())
                .env_clear()
                .envs(env::vars_os().filter(|(k, _)| {
                    matches!(k.to_str(), Some("HOME" | "PATH" | "LANG" | "TMPDIR"))
                }))
                .env(
                    "COPILOT_GITHUB_TOKEN",
                    cfg.key.as_deref().context("set COPILOT_GITHUB_TOKEN")?,
                )
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .process_group(0)
                .spawn()?,
        );
    timeout(TIMEOUT, async {
        let mut stdin = group.0.stdin.take().context("SDK stdin")?;
        stdin.write_all(format!("{request}\n").as_bytes()).await?;
        drop(stdin);
        let mut lines = BufReader::new(
            group
                .0
                .stdout
                .take()
                .context("SDK stdout")?
                .take(16_000_000),
        )
        .lines();
        let mut result = None;
        while let Some(line) = lines.next_line().await? {
            let msg: Value = serde_json::from_str(&line)?;
            ensure!(
                msg["error"].is_null(),
                "Copilot SDK failed: check installation, authentication, network and policy"
            );
            if msg["event"] == "response.output_text.delta"
                && let Some(s) = msg["data"]["delta"].as_str()
            {
                on_text(s)?;
            }
            if msg["result"].is_object() {
                ensure!(result.is_none(), "duplicate SDK result");
                result = Some(msg["result"].clone());
            }
        }
        ensure!(
            group.0.wait().await?.success(),
            "Copilot SDK process failed"
        );
        result.context("incomplete Copilot SDK response")
    })
    .await
    .context("Copilot SDK timeout")?
}
impl Model {
    pub(super) async fn copilot(
        &self,
        body: Value,
        on_text: impl FnMut(&str) -> Result<()>,
    ) -> Result<Response> {
        let mut chat = protocol::request(&body, Provider::Chat)?;
        let messages = chat["messages"]
            .as_array_mut()
            .context("missing SDK messages")?;
        messages.remove(0);
        for msg in &mut *messages {
            if msg["role"] == "system" {
                msg["role"] = json!("user");
            }
        }
        let request = json!({"operation":"call","model":body["model"],"tools":body["tools"],"prompt":body["instructions"],"items":messages,"effort":body["reasoning"]["effort"]});
        self.trace(&request);
        let result = invoke(&self.config, request, on_text).await?;
        ensure!(
            result["refusal"].is_null()
                && matches!(result["status"].as_str(), Some("completed" | "incomplete")),
            "Copilot refused or did not complete"
        );
        let msg = &result["output"];
        let finish = if result["status"] == "incomplete" {
            "length"
        } else if msg["tool_calls"].is_array() {
            "tool_calls"
        } else {
            "stop"
        };
        let mut response = protocol::Parts::decode(
            Provider::Chat,
            &json!({"choices":[{"finish_reason":finish,"message":msg}]}),
        )?;
        response.usage = result["usage"].clone();
        Ok(response)
    }
}
