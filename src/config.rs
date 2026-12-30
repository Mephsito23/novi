use crate::account::services::Connection;
use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde::Deserialize;
use std::{collections::BTreeMap, env, num::NonZeroU64, path::PathBuf};

pub const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
pub const DEFAULT_MODEL: &str = "gpt-6.1-sol";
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

#[derive(Default, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct ModelOptions {
    reasoning_effort: Option<String>,
    max_output_tokens: Option<NonZeroU64>,
    #[serde(default)]
    request_extra: serde_json::Map<String, serde_json::Value>,
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    service: Option<Connection>,
    #[serde(default)]
    connections: std::collections::BTreeMap<String, Connection>,
    #[serde(default)]
    model_options: std::collections::BTreeMap<String, ModelOptions>,
    catalog_prefetch: Option<bool>,
    #[serde(default = "default_catalog_url")]
    model_catalog_url: Option<String>,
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
    chatgpt_profile: Option<String>,
    #[serde(default)]
    chatgpt_profiles: std::collections::BTreeSet<String>,
    #[serde(default)]
    copilot_login: bool,
    #[serde(default)]
    trace_requests: bool,
    mid_turn_steering: Option<Steering>,
    progress_updates: Option<bool>,
    prompt_cache_key: Option<bool>,
    cache_keepalive_s: Option<f64>,
    cache_keepalive_max: Option<usize>,
    tool_output_max_chars: Option<usize>,
    max_cost_usd: Option<f64>,
    request_max_retries: Option<usize>,
    stream_max_retries: Option<usize>,
    unbounded_connection_retries: Option<bool>,
    retry_budget_s: Option<f64>,
    stream_idle_timeout_ms: Option<u64>,
    #[serde(default)]
    mcp_servers: crate::extensions::Servers,
    #[serde(default, rename = "mcpServers")]
    magpie_servers: crate::extensions::Servers,
    #[serde(default)]
    skill_mode: crate::project::SkillMode,
    project_skills: Option<bool>,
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
    parallel_tool_calls: Option<bool>,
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
    #[serde(default)]
    accounts: BTreeMap<String, String>,
    anthropic_api_base: Option<String>,
}

