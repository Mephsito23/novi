use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde::Deserialize;
use std::{env, num::NonZeroU64, path::PathBuf};

const OPENAI: &str = "https://api.openai.com/v1";
const OPENAI_KEY: &str = "OPENAI_API_KEY";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    provider: Option<String>,
    notify: Option<String>,
    show_thinking: Option<String>,
    #[serde(default)]
    keychain: bool,
    #[serde(default)]
    trace_requests: bool,
    #[serde(default)]
    mid_turn_steering: bool,
    #[serde(default)]
    mcp_servers: crate::extensions::Servers,
    #[serde(default)]
    hooks: crate::extensions::Hooks,
    #[serde(alias = "footer_command")]
    status_line: Option<crate::extensions::Script>,
    #[serde(default)]
    trusted_projects: Vec<PathBuf>,
    #[serde(default)]
    theme: crate::style::Theme,
    #[serde(default)]
    context_bar: crate::ui::ContextBar,
    model: Option<String>,
    stream: Option<bool>,
    compaction: Option<serde_json::Map<String, serde_json::Value>>,
    gateway: Option<Gateway>,
    reasoning_effort: Option<String>,
    context_window: Option<NonZeroU64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Gateway {
    api_base: String,
    api_key_env: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Responses,
    Chat,
    Anthropic,
    Copilot,
}
impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Responses => "openai-responses",
            Self::Chat => "openai-chat",
            Self::Copilot => "copilot",
            Self::Anthropic => "anthropic",
        }
    }
}
pub struct Config {
    pub provider: Provider,
    pub trace_requests: bool,
    pub steering: bool,
    pub metadata: crate::model::catalog::Metadata,
    pub hooks: crate::extensions::Hooks,
    pub endpoint: Url,
    pub key: Option<String>,
    pub model: String,
    pub stream: bool,
    pub compaction: crate::compaction::Settings,
    pub reasoning_effort: Option<String>,
    pub context_window: Option<u64>,
    pub context_bar: crate::ui::ContextBar,
}

fn variable(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(_) => anyhow::bail!("{name} must be UTF-8"),
    }
}

fn settings() -> Result<(PathBuf, Settings)> {
    let path = crate::session::home()?.join("config.json");
    let settings = match crate::session::read(&path)? {
        Some(bytes) => serde_json::from_slice::<Settings>(&bytes)
            .with_context(|| format!("invalid {}", path.display()))?,
        None => Settings::default(),
    };
    Ok((path, settings))
}

// The welcome is available before login. Sending still validates the full config.
pub fn appearance() -> Result<(crate::style::Theme, String)> {
    let (_, cfg) = settings()?;
    let name = model_name(cfg.model)?;
    Ok((
        cfg.theme,
        model_label(&name, cfg.reasoning_effort.as_deref()),
    ))
}

fn model_name(setting: Option<String>) -> Result<String> {
    Ok(variable("NOVI_MODEL")?
        .or(setting)
        .unwrap_or_else(|| "gpt-6-astra".into()))
}

pub fn model_label(model: &str, effort: Option<&str>) -> String {
    match effort {
        Some(effort) => format!("{model} · {effort}"),
        None => model.to_owned(),
    }
}

