use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde::Deserialize;
use std::{env, num::NonZeroU64, path::PathBuf};

pub const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const OPENAI: &str = "https://api.openai.com/v1";
#[derive(Debug)]
pub struct MissingCredential(String);
impl std::fmt::Display for MissingCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "set {} for the configured provider", self.0)
    }
}
impl std::error::Error for MissingCredential {}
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
    session_titles: Option<String>,
    #[serde(default)]
    keychain: bool,
    #[serde(default)]
    chatgpt: bool,
    #[serde(default)]
    copilot_login: bool,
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
    #[serde(default)]
    model_windows: std::collections::BTreeMap<String, NonZeroU64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Gateway {
    api_base: String,
    api_key_env: String,
    #[serde(default)]
    auto_route: bool,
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
fn route(model: &str) -> (Provider, &'static str) {
    if model.contains("claude-") {
        (Provider::Anthropic, "messages")
    } else if model.contains("gemini-") {
        (Provider::Chat, "chat/completions")
    } else {
        (Provider::Responses, "responses")
    }
}
#[derive(Clone)]
pub struct Config {
    route_base: Option<Url>,
    pub credential: String,
    pub chatgpt: bool,
    pub auto_titles: bool,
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
    pub async fn authorize(&mut self) -> Result<()> {
        if self.chatgpt {
            ensure!(
                self.endpoint.as_str() == "https://api.openai.com/v1/responses"
                    && self.provider == Provider::Responses,
                "ChatGPT sign-in is only available for OpenAI Responses"
            );
            self.key = Some(crate::account::chatgpt::token().await?);
        }
        Ok(())
    }
    pub fn efforts(&self) -> Vec<&str> {
        if self.provider == Provider::Anthropic {
            return vec![];
        }
        self.metadata
            .efforts
            .as_ref()
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_else(|| EFFORTS.to_vec())
    }
    fn fit_effort(&mut self) {
        let Some(selected) = self.reasoning_effort.as_deref() else {
            return;
        };
        let offered = self.efforts();
        if offered.contains(&selected) {
            return;
        }
        let index = |e: &str| EFFORTS.iter().position(|&v| v == e).unwrap_or(3);
        self.reasoning_effort = offered
            .iter()
            .filter(|&&v| v != "none")
            .min_by_key(|e| {
                (
                    index(e).abs_diff(index(selected)),
                    std::cmp::Reverse(index(e)),
                )
            })
            .map(|e| e.to_string());
    }

    pub fn select(&mut self, model: &str) -> Result<()> {
        ensure!(
            !model.is_empty()
                && model.len() <= 256
                && !model.chars().any(|c| c.is_control() || c.is_whitespace()),
            "invalid model name"
        );
        let settings = settings()?.1;
        let (provider, endpoint) = if let Some(base) = &self.route_base {
            let (provider, suffix) = route(model);
            (provider, base.join(suffix)?)
        } else {
            (self.provider, self.endpoint.clone())
        };
        let metadata = crate::model::catalog::lookup(&endpoint, model);
        let window = if model == self.model {
            self.context_window
        } else if settings.model.as_deref() == Some(model) {
            settings.context_window.map(NonZeroU64::get)
        } else {
            None
        }
        .or_else(|| settings.model_windows.get(model).map(|w| w.get()))
        .or(metadata.window);
        self.compaction = crate::compaction::Settings::resolve(
            settings.compaction.unwrap_or_default(),
            provider.name(),
            model,
            window,
        )?;
        self.image_limit = limit_for(
            &settings.model_image_max_bytes,
            settings.image_max_bytes,
            model,
            metadata.image_max_bytes,
        );
        self.provider = provider;
        self.endpoint = endpoint;
        self.metadata = metadata;
        self.fit_effort();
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
        ensure!(
            matches!(
                settings.session_titles.as_deref(),
                None | Some("off" | "auto")
            ),
            "session_titles must be auto or off"
        );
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
        let routed = provider != Provider::Copilot
            && settings.gateway.as_ref().is_some_and(|g| g.auto_route)
            && env::var_os(if provider == Provider::Anthropic {
                "ANTHROPIC_BASE_URL"
            } else {
                "OPENAI_BASE_URL"
            })
            .is_none();
        let (provider, suffix) = if routed {
            route(&model)
        } else {
            (provider, suffix)
        };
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
            (_, Some(gw)) if routed => (gw.api_base, gw.api_key_env),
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
        let mut credential = if key.as_ref().is_some_and(|k| !k.is_empty()) {
            format!("{key_env} in environment")
        } else {
            "none".into()
        };
        let chatgpt =
            direct && provider == Provider::Responses && settings.chatgpt && key.is_none();
        let copilot = provider == Provider::Copilot && settings.copilot_login && key.is_none();
        if chatgpt {
            credential = "ChatGPT plan".into();
        }
        if copilot {
            credential = "GitHub Copilot sign-in".into();
        }
        if direct && settings.keychain && key.is_none() && !chatgpt {
            credential = "macOS Keychain".into();
            key = Some(
                crate::account::load(if provider == Provider::Anthropic {
                    "anthropic"
                } else {
                    "openai"
                })
                .context(MissingCredential(key_env.clone()))?,
            );
        }
        let key = key.filter(|k| !k.trim().is_empty());
        ensure!(
            key.is_some() || local || chatgpt || copilot,
            MissingCredential(key_env)
        );
        let metadata = crate::model::catalog::lookup(&endpoint, &model);
        let context_window = settings
            .context_window
            .map(NonZeroU64::get)
            .or_else(|| settings.model_windows.get(&model).map(|w| w.get()))
            .or(metadata.window);
        let compaction = crate::compaction::Settings::resolve(
            settings.compaction.unwrap_or_default(),
            provider.name(),
            &model,
            context_window,
        )
        .with_context(|| format!("invalid compaction in {}", path.display()))?;
        let mut cfg = Self {
            credential,
            chatgpt,
            route_base: if routed {
                Some(Url::parse(&format!("{}/", base.trim_end_matches('/')))?)
            } else {
                None
            },
            auto_titles: settings.session_titles.as_deref() == Some("auto"),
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
        };
        if cfg.metadata.efforts.is_some() || routed {
            cfg.fit_effort();
        }
        Ok(cfg)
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
    save_preferences(&[(key, value)])
}
pub fn save_preferences(pairs: &[(&str, serde_json::Value)]) -> Result<()> {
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
    for (key, value) in pairs {
        if value.is_null() {
            if let Some(map) = data.as_object_mut() {
                map.remove(*key);
            }
        } else {
            data[*key] = value.clone();
        }
    }
    serde_json::from_value::<Settings>(data.clone())?;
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
        } else if direct && s.chatgpt && provider == "openai-responses" {
            "ChatGPT plan"
        } else if direct && s.keychain {
            "Keychain"
        } else if !direct {
            "gateway"
        } else {
            "no key"
        };
        (host, auth)
    };
    let provider = if s.gateway.as_ref().is_some_and(|g| g.auto_route)
        && provider != "copilot"
        && env::var_os(if provider.starts_with("anthropic") {
            "ANTHROPIC_BASE_URL"
        } else {
            "OPENAI_BASE_URL"
        })
        .is_none()
    {
        route(&name).0.name()
    } else {
        provider
    };
    let name = model_label(&name, s.reasoning_effort.as_deref());
    Ok(format!("{name} · {provider} · {host} · {auth}"))
}

// A changed model must not inherit the old model's explicit token window.
pub fn save_model(cfg: &Config) -> Result<()> {
    let current = Config::load()?;
    ensure!(
        current.route_base == cfg.route_base
            && (current.endpoint == cfg.endpoint || current.route_base.is_some()),
        "connection changed; reopen before saving the model"
    );
    let mut values = vec![
        ("model", serde_json::json!(cfg.model)),
        ("reasoning_effort", serde_json::json!(cfg.reasoning_effort)),
    ];
    let old = settings()?.1;
    if old.model.as_deref() != Some(&cfg.model)
        && let Some(window) = old.context_window
    {
        let mut windows = old.model_windows;
        windows.insert(old.model.unwrap_or_else(|| current.model.clone()), window);
        values.push(("model_windows", serde_json::json!(windows)));
        values.push(("context_window", serde_json::Value::Null));
    }
    save_preferences(&values)
}