#[derive(Default, clap::Args)]
pub struct Overrides {
    /// Reasoning effort for this run, including resumed sessions
    #[arg(long, value_parser=["none","minimal","low","medium","high","xhigh","max"])]
    pub effort: Option<String>,
    /// Select an API for new sessions, bypassing the saved gateway
    #[arg(long, value_parser=["openai-responses","openai-chat","anthropic","anthropic-messages","copilot"])]
    provider: Option<String>,
    /// Temporary API base for new sessions; custom hosts need an explicit key variable
    #[arg(long)]
    api_base: Option<String>,
    /// Name of the credential environment variable, not the secret
    #[arg(long)]
    api_key_env: Option<String>,
}
impl Overrides {
    pub fn check_service(&mut self, name: &str) -> Result<Option<String>> {
        let spec = crate::account::services::preset(name)?;
        ensure!(
            name != "chatgpt",
            "use check with the selected ChatGPT profile"
        );
        if self.api_base.is_none() {
            self.api_base = Some(
                spec.address("")
                    .context("regional service needs --api-base and --api-key-env")?,
            );
            if self.api_key_env.is_none() {
                self.api_key_env = Some(spec.key_env().to_owned());
            }
        }
        self.provider.get_or_insert(spec.provider);
        Ok(spec.model)
    }
    pub fn connection(&self) -> bool {
        self.provider.is_some() || self.api_base.is_some() || self.api_key_env.is_some()
    }
    fn settings(&self) -> Result<(PathBuf, Settings)> {
        if !self.connection() {
            return settings();
        }
        let (path, mut s) = if self.provider.is_some() || self.api_base.is_some() {
            raw_settings()?
        } else {
            settings()?
        };
        if let Some(provider) = &self.provider {
            let was_anthropic = s
                .provider
                .as_deref()
                .is_some_and(|p| p.starts_with("anthropic"));
            if provider.starts_with("anthropic") != was_anthropic {
                s.model = provider
                    .starts_with("anthropic")
                    .then(|| "claude-opus-5-5".into());
                s.context_window = None;
            }
            s.provider = Some(provider.clone());
            s.gateway = None;
        }
        if self.api_base.is_some() {
            s.gateway = None;
        }
        if self.api_key_env.is_some()
            && self.api_base.is_none()
            && self.provider.is_none()
            && let Some(c) = &s.service
        {
            c.check_override()?;
            ensure!(
                c.name != "chatgpt",
                "use --provider openai-responses to override the ChatGPT connection"
            );
        }
        s.service = None;
        if self.api_key_env.is_some() || self.api_base.is_some() {
            ensure!(
                s.provider.as_deref() != Some("copilot"),
                "Copilot does not take --api-base or --api-key-env"
            );
            s.keychain = false;
            s.chatgpt = false;
        }
        Ok((path, s))
    }
    pub fn load(&self) -> Result<Config> {
        let (path, s) = self.settings()?;
        Config::resolve(path, s, None, self)
    }
    pub fn label(&self, model: Option<&str>) -> Result<String> {
        connection_label(self, model)
    }
    // The idle view cannot resolve credentials. Keep the ID and effort
    // separate so a display label never becomes the model in status JSON.
    pub fn idle_model(
        &self,
        selected: Option<&str>,
    ) -> Result<(
        crate::style::Theme,
        String,
        Option<String>,
        crate::ui::ContextBar,
    )> {
        let (_, s) = self.settings()?;
        let model = selected.map(str::to_owned).unwrap_or(model_name(s.model)?);
        let effort = self
            .effort
            .clone()
            .or_else(|| {
                s.model_options
                    .get(&model)
                    .and_then(|o| o.reasoning_effort.clone())
            })
            .or(s.reasoning_effort)
            .or_else(|| (s.provider.as_deref() != Some("copilot")).then(|| "high".into()))
            .filter(|e| e != "default");
        Ok((s.theme, model, effort, s.context_bar))
    }
    pub fn appearance(&self) -> Result<(crate::style::Theme, String)> {
        let (theme, model, effort, _) = self.idle_model(None)?;
        Ok((theme, model_label(&model, effort.as_deref())))
    }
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
#[derive(Deserialize)]
#[serde(untagged)]
enum Steering {
    Flag(bool),
    Mode(String),
}

#[derive(Clone)]
pub struct Config {
    route_base: Option<Url>,
    anthropic_endpoint: Option<Url>,
    accounts: BTreeMap<String, String>,
    pub parallel_tool_calls: bool,
    pub credential: String,
    pub binding: String,
    pub catalog_scope: String,
    pub prefetch: bool,
    pub max_output_tokens: Option<u64>,
    pub extra: serde_json::Map<String, serde_json::Value>,
    pub chatgpt: bool,
    pub profile: String,
    pub service: Option<Connection>,
    google_adc: bool,
    pub auto_titles: bool,
    pub provider: Provider,
    pub trace_requests: bool,
    pub steering: Option<bool>,
    pub progress_updates: Option<bool>,
    pub prompt_cache_key: bool,
    pub cache_keepalive_s: f64,
    pub cache_keepalive_max: usize,
    pub tool_output_max_chars: usize,
    pub max_cost_usd: Option<f64>,
    pub request_max_retries: usize,
    pub stream_max_retries: usize,
    pub unbounded_connection_retries: bool,
    pub retry_budget_s: Option<f64>,
    pub idle_timeout: std::time::Duration,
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
    pub window_source: &'static str,
    pub context_bar: crate::ui::ContextBar,
}

fn resolve_window(
    configured: Option<NonZeroU64>,
    per_model: Option<&NonZeroU64>,
    catalog: Option<u64>,
) -> (Option<u64>, &'static str) {
    if let Some(n) = configured {
        (Some(n.get()), "config.json · context_window")
    } else if let Some(n) = per_model {
        (Some(n.get()), "config.json · model_windows")
    } else if catalog.is_some() {
        (catalog, "model catalog")
    } else {
        (None, "unknown")
    }
}

pub fn validate_key_env(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
        "api_key_env must name an environment variable"
    );
    Ok(())
}
pub fn validate_base(base: &str) -> Result<bool> {
    ensure!(
        !base.chars().any(|c| c.is_control() || c.is_whitespace())
            && !base.contains(['\\', '{', '}']),
        "invalid API base URL"
    );
    let url = Url::parse(base).context("invalid API base URL")?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "API base URL must not contain credentials, query parameters or a fragment"
    );
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    ensure!(
        url.scheme() == "https" || (local && url.scheme() == "http"),
        "API base URL requires HTTPS except on localhost"
    );
    Ok(local)
}
fn variable(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(_) => anyhow::bail!("{name} must be UTF-8"),
    }
}

fn default_catalog_url() -> Option<String> {
    Some("https://models.dev/api.json".into())
}
pub fn catalog_url() -> Result<Option<String>> {
    let (path, s) = raw_settings()?;
    Ok(if path.exists() {
        s.model_catalog_url
    } else {
        default_catalog_url()
    })
}
fn raw_settings() -> Result<(PathBuf, Settings)> {
    let path = crate::session::home()?.join("config.json");
    let mut settings = match crate::session::read(&path)? {
        Some(bytes) => serde_json::from_slice::<Settings>(&bytes)
            .with_context(|| format!("invalid {}", path.display()))?,
        None => Settings::default(),
    };
    if let Some(extensions) = crate::policy::extensions() {
        if !extensions.mcp {
            settings.mcp_servers.clear();
            settings.magpie_servers.clear();
        }
        if !extensions.hooks {
            settings.hooks = Default::default();
        }
    }
    Ok((path, settings))
}
fn settings() -> Result<(PathBuf, Settings)> {
    configured(None)
}
fn configured(saved: Option<&crate::session::Selection>) -> Result<(PathBuf, Settings)> {
    let (path, mut settings) = raw_settings()?;
    if let Some(saved) = saved
        && settings.service.as_ref().map(Connection::account) != saved.service
    {
        settings.service = if let Some(id) = &saved.service {
            Some(
                settings
                    .connections
                    .remove(id)
                    .filter(|s| s.account() == *id)
                    .context("saved connection unavailable · reconnect the service first")?,
            )
        } else {
            None
        };
    }
    if let Some(selected) = &settings.service {
        let (preset, base) = selected.resolve()?;
        if selected.name == "chatgpt" {
            ensure!(
                profiles()?.1.contains(&selected.alias),
                "saved ChatGPT profile unavailable"
            );
            settings.gateway = None;
            settings.chatgpt = true;
            settings.chatgpt_profile = Some(selected.alias.clone());
        } else {
            settings.gateway = Some(Gateway {
                api_base: base,
                api_key_env: preset.key_env().into(),
                auto_route: selected.custom.as_ref().is_some_and(|c| c.auto_route),
                accounts: selected
                    .custom
                    .as_ref()
                    .map(|c| c.accounts.clone())
                    .unwrap_or_default(),
                anthropic_api_base: selected
                    .custom
                    .as_ref()
                    .and_then(|c| c.anthropic_api_base.clone()),
            });
        }
        settings.provider = Some(preset.provider);
        settings.model = Some(selected.model.clone());
        settings.reasoning_effort = selected.reasoning_effort.clone();
        settings.context_window = None;
        settings.model_windows.clear();
    }
    Ok((path, settings))
}

