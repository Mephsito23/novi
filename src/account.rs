//! Only an explicit terminal command may write to the user's keychain. Never
//! accept a secret in the prompt, shell command line or project config.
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
    let key = match arg {
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        _ => anyhow::bail!("choose openai or anthropic; do not type secrets here"),
    };
    ensure!(crate::tui::active(), "requires an interactive TUI");
    let action = if login {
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
            let value = std::env::var(key)?;
            ensure!(!value.trim().is_empty(), "empty credential");
            passwords::set_generic_password(SERVICE, arg, value.as_bytes())?;
        } else {
            passwords::delete_generic_password(SERVICE, arg)?;
        }
        crate::tui::line!(
            "Keychain updated · set keychain: true for direct connections · use /new to reload"
        );
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    anyhow::bail!("keychain requires macOS")
}