impl Config {
    pub fn select(&mut self, model: &str) -> Result<()> {
        ensure!(
            !model.trim().is_empty() && !model.chars().any(char::is_whitespace),
            "invalid model name"
        );
        let settings = settings()?.1;
        let metadata = crate::model::catalog::lookup(&self.endpoint, model);
        let window = if model == self.model {
            self.context_window
        } else if settings.model.as_deref() == Some(model) {
            settings.context_window.map(NonZeroU64::get)
        } else {
            None
        }
        .or(metadata.window);
        self.compaction = crate::compaction::Settings::resolve(
            settings.compaction.unwrap_or_default(),
            self.provider.name(),
            model,
            window,
        )?;
        self.metadata = metadata;
        self.context_window = window;
        self.model = model.into();
        Ok(())
    }
    pub fn load() -> Result<Self> {
        let (path, settings) = settings()?;
        let (provider, suffix) = match settings.provider.as_deref() {
            None | Some("openai-responses") => (Provider::Responses, "responses"),
            Some("copilot") => (Provider::Copilot, "sdk"),
            Some("openai-chat") => (Provider::Chat, "chat/completions"),
            Some("anthropic" | "anthropic-messages") => (Provider::Anthropic, "messages"),
            _ => anyhow::bail!("expected openai-responses, openai-chat, anthropic or copilot"),
        };
        let model = model_name(settings.model)?;
        ensure!(!model.trim().is_empty(), "empty model name");
        if let Some(effort) = &settings.reasoning_effort {
            ensure!(!effort.trim().is_empty(), "empty reasoning_effort");
        }
        // An endpoint override must never carry the configured gateway's credential to another host.
        let direct = provider != Provider::Copilot
            && settings.gateway.is_none()
            && env::var_os(if provider == Provider::Anthropic {
                "ANTHROPIC_BASE_URL"
            } else {
                "OPENAI_BASE_URL"
            })
            .is_none();
        let (base, key_env) = match (
            variable(if provider == Provider::Anthropic {
                "ANTHROPIC_BASE_URL"
            } else {
                "OPENAI_BASE_URL"
            })?,
            settings.gateway,
        ) {
            (_, _) if provider == Provider::Copilot => {
                ("https://github.com".into(), "COPILOT_GITHUB_TOKEN".into())
            }
            (Some(base), _) => (
                base,
                if provider == Provider::Anthropic {
                    "ANTHROPIC_API_KEY"
                } else {
                    OPENAI_KEY
                }
                .to_owned(),
            ),
            (None, Some(gw)) => (gw.api_base, gw.api_key_env),
            (None, None) if provider == Provider::Anthropic => (
                "https://api.anthropic.com/v1".into(),
                "ANTHROPIC_API_KEY".into(),
            ),
            (None, None) => (OPENAI.to_owned(), OPENAI_KEY.to_owned()),
        };
        ensure!(
            !key_env.is_empty()
                && !key_env.starts_with(|c: char| c.is_ascii_digit())
                && key_env
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
            "api_key_env must name an environment variable"
        );
        let endpoint = Url::parse(&format!("{}/{suffix}", base.trim_end_matches('/')))
            .context("invalid API base URL")?;
        ensure!(
            endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "API base URL must not contain credentials, query parameters or a fragment"
        );
        let local = matches!(
            endpoint.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]")
        );
        ensure!(
            endpoint.scheme() == "https" || (local && endpoint.scheme() == "http"),
            "API base URL requires HTTPS except on localhost"
        );
        let mut key = variable(&key_env)?;
        if direct && settings.keychain && key.is_none() {
            key = Some(crate::account::load(if provider == Provider::Anthropic {
                "anthropic"
            } else {
                "openai"
            })?);
        }
        let key = key.filter(|k| !k.trim().is_empty());
        ensure!(
            key.is_some() || local,
            "set {key_env} for the configured provider"
        );
        let metadata = crate::model::catalog::lookup(&endpoint, &model);
        let context_window = settings
            .context_window
            .map(NonZeroU64::get)
            .or(metadata.window);
        let compaction = crate::compaction::Settings::resolve(
            settings.compaction.unwrap_or_default(),
            provider.name(),
            &model,
            context_window,
        )
        .with_context(|| format!("invalid compaction in {}", path.display()))?;
        Ok(Self {
            provider,
            steering: settings.mid_turn_steering,
            trace_requests: settings.trace_requests,
            metadata,
            compaction,
            hooks: settings.hooks,
            endpoint,
            key,
            model,
            stream: settings.stream.unwrap_or(true),
            reasoning_effort: settings.reasoning_effort,
            context_window,
            context_bar: settings.context_bar,
        })
    }
}

pub fn trusted(root: &std::path::Path) -> Result<bool> {
    Ok(settings()?.1.trusted_projects.iter().any(|p| p == root))
}

pub fn servers() -> Result<crate::extensions::Servers> {
    Ok(settings()?.1.mcp_servers)
}
pub fn thinking() -> Result<String> {
    let mode = settings()?
        .1
        .show_thinking
        .unwrap_or_else(|| "titles".into());
    ensure!(
        matches!(mode.as_str(), "titles" | "full" | "off"),
        "invalid show_thinking"
    );
    Ok(mode)
}
pub fn notify() -> Result<String> {
    Ok(settings()?.1.notify.unwrap_or_else(|| "bell".into()))
}
pub fn status_line() -> Result<Option<crate::extensions::Script>> {
    Ok(settings()?.1.status_line)
}