pub fn find_connection(id: &str) -> Result<Option<Connection>> {
    let (_, mut user) = raw_settings()?;
    let found = user
        .service
        .filter(|c| c.account() == id)
        .or_else(|| user.connections.remove(id));
    ensure!(
        found.as_ref().is_none_or(|c| c.account() == id),
        "invalid saved connection ID"
    );
    Ok(found)
}

// Update the selected connection and the inactive list in the same file write.
pub fn switch_service(
    next: Option<&Connection>,
    remove: Option<&str>,
    changes: &[(&str, serde_json::Value)],
) -> Result<()> {
    edit_settings(|data| {
        let mut user: Settings = serde_json::from_value(data.clone())?;
        if let Some(id) = remove {
            if let Some(profile) = id.strip_prefix("profile/chatgpt/")
                && user.chatgpt
                && user.chatgpt_profile.as_deref().unwrap_or("default") == profile
            {
                data["chatgpt"] = false.into();
                data["chatgpt_profile"] = serde_json::Value::Null;
            }
            if user.service.as_ref().is_some_and(|c| c.account() == id) {
                user.service = None;
            }
            user.connections.remove(id);
        } else {
            if let Some(old) = user.service.take() {
                user.connections.insert(old.account(), old);
            }
            if let Some(c) = next {
                user.connections.remove(&c.account());
                user.service = Some(c.clone());
            }
        }
        if let Some(c) = user.service {
            data["service"] = serde_json::to_value(c)?;
        } else if let Some(map) = data.as_object_mut() {
            map.remove("service");
        }
        data["connections"] = serde_json::to_value(user.connections)?;
        for (key, value) in changes {
            data[*key] = value.clone();
        }
        Ok(())
    })
}
pub fn profiles() -> Result<(Option<String>, std::collections::BTreeSet<String>)> {
    let s = raw_settings()?.1;
    let mut accounts = s.chatgpt_profiles;
    let active = s
        .chatgpt
        .then(|| s.chatgpt_profile.unwrap_or_else(|| "default".into()));
    if let Some(name) = &active {
        accounts.insert(name.clone());
    }
    for name in &accounts {
        crate::account::chatgpt::key(name)?;
    }
    let current = match s.service {
        Some(c) if c.name == "chatgpt" => Some(c.alias),
        Some(_) => None,
        None => active,
    };
    Ok((current, accounts))
}
pub fn account_status() -> Result<String> {
    let s = raw_settings()?.1;
    let mut names = Vec::new();
    for c in s.service.iter().chain(s.connections.values()) {
        if c.name == "chatgpt" {
            continue;
        }
        let (spec, base) = c.resolve()?;
        let host = Url::parse(&base)?.host_str().unwrap_or_default().to_owned();
        let state = if s
            .service
            .as_ref()
            .is_some_and(|active| active.account() == c.account())
        {
            "default"
        } else {
            "saved"
        };
        let key = spec.key_env();
        let source = if env::var_os(key).is_some_and(|v| !v.is_empty()) {
            key
        } else if c.google() {
            "Google ADC"
        } else if c.keychain {
            "system credential store"
        } else {
            "no key"
        };
        names.push(format!(
            "{} ({state}) · {host} · {} · {source}",
            c.label(),
            c.model
        ));
    }
    let (current, profiles) = profiles()?;
    for profile in profiles {
        names.push(format!(
            "ChatGPT {profile}{}",
            if current.as_ref() == Some(&profile) {
                " (default · plan)"
            } else {
                ""
            }
        ));
    }
    if let Some(gw) = &s.gateway {
        validate_key_env(&gw.api_key_env)?;
        if env::var_os(&gw.api_key_env).is_some_and(|v| !v.is_empty()) {
            names.push(format!("base · {}", gw.api_key_env));
        }
    }
    if s.copilot_login {
        names.push("GitHub Copilot".into());
    }
    for env in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "COPILOT_GITHUB_TOKEN",
    ] {
        if std::env::var_os(env).is_some_and(|v| !v.is_empty()) {
            names.push(env.into());
        }
    }
    Ok(if names.is_empty() {
        "none listed".into()
    } else {
        crate::style::single(&names.join(", "))
    })
}
pub fn connections() -> Result<std::collections::BTreeMap<String, Connection>> {
    Ok(raw_settings()?.1.connections)
}
pub fn connection() -> Result<Option<Connection>> {
    Ok(raw_settings()?.1.service)
}
// The welcome is available before login. Sending still validates the full config.
pub fn appearance() -> Result<(crate::style::Theme, String)> {
    Overrides::default().appearance()
}

