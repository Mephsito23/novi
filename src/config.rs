use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde::Deserialize;
use std::{env, fs, io::ErrorKind, num::NonZeroU64, path::PathBuf};

const OPENAI: &str = "https://api.openai.com/v1";
const OPENAI_KEY: &str = "OPENAI_API_KEY";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    provider: Option<String>,
    model: Option<String>,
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

pub struct Config {
    pub endpoint: Url,
    pub key: Option<String>,
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub context_window: Option<NonZeroU64>,
}

fn variable(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(_) => anyhow::bail!("{name} must be UTF-8"),
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let home = env::var_os("HOME").context("HOME is required")?;
        let path = PathBuf::from(home).join(".novi/config.json");
        let settings = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Settings>(&bytes)
                .with_context(|| format!("invalid {}", path.display()))?,
            Err(e) if e.kind() == ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        ensure!(
            matches!(
                settings.provider.as_deref(),
                None | Some("openai-responses")
            ),
            "only provider openai-responses is supported"
        );
        let model = variable("NOVI_MODEL")?
            .or(settings.model)
            .unwrap_or_else(|| "gpt-6-astra".into());
        ensure!(!model.trim().is_empty(), "empty model name");
        if let Some(effort) = &settings.reasoning_effort {
            ensure!(!effort.trim().is_empty(), "empty reasoning_effort");
        }
        // An endpoint override must never carry the configured gateway's credential to another host.
        let (base, key_env) = match (variable("OPENAI_BASE_URL")?, settings.gateway) {
            (Some(base), _) => (base, OPENAI_KEY.to_owned()),
            (None, Some(gw)) => (gw.api_base, gw.api_key_env),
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
        let endpoint = Url::parse(&format!("{}/responses", base.trim_end_matches('/')))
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
        let key = variable(&key_env)?.filter(|k| !k.trim().is_empty());
        ensure!(
            key.is_some() || local,
            "set {key_env} for the Responses API"
        );
        Ok(Self {
            endpoint,
            key,
            model,
            reasoning_effort: settings.reasoning_effort,
            context_window: settings.context_window,
        })
    }
}
