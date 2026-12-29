//! Optional isolated SDK worker. Only the Rust task loop can execute tools.
use super::*;
use std::{env, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

pub(super) async fn invoke(
    key: Option<&str>,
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
        crate::bash::ProcessGroup::spawn(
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
                .envs(key.map(|k| ("COPILOT_GITHUB_TOKEN", k)))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true),
        )?;
    let login = request["operation"] == "login";
    timeout(
        if login {
            Duration::from_secs(600)
        } else {
            TIMEOUT
        },
        async {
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
                if login && let Some(code) = msg["login"]["code"].as_str() {
                    ensure!(
                        code.len() <= 32
                            && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
                        "invalid device code"
                    );
                    crate::tui::login_hint(format!(
                        "Visit https://github.com/login/device · code {code}"
                    ));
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
        },
    )
    .await
    .context("Copilot SDK timeout")?
}
fn sdk_tools(body: &Value) -> &[Value] {
    body["tools"].as_array().map_or(&[], Vec::as_slice)
}
#[test]
fn sdk_empty_policy_sends_an_iterable_array() {
    for body in [json!({}), json!({"tools":[]})] {
        assert_eq!(json!(sdk_tools(&body)), json!([]));
    }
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
        let tools = sdk_tools(&body);
        let request = json!({"operation":"call","model":body["model"],"tools":tools,"prompt":body["instructions"],"items":messages,"effort":body["reasoning"]["effort"]});
        self.trace(&request);
        let result = invoke(self.config.key.as_deref(), request, on_text).await?;
        decode_result(result)
    }
}
fn decode_result(result: Value) -> Result<Response> {
    ensure!(
        matches!(result["status"].as_str(), Some("completed" | "incomplete")),
        "Copilot did not complete"
    );
    let msg = &result["output"];
    let finish = if !result["refusal"].is_null() {
        "content_filter"
    } else if result["status"] == "incomplete" {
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

#[test]
fn sdk_content_filter_is_a_refusal() {
    let response=decode_result(json!({"output":{},"usage":{"cost_usd":0.01},"status":"completed","refusal":{"type":"content_filter"}})).unwrap();
    assert_eq!(response.usage["cost_usd"], 0.01);
    assert!(
        response
            .digest(&mut HashSet::new())
            .is_err_and(|err| err.is::<Refusal>())
    );
}

pub async fn account(login: bool) -> Result<()> {
    use crate::tui;
    let directory = crate::session::directory(crate::session::home()?.join("copilot-sdk"))?;
    let question = if login {
        format!(
            "Start GitHub device login and allow the Copilot SDK to store credentials in plaintext under {directory:?}? [y/N]"
        )
    } else {
        format!("Sign out of GitHub Copilot in {directory:?}? [y/N]")
    };
    ensure!(tui::confirm(question).await?, "cancelled");
    tui::work(true, async {
        tui::phase("GitHub Copilot");
        let body = if login {
            json!({"operation":"login","allow_plaintext":true})
        } else {
            json!({"operation":"logout"})
        };
        let reply = invoke(None, body, |_| Ok(())).await?;
        ensure!(
            reply["authenticated"] == login,
            "Copilot account change was not confirmed"
        );
        crate::config::save_preference("copilot_login", login.into())?;
        tui::line!("  Copilot account updated · use provider copilot and /new");
        Ok(())
    })
    .await
}