fn model_name(setting: Option<String>) -> Result<String> {
    Ok(variable("NOVI_MODEL")?
        .or(setting)
        .unwrap_or_else(|| DEFAULT_MODEL.into()))
}

pub fn model_label(model: &str, effort: Option<&str>) -> String {
    match effort {
        Some(effort) => format!("{model} · {effort}"),
        None => model.to_owned(),
    }
}

// FreeHand providers.NO_ADAPTIVE_THINKING. Match aliases with a gateway prefix.
pub fn claude_efforts(model: &str) -> &'static [&'static str] {
    let name = model.find("claude-").map_or(model, |i| &model[i..]);
    if [
        "claude-haiku-4-5",
        "claude-sonnet-4-5",
        "claude-opus-4-5",
        "claude-opus-4-1",
        "claude-opus-4-0",
        "claude-sonnet-4-0",
        "claude-3",
    ]
    .iter()
    .any(|p| name.starts_with(p))
    {
        return &[];
    }
    if name.starts_with("claude-fable-")
        || name.starts_with("claude-opus-5-5")
        || name.starts_with("claude-sonnet-5-5")
    {
        return &["low", "medium", "high", "xhigh", "max"];
    }
    if name.starts_with("claude-opus-4-6") || name.starts_with("claude-sonnet-4-6") {
        return &["none", "low", "medium", "high", "max"];
    }
    &["none", "low", "medium", "high", "xhigh", "max"]
}
fn initial_effort(provider: Provider, setting: Option<String>) -> Option<String> {
    match setting.as_deref() {
        Some("default") => None,
        None if provider != Provider::Copilot => Some("high".into()),
        _ => setting,
    }
}

