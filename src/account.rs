//! Only an explicit terminal command may write to the user's keychain. Never
//! accept a secret in the prompt, shell command line or project config.
pub mod chatgpt;
pub mod services;
use anyhow::{Result, ensure};
const SERVICE: &str = "novi.api-key";
fn entry(account: &str) -> Result<keyring::Entry> {
    ensure!(
        cfg!(any(
            target_os = "macos",
            windows,
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd"
        )),
        "system credential store unavailable"
    );
    Ok(keyring::Entry::new(SERVICE, account)?)
}
pub fn load(account: &str) -> Result<String> {
    Ok(String::from_utf8(entry(account)?.get_secret()?)?)
}
pub(super) fn remove_key(id: &str) -> Result<()> {
    match entry(id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[derive(Default, clap::Args)]
pub struct Login {
    /// chatgpt, openai, anthropic, gateway or a preset name
    service: Option<String>,
    /// Local connection or ChatGPT profile name
    profile: Option<String>,
    /// Credential variable name, never its value
    #[arg(long)]
    key_env: Option<String>,
    /// ChatGPT loopback callback port
    #[arg(long)]
    port: Option<u16>,
    /// Show the ChatGPT URL without opening it
    #[arg(long)]
    no_browser: bool,
    /// Also copy the temporary login URL to the clipboard
    #[arg(long)]
    copy_link: bool,
    /// Create a separate ChatGPT registration
    #[arg(long)]
    new_account: bool,
}
impl Login {
    pub async fn logout(
        service: Option<String>,
        profile: Option<String>,
        key_env: Option<String>,
        terminal: bool,
    ) -> Result<()> {
        Self {
            service,
            profile,
            key_env,
            ..Self::default()
        }
        .run(false, terminal)
        .await
    }
    pub async fn run(self, login: bool, terminal: bool) -> Result<()> {
        use crate::style::Ui;
        ensure!(terminal, "account changes require an interactive terminal");
        let ui = Ui::new(crate::config::appearance()?.0);
        ensure!(ui.live, "account changes require a full-screen terminal");
        let name = self
            .service
            .as_deref()
            .unwrap_or(if self.key_env.is_some() {
                "gateway"
            } else {
                "chatgpt"
            });
        ensure!(
            !name.chars().any(char::is_whitespace),
            "invalid service name"
        );
        let arg = match &self.profile {
            Some(profile) => {
                services::validate_alias(profile)?;
                format!("{name} {profile}")
            }
            None => name.to_string(),
        };
        crate::tui::run(ui, "Account", dispatch(&arg, login, &self)).await
    }
}

pub async fn change(arg: &str, login: bool) -> Result<()> {
    dispatch(arg, login, &Default::default()).await
}

async fn forget_variable(name: &str) -> Result<()> {
    use crate::{config, tui};
    config::validate_key_env(name)?;
    let mut keys = std::collections::BTreeMap::new();
    for c in config::connections()?
        .into_values()
        .chain(config::connection()?)
    {
        if !c.keychain || c.name == "chatgpt" {
            continue;
        }
        let (spec, base) = c.resolve()?;
        if spec.key_env() == name {
            keys.insert(c.credential_id()?, format!("{} · {base}", c.label()));
        }
    }
    if let Some(id) = match name {
        "OPENAI_API_KEY" => Some("openai"),
        "ANTHROPIC_API_KEY" => Some("anthropic"),
        _ => None,
    } {
        keys.entry(id.into())
            .or_insert_with(|| format!("{id} · direct API"));
    }
    ensure!(
        !keys.is_empty(),
        "no saved API credential configured for {name}"
    );
    let id = if keys.len() == 1 {
        keys.keys().next().cloned()
    } else {
        tui::fixed_pick(
            "Remove which credential?",
            name,
            keys.iter()
                .map(|(id, label)| (id.clone(), label.clone()))
                .collect(),
            "",
        )
        .await?
    }
    .ok_or_else(|| anyhow::anyhow!("cancelled"))?;
    let label = keys
        .get(&id)
        .ok_or_else(|| anyhow::anyhow!("unknown credential"))?;
    ensure!(tui::confirm(format!("Delete saved {name} for {label} from the system credential store? Connection settings and environment stay unchanged. [y/N]")).await?,"cancelled");
    remove_key(&id)?;
    tui::line!("  Saved {name} removed · environment unchanged");
    Ok(())
}

async fn dispatch(arg: &str, login: bool, options: &Login) -> Result<()> {
    use crate::{config, tui};
    use anyhow::Context;
    ensure!(tui::active(), "requires an interactive TUI");
    if !login && let Some(name) = options.key_env.as_deref() {
        return forget_variable(name).await;
    }
    let chosen;
    let arg = if arg.is_empty() {
        let mut rows = vec![
            ("chatgpt".into(), "ChatGPT plan · browser login".into()),
            ("copilot".into(), "GitHub Copilot · device login".into()),
            ("openai".into(), "OpenAI API key".into()),
            ("anthropic".into(), "Anthropic API key".into()),
        ];
        let (current, profiles) = config::profiles()?;
        for name in profiles {
            let detail = if current.as_ref() == Some(&name) {
                "active profile"
            } else {
                "saved profile"
            };
            rows.push((format!("chatgpt {name}"), detail.into()));
        }
        let active = config::connection()?;
        if login {
            rows.push((
                "other".into(),
                "OpenRouter, Gemini, DeepSeek, Vertex AI, Azure…".into(),
            ));
            rows.push((
                "gateway".into(),
                "Set up a named endpoint or local server".into(),
            ));
            if active.is_some() {
                rows.push((
                    "base".into(),
                    "Use base settings · keep saved connections".into(),
                ));
            }
        } else if let Some(c) = active
            && c.name != "chatgpt"
        {
            rows.insert(0, (c.account(), format!("active · {}", c.label())));
        }
        for (id, c) in config::connections()? {
            if c.name != "chatgpt" {
                rows.push((id, format!("saved · {} · {}", c.label(), c.model)));
            }
        }
        chosen = tui::fixed_pick(
            if login { "Sign in" } else { "Sign out" },
            "Never enter a key in the conversation",
            rows,
            "",
        )
        .await?
        .context("cancelled")?;
        &chosen
    } else {
        arg
    };
    let (name, alias) = arg
        .split_once(' ')
        .map_or((arg, ""), |(n, a)| (n, a.trim()));
    if !alias.is_empty() {
        services::validate_alias(alias)?;
    }
    if let Some(key) = &options.key_env {
        config::validate_key_env(key)?;
        ensure!(
            login && !matches!(name, "chatgpt" | "base" | "copilot"),
            "--key-env needs an API connection"
        );
    }
    ensure!(
        login && name == "chatgpt"
            || !(options.no_browser
                || options.new_account
                || options.copy_link
                || options.port.is_some()),
        "browser options are for ChatGPT login only"
    );
    if name == "chatgpt" {
        return chatgpt::change(login, (!alias.is_empty()).then_some(alias), options).await;
    }
    if name == "copilot" && alias.is_empty() {
        return crate::model::copilot::account(login).await;
    }
    if login && name == "base" && alias.is_empty() {
        ensure!(
            tui::confirm(
                "Use base settings for new sessions and keep saved connections? [y/N]".into()
            )
            .await?,
            "cancelled"
        );
        config::switch_service(None, None, &[])?;
        tui::line!("  Base settings selected");
        return Ok(());
    }
    let found = if name.starts_with("service/") || name.starts_with("profile/") {
        Some(config::find_connection(name)?.context("unknown connection")?)
    } else if !alias.is_empty() {
        config::find_connection(&format!("profile/{name}/{alias}"))?
    } else {
        let active = config::connection()?.filter(|c| c.name == name && c.alias.is_empty());
        if active.is_some() {
            active
        } else {
            config::find_connection(&format!("service/{name}/"))?
        }
    };
    if let Some(c) = found
        && options.key_env.is_none()
    {
        ensure!(c.name != "chatgpt", "use chatgpt PROFILE");
        return if login {
            services::select(c).await
        } else {
            services::disconnect(c).await
        };
    }
    if !login {
        ensure!(
            matches!(name, "openai" | "anthropic") && alias.is_empty(),
            "unknown connection · /logout lists saved connections"
        );
        ensure!(
            tui::confirm(format!(
                "Delete the saved {name} API key from the system credential store? [y/N]"
            ))
            .await?,
            "cancelled"
        );
        remove_key(name)?;
        tui::line!("  Local credential removed · environment unchanged");
        return Ok(());
    }
    services::change(name, alias, options.key_env.as_deref()).await
}
