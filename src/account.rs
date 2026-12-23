//! Only an explicit terminal command may write to the user's keychain. Never
//! accept a secret in the prompt, shell command line or project config.
pub mod chatgpt;
use anyhow::{Result, ensure};
#[cfg(target_os = "macos")]
use security_framework::passwords;
#[cfg(target_os = "macos")]
const SERVICE: &str = "novi.api-key";

pub fn load(account: &str) -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        Ok(String::from_utf8(passwords::get_generic_password(
            SERVICE, account,
        )?)?)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = account;
        anyhow::bail!("keychain requires macOS")
    }
}
pub async fn change(arg: &str, login: bool) -> Result<()> {
    use crate::tui;
    ensure!(tui::active(), "requires an interactive TUI");
    #[cfg(not(target_os = "macos"))]
    if !matches!(arg, "" | "gateway" | "copilot") {
        anyhow::bail!("use an environment API key or /login copilot on this platform");
    }
    let choice;
    let arg = if arg.is_empty() {
        let mut rows = vec![
            ("chatgpt".into(), "ChatGPT plan · browser login".into()),
            ("copilot".into(), "GitHub Copilot · device login".into()),
            ("openai".into(), "OpenAI API key".into()),
            ("anthropic".into(), "Anthropic API key".into()),
        ];
        #[cfg(not(target_os = "macos"))]
        rows.retain(|(name, _)| name == "copilot");
        if login {
            rows.extend([("gateway".into(), "Local endpoint or API gateway".into())]);
        }
        choice = tui::pick(
            if login { "Sign in" } else { "Sign out" },
            "Never enter a key in the conversation",
            rows,
            "",
        )
        .await?;
        let Some(name) = choice.as_deref() else {
            return Ok(());
        };
        name
    } else {
        arg
    };
    let key = match arg {
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        "gateway" if login => {
            tui::line!(
                "  Set gateway.api_base and gateway.api_key_env in ~/.novi/config.json · use /new to reload"
            );
            return Ok(());
        }
        "chatgpt" => return chatgpt::change(login).await,
        "copilot" => return crate::model::copilot::account(login).await,
        _ => {
            anyhow::bail!("choose chatgpt, copilot, openai or anthropic; do not type secrets here")
        }
    };

    let from_env = std::env::var_os(key).is_some();
    let action = if login && !from_env {
        format!("Enter and save or replace {arg} API key")
    } else if login {
        format!("Save or replace {arg} API key from ${key}")
    } else {
        format!("Delete the saved {arg} API key")
    };
    ensure!(
        crate::tui::confirm(format!("{action} in macOS Keychain? [y/N]")).await?,
        "cancelled"
    );
    #[cfg(target_os = "macos")]
    {
        if login {
            let value = if from_env {
                std::env::var(key)?
            } else {
                let Some(value) = tui::secret(&format!("{arg} API key · macOS Keychain")).await?
                else {
                    return Ok(());
                };
                value
            };
            ensure!(!value.trim().is_empty(), "empty credential");
            passwords::set_generic_password(SERVICE, arg, value.as_bytes())?;
            crate::config::save_preference("keychain", true.into())?;
        } else {
            passwords::delete_generic_password(SERVICE, arg)?;
        }
        crate::tui::line!("Keychain updated · direct connections only · use /new to reload");
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    anyhow::bail!("keychain requires macOS")
}