impl Config {
    // Only the wire model changes. Display, pricing and the saved session use the logical ID.
    pub fn deployment(&self) -> Option<String> {
        let (prefix, account) = self
            .accounts
            .iter()
            .filter(|(p, _)| self.model.starts_with(p.as_str()) && self.model.len() > p.len())
            .max_by_key(|(p, _)| p.len())?;
        Some(format!(
            "{}/{}@{}",
            prefix.trim_end_matches('-'),
            &self.model[prefix.len()..],
            account
        ))
    }
    pub async fn authorize(&mut self) -> Result<()> {
        self.obtain_token(false).await
    }
    pub async fn refresh_unauthorized(&mut self) -> Result<bool> {
        if !self.google_adc && !self.chatgpt {
            return Ok(false);
        }
        self.obtain_token(true).await?;
        Ok(true)
    }
    async fn obtain_token(&mut self, force: bool) -> Result<()> {
        if self.google_adc {
            ensure!(
                self.endpoint.host_str() == Some("aiplatform.googleapis.com")
                    && self.endpoint.scheme() == "https",
                "Google credentials require Vertex AI"
            );
            self.key = Some(crate::account::services::google_token().await?);
        }
        if self.chatgpt {
            ensure!(
                self.endpoint.as_str() == "https://api.openai.com/v1/responses"
                    && self.provider == Provider::Responses,
                "ChatGPT sign-in is only available for OpenAI Responses"
            );
            self.key = Some(
                crate::account::chatgpt::token(
                    &self.profile,
                    if force { self.key.as_deref() } else { None },
                )
                .await?,
            );
        }
        Ok(())
    }
    pub fn efforts(&self) -> Vec<&str> {
        let supported = if self.provider == Provider::Anthropic {
            claude_efforts(&self.model)
        } else {
            EFFORTS
        };
        supported
            .iter()
            .copied()
            .filter(|&e| {
                self.metadata
                    .efforts
                    .as_ref()
                    .is_none_or(|list| list.iter().any(|level| level == e))
            })
            .collect()
    }
    fn options(&mut self, opts: Option<&ModelOptions>) -> Result<()> {
        self.max_output_tokens = opts
            .and_then(|o| o.max_output_tokens)
            .map(NonZeroU64::get)
            .or(self.metadata.output_limit);
        self.extra.clear();
        if let Some(opts) = opts {
            if let Some(e) = &opts.reasoning_effort {
                ensure!(
                    EFFORTS.contains(&e.as_str()) || e == "default",
                    "invalid model effort"
                );
                self.reasoning_effort = (e != "default").then(|| e.clone());
            }
            for (k, v) in &opts.request_extra {
                ensure!(
                    matches!(
                        k.as_str(),
                        "temperature"
                            | "top_p"
                            | "top_k"
                            | "seed"
                            | "frequency_penalty"
                            | "presence_penalty"
                            | "thinking"
                            | "enable_thinking"
                            | "reasoning_effort"
                            | "verbosity"
                            | "service_tier"
                    ),
                    "unsupported request_extra field {k}"
                );
                self.extra.insert(k.clone(), v.clone());
            }
        }
        Ok(())
    }
    pub fn override_effort(&mut self, effort: Option<&str>) -> Result<()> {
        if let Some(e) = effort {
            ensure!(
                self.efforts().contains(&e),
                "{} does not support effort {e}",
                self.model
            );
            self.reasoning_effort = Some(e.to_owned());
        }
        Ok(())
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
        let mut settings = raw_settings()?.1;
        if model != self.model
            && settings
                .model_options
                .get(&self.model)
                .is_some_and(|o| o.reasoning_effort.is_some())
        {
            let default = if self.service.is_some() {
                self.service
                    .as_ref()
                    .and_then(|s| s.reasoning_effort.clone())
            } else {
                settings
                    .reasoning_effort
                    .clone()
                    .filter(|default| Some(default) != self.reasoning_effort.as_ref())
            };
            self.reasoning_effort = initial_effort(self.provider, default);
        }
        if self.service.is_some() {
            settings.context_window = None;
            settings.model_windows.clear();
        }
        let (provider, endpoint) = if let Some(base) = &self.route_base {
            let (provider, suffix) = route(model);
            let endpoint = match (&self.anthropic_endpoint, provider) {
                (Some(url), Provider::Anthropic) => url.clone(),
                _ => base.join(suffix)?,
            };
            ensure!(
                self.key.is_some() || validate_base(endpoint.as_str())?,
                "the selected gateway route needs a credential"
            );
            (provider, endpoint)
        } else {
            (self.provider, self.endpoint.clone())
        };
        let catalog_scope = crate::model::catalog::scope(
            &self.binding,
            self.service.as_ref(),
            provider,
            &endpoint,
        )?;
        let metadata = crate::model::catalog::lookup(&catalog_scope, &endpoint, model);
        let (window, source) = if model == self.model && self.context_window.is_some() {
            (self.context_window, self.window_source)
        } else {
            let configured = settings
                .context_window
                .filter(|_| model != self.model && settings.model.as_deref() == Some(model));
            resolve_window(
                configured,
                settings.model_windows.get(model),
                metadata.window,
            )
        };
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
        self.catalog_scope = catalog_scope;
        self.metadata = metadata;
        self.context_window = window;
        self.window_source = source;
        self.model = model.into();
        self.options(settings.model_options.get(model))?;
        self.fit_effort();
        Ok(())
    }
    pub fn load() -> Result<Self> {
        Overrides::default().load()
    }
    // Decide before resolving any credentials, using the same config snapshot.
    pub fn for_prefetch() -> Result<Option<Self>> {
        let (path, s) = settings()?;
        if s.service.as_ref().is_some_and(|c| !c.models.is_empty())
            || !s.catalog_prefetch.unwrap_or(
                !s.keychain && !s.chatgpt && !s.service.as_ref().is_some_and(|v| v.keychain),
            )
        {
            return Ok(None);
        }
        Ok(Some(Self::resolve(path, s, None, &Overrides::default())?))
    }
    pub async fn for_session(
        session: &crate::session::Session,
        model: Option<&str>,
    ) -> Result<Self> {
        session.check_standalone()?;
        session.check_cwd()?;
        let saved = session.info.selection.as_ref();
        let (path, settings) = configured(saved)?;
        let mut cfg = Self::resolve(path, settings, saved, &Overrides::default())?;
        if let Some(model) = model {
            cfg.select(model)?;
        }
        if let Some(sel) = saved {
            cfg.reasoning_effort = sel.effort.clone();
            cfg.fit_effort();
        }
        let warning = match saved.and_then(|sel| sel.binding.as_deref()) {
            Some(id) if id != cfg.binding => Some("Session connection changed"),
            None if saved.is_some() || (session.info.cwd.is_some() && session.info.turns > 0) => {
                Some("Session connection not recorded")
            }
            _ => None,
        };
        if let Some(warning) = warning {
            ensure!(
                crate::tui::active(),
                "{} · check settings and confirm with novi --resume {} in a full-screen terminal",
                warning.to_lowercase(),
                session.info.id
            );
            let question = format!(
                "{warning} · {} · cwd: {:?}\nSend this history on the next request to {} ({}, {})? [y/N]",
                session.info.id,
                env::current_dir()?,
                cfg.endpoint,
                cfg.provider.name(),
                cfg.credential
            );
            ensure!(
                crate::tui::confirm(question).await?,
                "connection not approved; history not sent"
            );
        }
        Ok(cfg)
    }
    fn resolve(
        path: PathBuf,
        settings: Settings,
        saved: Option<&crate::session::Selection>,
        overrides: &Overrides,
    ) -> Result<Self> {
        if let Some(c) = &settings.service {
            c.check_override()?;
        }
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
        let base_override = if provider == Provider::Copilot {
            None
        } else if let Some(base) = &overrides.api_base {
            Some(base.clone())
        } else {
            variable(if provider == Provider::Anthropic {
                "ANTHROPIC_BASE_URL"
            } else {
                "OPENAI_BASE_URL"
            })?
        };
        let direct =
            provider != Provider::Copilot && settings.gateway.is_none() && base_override.is_none();
        let routed = provider != Provider::Copilot
            && base_override.is_none()
            && settings.gateway.as_ref().is_some_and(|g| g.auto_route);
        let (provider, suffix) = if routed {
            route(&model)
        } else {
            (provider, suffix)
        };
        let mut accounts = BTreeMap::new();
        let mut anthropic_endpoint = None;
        let (base, key_env) = match (base_override, settings.gateway) {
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
                .into(),
            ),
            (None, Some(gw)) => {
                for (prefix, account) in &gw.accounts {
                    ensure!(
                        !prefix.trim_end_matches('-').is_empty()
                            && !account.is_empty()
                            && !prefix
                                .chars()
                                .chain(account.chars())
                                .any(|c| c.is_control() || c.is_whitespace()),
                        "invalid gateway.accounts entry"
                    );
                }
                accounts = gw.accounts;
                if let Some(url) = gw.anthropic_api_base {
                    validate_base(&url)?;
                    let base = url.trim_end_matches('/');
                    let suffix = if base.ends_with("/v1") {
                        "messages"
                    } else {
                        "v1/messages"
                    };
                    anthropic_endpoint = Some(Url::parse(&format!("{base}/{suffix}"))?);
                }
                (gw.api_base, gw.api_key_env)
            }
            (None, None) if provider == Provider::Anthropic => (
                "https://api.anthropic.com/v1".into(),
                "ANTHROPIC_API_KEY".into(),
            ),
            (None, None) => (OPENAI.to_owned(), OPENAI_KEY.to_owned()),
        };
        let key_env = overrides.api_key_env.clone().unwrap_or(key_env);
        validate_key_env(&key_env)?;
        validate_base(&base)?;
        let endpoint = match (&anthropic_endpoint, provider) {
            (Some(url), Provider::Anthropic) => url.clone(),
            _ => Url::parse(&format!("{}/{suffix}", base.trim_end_matches('/')))?,
        };
        let local = validate_base(endpoint.as_str())?;
        let service = settings.service;
        let official = if provider == Provider::Anthropic {
            "https://api.anthropic.com/v1"
        } else {
            OPENAI
        };
        let anonymous = overrides.api_base.is_some()
            && overrides.api_key_env.is_none()
            && base.trim_end_matches('/') != official;
        ensure!(
            !anonymous || local,
            "a custom --api-base requires --api-key-env NAME"
        );
        let mut key = if anonymous { None } else { variable(&key_env)? };
        if overrides.api_key_env.is_some() {
            ensure!(
                key.as_ref().is_some_and(|k| !k.trim().is_empty()),
                "set {key_env} for --api-key-env"
            );
        }
        if service.is_some() {
            ensure!(
                key.as_ref().is_none_or(|k| !k.trim().is_empty()),
                "empty {key_env}"
            );
        }
        let mut credential = if key.as_ref().is_some_and(|k| !k.is_empty()) {
            format!("{key_env} in environment")
        } else {
            "none".into()
        };
        let google_adc = service.as_ref().is_some_and(Connection::google)
            && key.is_none()
            && crate::account::services::gcloud_path().is_some();
        if google_adc {
            credential = "Google Cloud ADC".into();
        }
        if let Some(selected) = &service
            && selected.keychain
            && !selected.google()
            && selected.name != "chatgpt"
            && key.is_none()
        {
            credential = format!("{} · system credential store", selected.label());
            key = Some(
                crate::account::load(&selected.credential_id()?)
                    .context(MissingCredential(key_env.clone()))?,
            );
        }
        let chatgpt =
            direct && provider == Provider::Responses && settings.chatgpt && key.is_none();
        if service.as_ref().is_some_and(|s| s.name == "chatgpt") {
            ensure!(
                chatgpt,
                "unset OPENAI_API_KEY to use the selected ChatGPT plan"
            );
        }
        let copilot = provider == Provider::Copilot && settings.copilot_login && key.is_none();
        let mut profile = settings.chatgpt_profile.unwrap_or_else(|| "default".into());
        if let Some(id) = saved.and_then(|s| s.profile.as_ref()) {
            ensure!(
                chatgpt && profiles()?.1.contains(id),
                "saved ChatGPT profile unavailable · check /login and endpoint overrides"
            );
            profile = id.clone();
        }
        if chatgpt {
            crate::account::chatgpt::key(&profile)?;
            credential = format!("ChatGPT plan · {profile}");
        }
        if copilot {
            credential = "GitHub Copilot sign-in".into();
        }
        if direct && settings.keychain && key.is_none() && !chatgpt {
            credential = "system credential store".into();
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
            key.is_some() || local || chatgpt || copilot || google_adc,
            MissingCredential(key_env.clone())
        );
        // Match the configured destination, never resolve a URL from a journal.
        // A routed gateway can change protocol without changing its base.
        use sha2::{Digest, Sha256};
        let route_base = routed
            .then(|| Url::parse(&format!("{}/", base.trim_end_matches('/'))))
            .transpose()?;
        let identity = (
            route_base.as_ref().unwrap_or(&endpoint).as_str(),
            routed,
            key_env,
            &credential,
        );
        // Keep existing fingerprints for configurations without additional routes.
        let identity = if accounts.is_empty() && anthropic_endpoint.is_none() {
            serde_json::to_vec(&identity)?
        } else {
            serde_json::to_vec(&(
                identity,
                &accounts,
                anthropic_endpoint.as_ref().map(Url::as_str),
            ))?
        };
        let binding = format!("{:x}", Sha256::digest(identity));
        let catalog_scope =
            crate::model::catalog::scope(&binding, service.as_ref(), provider, &endpoint)?;
        let metadata = crate::model::catalog::lookup(&catalog_scope, &endpoint, &model);
        let (context_window, window_source) = resolve_window(
            settings.context_window,
            settings.model_windows.get(&model),
            metadata.window,
        );
        let compaction = crate::compaction::Settings::resolve(
            settings.compaction.unwrap_or_default(),
            provider.name(),
            &model,
            context_window,
        )
        .with_context(|| format!("invalid compaction in {}", path.display()))?;
        for (name, value) in [
            ("max_cost_usd", settings.max_cost_usd),
            ("retry_budget_s", settings.retry_budget_s),
            ("cache_keepalive_s", settings.cache_keepalive_s),
        ] {
            ensure!(
                value.is_none_or(|v| v >= 0. && v.is_finite()),
                "invalid {name}"
            );
        }
        ensure!(
            settings.request_max_retries.is_none_or(|n| n <= 100)
                && settings.stream_max_retries.is_none_or(|n| n <= 100),
            "request_max_retries and stream_max_retries must be in 0..100"
        );
        ensure!(
            settings.stream_idle_timeout_ms != Some(0),
            "stream_idle_timeout_ms must be positive"
        );
        let options = settings.model_options.get(&model);
        let mut cfg = Self {
            binding,
            catalog_scope,
            accounts,
            anthropic_endpoint,
            parallel_tool_calls: settings.parallel_tool_calls.unwrap_or(true),
            prefetch: service.as_ref().is_none_or(|c| c.models.is_empty())
                && settings.catalog_prefetch.unwrap_or(
                    !local
                        && provider != Provider::Copilot
                        && !google_adc
                        && !chatgpt
                        && !settings.keychain
                        && !service.as_ref().is_some_and(|s| s.keychain),
                ),
            extra: Default::default(),
            max_output_tokens: None,
            credential,
            chatgpt,
            profile,
            service,
            google_adc,
            route_base,
            auto_titles: settings.session_titles.as_deref() == Some("auto"),
            provider,
            steering: match settings.mid_turn_steering {
                None => None,
                Some(Steering::Flag(on)) => Some(on),
                Some(Steering::Mode(mode)) => match mode.as_str() {
                    "auto" => None,
                    "off" => Some(false),
                    "on" => Some(true),
                    _ => anyhow::bail!("invalid mid_turn_steering"),
                },
            },
            progress_updates: settings.progress_updates,
            prompt_cache_key: settings.prompt_cache_key.unwrap_or(true),
            cache_keepalive_s: settings.cache_keepalive_s.unwrap_or(240.),
            cache_keepalive_max: settings.cache_keepalive_max.unwrap_or(200),
            tool_output_max_chars: settings.tool_output_max_chars.unwrap_or(40000),
            max_cost_usd: settings.max_cost_usd,
            request_max_retries: settings.request_max_retries.unwrap_or(4),
            stream_max_retries: settings.stream_max_retries.unwrap_or(5),
            unbounded_connection_retries: settings.unbounded_connection_retries.unwrap_or(true),
            retry_budget_s: settings.retry_budget_s,
            idle_timeout: std::time::Duration::from_millis(
                settings.stream_idle_timeout_ms.unwrap_or(300000),
            ),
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
            stream: chatgpt || settings.stream.unwrap_or(true),
            reasoning_effort: initial_effort(provider, settings.reasoning_effort),
            context_window,
            window_source,
            context_bar: settings.context_bar,
        };
        cfg.options(options)?;
        if let Some(sel) = saved {
            ensure!(
                cfg.service.as_ref().map(Connection::account) == sel.service,
                "saved service conflicts with endpoint override"
            );
            cfg.select(&sel.model)?;
            ensure!(
                cfg.provider.name() == sel.provider,
                "session protocol changed · restore the connection first"
            );
            if let Some(model) = variable("NOVI_MODEL")? {
                cfg.select(&model)?;
            }
        }
        if cfg.metadata.efforts.is_some() || routed || cfg.provider == Provider::Anthropic {
            cfg.fit_effort();
        }
        Ok(cfg)
    }
}

