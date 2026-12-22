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
    image_max_bytes: Option<std::num::NonZeroUsize>,
    #[serde(default)]
    model_image_max_bytes: std::collections::BTreeMap<String, std::num::NonZeroUsize>,
    mouse: Option<bool>,
    editor_mode: Option<String>,
    #[serde(default)]
    cross_project_history: bool,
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
    pub image_limit: usize,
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
        self.image_limit = limit_for(
            &settings.model_image_max_bytes,
            settings.image_max_bytes,
            model,
            metadata.image_max_bytes,
        );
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
            image_limit: limit_for(
                &settings.model_image_max_bytes,
                settings.image_max_bytes,
                &model,
                metadata.image_max_bytes,
            ),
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

pub fn image_limit(model: Option<&str>) -> Result<usize> {
    let settings = settings()?.1;
    let name = model
        .map(str::to_owned)
        .unwrap_or(model_name(settings.model)?);
    Ok(limit_for(
        &settings.model_image_max_bytes,
        settings.image_max_bytes,
        &name,
        None,
    ))
}
fn limit_for(
    overrides: &std::collections::BTreeMap<String, std::num::NonZeroUsize>,
    global: Option<std::num::NonZeroUsize>,
    model: &str,
    service: Option<usize>,
) -> usize {
    overrides
        .get(model)
        .copied()
        .or(global)
        .map_or(4_000_000, |n| n.get())
        .min(service.unwrap_or(4_000_000))
        .min(4_000_000)
}
pub fn preferences() -> Result<(bool, bool, bool)> {
    let s = settings()?.1;
    let vim = match s.editor_mode.as_deref() {
        None | Some("emacs") => false,
        Some("vim") => true,
        _ => anyhow::bail!("editor_mode must be emacs or vim"),
    };
    Ok((vim, s.mouse.unwrap_or(true), s.cross_project_history))
}
pub fn save_preference(key: &str, value: serde_json::Value) -> Result<()> {
    use crate::session::{read, write};
    let path = crate::session::home()?.join("config.json");
    let before = read(&path)?;
    let mut data = match before.as_deref() {
        Some(bytes) => {
            serde_json::from_slice::<Settings>(bytes)?;
            serde_json::from_slice::<serde_json::Value>(bytes)?
        }
        None => serde_json::json!({}),
    };
    data[key] = value;
    let mut bytes = serde_json::to_vec_pretty(&data)?;
    bytes.push(b'\n');
    ensure!(
        read(&path)? == before,
        "config changed while saving; kept the newer file"
    );
    write(&path, &bytes)
}

// The welcome must not prompt for keychain access or expose URL credentials.
pub fn connection_label(selected: Option<&str>) -> Result<String> {
    let (_, s) = settings()?;
    let provider = s.provider.as_deref().unwrap_or("openai-responses");
    let name = selected.map(str::to_owned).unwrap_or(model_name(s.model)?);
    let (host, auth) = if provider == "copilot" {
        ("GitHub Copilot".to_owned(), "SDK")
    } else {
        let anth = provider.starts_with("anthropic");
        let endpoint = variable(if anth {
            "ANTHROPIC_BASE_URL"
        } else {
            "OPENAI_BASE_URL"
        })?;
        let direct = endpoint.is_none() && s.gateway.is_none();
        let key = if endpoint.is_none() {
            s.gateway.as_ref().map(|g| g.api_key_env.as_str())
        } else {
            None
        }
        .unwrap_or(if anth {
            "ANTHROPIC_API_KEY"
        } else {
            OPENAI_KEY
        });
        let base = endpoint
            .or(s.gateway.as_ref().map(|g| g.api_base.clone()))
            .unwrap_or_else(|| {
                if anth {
                    "https://api.anthropic.com/v1".into()
                } else {
                    OPENAI.into()
                }
            });
        let host = Url::parse(&base)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| "invalid endpoint".into());
        let auth = if !key.contains(['=', '\0']) && env::var_os(key).is_some_and(|s| !s.is_empty())
        {
            "API key"
        } else if direct && s.keychain {
            "Keychain"
        } else if !direct {
            "gateway"
        } else {
            "no key"
        };
        (host, auth)
    };
    Ok(format!("{name} · {provider} · {host} · {auth}"))
}