pub fn project_settings(root: &std::path::Path) -> Result<(bool, bool)> {
    let s = raw_settings()?.1;
    Ok((
        s.trusted_projects.iter().any(|p| p == root),
        s.project_skills.unwrap_or(true),
    ))
}

impl Settings {
    fn servers(mut self) -> Result<crate::extensions::Servers> {
        for (name, server) in self.magpie_servers {
            ensure!(
                !self.mcp_servers.contains_key(&name),
                "duplicate MCP server {name:?} in mcp_servers and mcpServers; rename one"
            );
            self.mcp_servers.insert(name, server);
        }
        Ok(self.mcp_servers)
    }
}
pub fn servers() -> Result<crate::extensions::Servers> {
    raw_settings()?.1.servers()
}
pub fn project_extensions() -> Result<(crate::project::SkillMode, Vec<String>)> {
    let s = raw_settings()?.1;
    Ok((s.skill_mode, s.servers()?.into_keys().collect()))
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
pub fn hooks() -> Result<crate::extensions::Hooks> {
    Ok(raw_settings()?.1.hooks)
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
    edit_settings(|data| {
        for (key, value) in pairs {
            if value.is_null() {
                if let Some(map) = data.as_object_mut() {
                    map.remove(*key);
                }
            } else {
                data[*key] = value.clone();
            }
        }
        Ok(())
    })
}
pub(crate) fn edit_settings(edit: impl FnOnce(&mut serde_json::Value) -> Result<()>) -> Result<()> {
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
    edit(&mut data)?;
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
fn connection_label(overrides: &Overrides, selected: Option<&str>) -> Result<String> {
    let (_, s) = overrides.settings()?;
    if let Some(service) = &s.service {
        if let Err(e) = service.check_override() {
            return Ok(format!("{} · {e}", service.label()));
        }
        if service.name == "chatgpt" && env::var_os(OPENAI_KEY).is_some() {
            return Ok("ChatGPT · unset OPENAI_API_KEY before using this plan".into());
        }
    }
    let provider = s.provider.as_deref().unwrap_or("openai-responses");
    let name = selected.map(str::to_owned).unwrap_or(model_name(s.model)?);
    let mut provider = provider;
    let (host, auth) = if provider == "copilot" {
        ("GitHub Copilot".to_owned(), "SDK")
    } else {
        let anth = provider.starts_with("anthropic");
        let endpoint = match &overrides.api_base {
            Some(base) => Some(base.clone()),
            None => variable(if anth {
                "ANTHROPIC_BASE_URL"
            } else {
                "OPENAI_BASE_URL"
            })?,
        };
        let gateway = s.gateway.as_ref().filter(|_| endpoint.is_none());
        if gateway.is_some_and(|g| g.auto_route) {
            provider = route(&name).0.name();
        }
        let anth = provider.starts_with("anthropic");
        let direct = endpoint.is_none() && gateway.is_none();
        let key = overrides
            .api_key_env
            .as_deref()
            .or_else(|| gateway.map(|g| g.api_key_env.as_str()))
            .unwrap_or(if anth {
                "ANTHROPIC_API_KEY"
            } else {
                OPENAI_KEY
            });
        let official = if anth {
            "https://api.anthropic.com/v1"
        } else {
            OPENAI
        };
        let base = endpoint
            .as_deref()
            .or_else(|| {
                gateway.map(|g| {
                    if anth {
                        g.anthropic_api_base.as_deref().unwrap_or(&g.api_base)
                    } else {
                        &g.api_base
                    }
                })
            })
            .unwrap_or(official);
        let host = Url::parse(base)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| "invalid endpoint".into());
        let auth = if overrides.api_base.is_some()
            && overrides.api_key_env.is_none()
            && base.trim_end_matches('/') != official
        {
            if validate_base(base)? {
                "local · anonymous"
            } else {
                "requires --api-key-env"
            }
        } else if validate_key_env(key).is_ok() && env::var_os(key).is_some_and(|s| !s.is_empty()) {
            "API key"
        } else if direct && s.chatgpt && provider == "openai-responses" {
            "ChatGPT plan"
        } else if direct && s.keychain {
            "Keychain"
        } else if let Some(selected) = &s.service {
            if selected.google() {
                "Google Cloud"
            } else if selected.custom.is_some()
                && !selected.keychain
                && validate_base(base).is_ok_and(|local| local)
            {
                "local · anonymous"
            } else if selected.keychain {
                "Keychain"
            } else {
                "no key"
            }
        } else if !direct {
            "gateway"
        } else {
            "no key"
        };
        (host, auth)
    };
    let name = model_label(
        &name,
        overrides
            .effort
            .as_deref()
            .or(s.reasoning_effort.as_deref()),
    );
    Ok(format!("{name} · {provider} · {host} · {auth}"))
}

// A changed model must not inherit the old model's explicit token window.
pub fn save_model(cfg: &Config) -> Result<()> {
    if save_service_options(cfg)? {
        return Ok(());
    }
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

// A resumed preset can be different from the default for new sessions.
// Update just its record and never activate a different preset implicitly.
fn save_service_options(cfg: &Config) -> Result<bool> {
    let mut user = raw_settings()?.1;
    let Some(service) = cfg.service.as_ref() else {
        // The active session can still use the base connection after /login.
        return Ok(user.service.is_some());
    };
    let id = service.account();
    let active = user.service.as_ref().is_some_and(|s| s.account() == id);
    let selected = if active {
        user.service.as_mut()
    } else {
        user.connections.get_mut(&id)
    };
    let selected = selected
        .filter(|s| s.account() == id)
        .context("service no longer configured · /new to reload")?;
    ensure!(
        selected.credential_id()? == service.credential_id()?,
        "connection changed · /new to reload"
    );
    if !selected.models.is_empty() && !selected.models.contains(&cfg.model) {
        selected.models.push(cfg.model.clone());
    }
    selected.model = cfg.model.clone();
    selected.reasoning_effort = Some(
        cfg.reasoning_effort
            .clone()
            .unwrap_or_else(|| "default".into()),
    );
    if active {
        save_preference("service", serde_json::to_value(selected)?)?;
    } else {
        save_preference("connections", serde_json::to_value(user.connections)?)?;
    }
    Ok(true)
}

pub fn save_effort(cfg: &Config) -> Result<()> {
    if save_service_options(cfg)? {
        return Ok(());
    }
    let effort = &cfg.reasoning_effort;
    let mut values = vec![("reasoning_effort", serde_json::json!(effort))];
    let path = crate::session::home()?.join("config.json");
    let mut opts = crate::session::read(&path)?
        .map(|b| serde_json::from_slice::<serde_json::Value>(&b))
        .transpose()?
        .unwrap_or_default()["model_options"]
        .take();
    opts[&cfg.model]["reasoning_effort"] = effort.as_deref().unwrap_or("default").into();
    values.push(("model_options", opts));
    save_preferences(&values)
}
