//! Third-party presets adapted from FreeHand's session.SERVICES. The endpoint
//! and key variable come from the bundled table, never from a menu label.
use crate::{config, tui};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env};

#[derive(Deserialize)]
pub struct Preset {
    label: String,
    pub provider: String,
    api_base: String,
    api_key_env: Option<String>,
    pub(crate) model: Option<String>,
    #[serde(default)]
    deployment: bool,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Custom {
    pub api_base: String,
    pub provider: String,
    #[serde(default)]
    pub auto_route: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accounts: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic_api_base: Option<String>,
}
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<Custom>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    pub name: String,
    pub model: String,
    #[serde(default)]
    location: String,
    #[serde(default)]
    pub keychain: bool,
    pub reasoning_effort: Option<String>,
}
fn presets() -> Result<BTreeMap<String, Preset>> {
    Ok(serde_json::from_str(include_str!("services.json"))?)
}
pub(crate) fn preset(name: &str) -> Result<Preset> {
    let (label, provider, base, key, model) = match name {
        "openai" | "chatgpt" => (
            if name == "openai" {
                "OpenAI"
            } else {
                "ChatGPT"
            },
            "openai-responses",
            "https://api.openai.com/v1",
            "OPENAI_API_KEY",
            config::DEFAULT_MODEL,
        ),
        "anthropic" => (
            "Anthropic",
            "anthropic",
            "https://api.anthropic.com/v1",
            "ANTHROPIC_API_KEY",
            "claude-opus-5-5",
        ),
        _ => {
            return presets()?
                .remove(name)
                .context("unknown service · /login lists supported services");
        }
    };
    Ok(Preset {
        label: label.into(),
        provider: provider.into(),
        api_base: base.into(),
        api_key_env: Some(key.into()),
        model: Some(model.into()),
        deployment: false,
    })
}

pub fn validate_alias(alias: &str) -> Result<()> {
    ensure!(
        (1..=40).contains(&alias.len())
            && alias
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
        "use 1–40 letters, digits, - or _ for a connection name"
    );
    Ok(())
}
fn validate_model(model: &str) -> Result<()> {
    ensure!(
        !model.is_empty()
            && model.len() <= 256
            && !model.chars().any(|c| c.is_control() || c.is_whitespace()),
        "invalid service model"
    );
    Ok(())
}
fn check_endpoint(provider: &str) -> Result<()> {
    let var = if provider == "anthropic" {
        "ANTHROPIC_BASE_URL"
    } else {
        "OPENAI_BASE_URL"
    };
    ensure!(
        env::var_os(var).is_none(),
        "unset {var} before selecting a service"
    );
    Ok(())
}

impl Preset {
    pub fn key_env(&self) -> &str {
        self.api_key_env
            .as_deref()
            .unwrap_or("GOOGLE_OAUTH_ACCESS_TOKEN")
    }
    fn field(&self) -> Option<(&'static str, &'static str)> {
        [
            ("region", "AWS region, e.g. us-east-1"),
            ("resource", "Azure resource name"),
            ("project", "Google Cloud project ID"),
        ]
        .into_iter()
        .find(|(key, _)| self.api_base.contains(&format!("{{{key}}}")))
    }
    pub(crate) fn address(&self, value: &str) -> Result<String> {
        let Some((field, _)) = self.field() else {
            ensure!(value.is_empty(), "unexpected service location");
            return Ok(self.api_base.clone());
        };
        let valid = value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            && !value.starts_with('-')
            && !value.ends_with('-');
        ensure!(
            valid
                && match field {
                    "project" =>
                        (6..=30).contains(&value.len())
                            && value.starts_with(|c: char| c.is_ascii_lowercase()),
                    "resource" => (1..=64).contains(&value.len()),
                    "region" => {
                        let mut parts = value.split('-');
                        let cc = parts.next().unwrap_or_default();
                        let number = parts.next_back().unwrap_or_default();
                        let letters =
                            |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase());
                        cc.len() == 2
                            && letters(cc)
                            && parts.clone().next().is_some()
                            && parts.all(letters)
                            && (1..=2).contains(&number.len())
                            && number.bytes().all(|b| b.is_ascii_digit())
                    }
                    _ => false,
                },
            "invalid service {field}"
        );
        Ok(self.api_base.replace(&format!("{{{field}}}"), value))
    }
}
impl Connection {
    pub fn resolve(&self) -> Result<(Preset, String)> {
        if !self.alias.is_empty() {
            validate_alias(&self.alias)?;
        }
        let mut spec = if let Some(custom) = &self.custom {
            ensure!(
                self.name == "gateway" && !self.alias.is_empty() && self.location.is_empty(),
                "invalid gateway connection"
            );
            ensure!(
                matches!(
                    custom.provider.as_str(),
                    "openai-responses" | "openai-chat" | "anthropic"
                ),
                "invalid gateway protocol"
            );
            config::validate_base(&custom.api_base)?;
            Preset {
                label: self.label(),
                provider: custom.provider.clone(),
                api_base: custom.api_base.clone(),
                api_key_env: Some(
                    self.key_env
                        .clone()
                        .context("gateway needs a key variable")?,
                ),
                model: None,
                deployment: false,
            }
        } else {
            preset(&self.name)?
        };
        if let Some(key) = &self.key_env {
            ensure!(
                !self.google() && self.name != "chatgpt",
                "unexpected key variable"
            );
            config::validate_key_env(key)?;
            spec.api_key_env = Some(key.clone());
        }
        let base = spec.address(&self.location)?;
        validate_model(&self.model)?;
        for model in &self.models {
            validate_model(model)?;
        }
        Ok((spec, base))
    }
    pub fn account(&self) -> String {
        if self.alias.is_empty() {
            format!("service/{}/{}", self.name, self.location)
        } else {
            format!("profile/{}/{}", self.name, self.alias)
        }
    }
    pub fn credential_id(&self) -> Result<String> {
        if self.custom.is_some() || !self.alias.is_empty() || self.key_env.is_some() {
            use sha2::{Digest, Sha256};
            let (spec, base) = self.resolve()?;
            let scope = if let Some(anth) = self
                .custom
                .as_ref()
                .and_then(|c| c.anthropic_api_base.as_ref())
            {
                config::validate_base(anth)?;
                serde_json::to_vec(&(self.account(), base, spec.key_env(), anth))?
            } else {
                serde_json::to_vec(&(self.account(), base, spec.key_env()))?
            };
            return Ok(format!("connection/{:x}", Sha256::digest(scope)));
        }
        Ok(if matches!(self.name.as_str(), "openai" | "anthropic") {
            self.name.clone()
        } else {
            self.account()
        })
    }
    pub fn label(&self) -> String {
        let name = if self.name == "gateway" {
            "Gateway"
        } else {
            &self.name
        };
        let qualifier = if self.alias.is_empty() {
            &self.location
        } else {
            &self.alias
        };
        format!("{name} {qualifier}").trim_end().to_owned()
    }
    pub fn chatgpt(alias: &str) -> Result<Self> {
        let name = "chatgpt";
        let mut c = Self {
            name: name.to_owned(),
            alias: alias.into(),
            model: preset(name)?.model.context("missing default model")?,
            ..Default::default()
        };
        if let Some(prev) = config::find_connection(&c.account())? {
            c = prev;
        }
        c.check_override()?;
        Ok(c)
    }
    pub fn check_override(&self) -> Result<()> {
        let provider = self.resolve()?.0.provider;
        check_endpoint(&provider)?;
        if self.custom.as_ref().is_some_and(|g| g.auto_route) {
            check_endpoint("anthropic")?;
        }
        Ok(())
    }
    pub fn google(&self) -> bool {
        matches!(self.name.as_str(), "vertex" | "vertex-claude")
    }
}

async fn ask(title: &str, hint: &str, default: &str) -> Result<String> {
    Ok(tui::ask(title, hint, default)
        .await?
        .context("cancelled")?
        .trim()
        .to_owned())
}

async fn gateway(alias: &str, key: Option<&str>) -> Result<Connection> {
    let alias = if alias.is_empty() {
        ask("Gateway name", "A local name for this connection", "").await?
    } else {
        alias.to_owned()
    };
    validate_alias(&alias)?;
    let mut c = Connection {
        name: "gateway".into(),
        alias,
        ..Default::default()
    };
    let previous = config::find_connection(&c.account())?;
    let old = previous.as_ref().and_then(|p| p.custom.as_ref());
    let base = ask(
        "Gateway URL",
        "HTTPS or HTTP on localhost · no credentials or query",
        old.map_or("", |g| &g.api_base),
    )
    .await?;
    config::validate_base(&base)?;
    let protocols = [
        ("openai-responses", "OpenAI Responses"),
        ("openai-chat", "Chat Completions"),
        ("anthropic", "Anthropic Messages"),
        ("auto", "Route by model name"),
    ];
    let protocol = tui::fixed_pick(
        "Gateway protocol",
        "How novi sends requests",
        protocols
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
        old.map_or("openai-responses", |g| {
            if g.auto_route { "auto" } else { &g.provider }
        }),
    )
    .await?
    .context("cancelled")?;
    let auto_route = protocol == "auto";
    c.custom = Some(Custom {
        api_base: base,
        provider: if auto_route {
            "openai-responses".into()
        } else {
            protocol
        },
        auto_route,
        accounts: old.map(|g| g.accounts.clone()).unwrap_or_default(),
        anthropic_api_base: old.and_then(|g| g.anthropic_api_base.clone()),
    });
    let key = match key {
        Some(key) => key.to_owned(),
        None => {
            ask(
                "Key variable",
                "Variable NAME only · never paste a secret here",
                previous
                    .as_ref()
                    .and_then(|c| c.key_env.as_deref())
                    .unwrap_or("GATEWAY_API_KEY"),
            )
            .await?
        }
    };
    config::validate_key_env(&key)?;
    c.key_env = Some(key);
    let offered = previous
        .as_ref()
        .map(|p| {
            std::iter::once(&p.model)
                .chain(p.models.iter().filter(|m| *m != &p.model))
                .cloned()
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let models = ask(
        "Default model",
        "First model is the default · separate additional IDs with commas",
        &offered,
    )
    .await?;
    c.models = models.split(',').map(|s| s.trim().to_owned()).collect();
    c.model = c.models[0].clone();
    if let Some(last) = previous
        && last.model == c.model
    {
        c.reasoning_effort = last.reasoning_effort;
    }
    Ok(c)
}

pub async fn select(c: Connection) -> Result<()> {
    c.check_override()?;
    let (spec, base) = c.resolve()?;
    let key = spec.key_env();
    let source = match env::var_os(key) {
        Some(v) if v.to_str().is_some_and(|s| !s.trim().is_empty()) => key,
        Some(_) => anyhow::bail!("invalid {key}"),
        None if c.keychain => "system credential store",
        None if c.google() => {
            google_credentials()?;
            "Google Cloud ADC"
        }
        None if config::validate_base(&base)? => "no key (localhost)",
        _ => anyhow::bail!("set {key} before switching connections"),
    };
    ensure!(
        tui::confirm(format!(
            "Use saved connection {} at {base} for new sessions?\n{} · {} · {source} [y/N]",
            c.label(),
            spec.provider,
            c.model
        ))
        .await?,
        "cancelled"
    );
    if c.keychain && env::var_os(key).is_none() {
        ensure!(
            !super::load(&c.credential_id()?)?.trim().is_empty(),
            "empty credential"
        );
    }
    config::switch_service(Some(&c), None, &[])?;
    tui::line!("  {} selected · /new for a fresh conversation", c.label());
    Ok(())
}

pub async fn disconnect(c: Connection) -> Result<()> {
    let (spec, base) = c.resolve()?;
    let remove = if c.keychain {
        " and delete its saved system credential"
    } else {
        ""
    };
    ensure!(
        tui::confirm(format!(
            "Disconnect {} at {base}{remove}? Environment variables stay set. [y/N]",
            c.label()
        ))
        .await?,
        "cancelled"
    );
    if c.keychain {
        super::remove_key(&c.credential_id()?)?;
    }
    config::switch_service(None, Some(&c.account()), &[])?;
    tui::line!("  {} disconnected · use /new to reload", spec.label);
    Ok(())
}

pub async fn change(name: &str, alias: &str, key_env: Option<&str>) -> Result<()> {
    let chosen;
    let name = if name == "other" {
        let rows = presets()?
            .into_iter()
            .map(|(id, s)| (id, s.label))
            .collect();
        chosen = tui::pick(
            "Other services",
            "Select the service for new sessions",
            rows,
            "",
        )
        .await?
        .context("cancelled")?;
        &chosen
    } else {
        name
    };
    let mut c = if name == "gateway" {
        gateway(alias, key_env).await?
    } else {
        let spec = preset(name)?;
        check_endpoint(&spec.provider)?;
        let prev = config::connection()?.filter(|c| c.name == name && c.alias == alias);
        let mut c = Connection {
            name: name.into(),
            alias: alias.into(),
            model: spec.model.clone().unwrap_or_default(),
            key_env: key_env.map(str::to_string),
            ..Default::default()
        };
        if let Some((field, prompt)) = spec.field() {
            let offered = match field {
                "project" => env::var("GOOGLE_CLOUD_PROJECT")
                    .or_else(|_| env::var("GCLOUD_PROJECT"))
                    .ok(),
                "region" => env::var("AWS_REGION").ok(),
                _ => None,
            };
            c.location = ask(
                &spec.label,
                prompt,
                prev.as_ref()
                    .map(|c| c.location.as_str())
                    .or(offered.as_deref())
                    .unwrap_or_default(),
            )
            .await?;
            spec.address(&c.location)?;
        }
        if let Some(old) = config::find_connection(&c.account())?
            && old.location == c.location
        {
            c.model = old.model;
            c.reasoning_effort = old.reasoning_effort;
            c.key_env = c.key_env.or(old.key_env);
        }
        if spec.deployment {
            c.model = ask(&spec.label, "Deployment name", &c.model).await?;
        }
        c
    };
    c.check_override()?;
    let (spec, base) = c.resolve()?;
    let key = spec.key_env();
    let local = config::validate_base(&base)?;
    let mut save_existing = false;
    let source = if let Some(value) = env::var_os(key) {
        ensure!(
            value.to_str().is_some_and(|v| !v.trim().is_empty()),
            "invalid {key}"
        );
        if matches!(name, "openai" | "anthropic") && alias.is_empty() && key_env.is_none() {
            c.keychain = true;
            save_existing = true;
        }
        key
    } else if c.google() {
        google_credentials()?;
        "Google Cloud application-default credentials"
    } else {
        if local {
            let action = tui::fixed_pick(
                "Local authentication",
                "No key variable set",
                vec![
                    ("none".into(), "No key".into()),
                    ("save".into(), "Enter a key in a masked field".into()),
                ],
                "none",
            )
            .await?
            .context("cancelled")?;
            c.keychain = action == "save";
        } else {
            c.keychain = true;
        }
        if c.keychain {
            "a new key (save or replace in system credential store)"
        } else {
            "no key (localhost)"
        }
    };
    let source = if save_existing {
        format!("{key} · save or replace in system credential store")
    } else {
        source.into()
    };
    let model = env::var("NOVI_MODEL").unwrap_or_else(|_| c.model.clone());
    ensure!(
        tui::confirm(format!(
            "Use {} for new sessions?\n{base} · {} · {}\nCredential: {source} [y/N]",
            c.label(),
            spec.provider,
            crate::style::single(&model)
        ))
        .await?,
        "cancelled"
    );
    if c.keychain {
        let value = if save_existing {
            env::var(key)?
        } else {
            tui::secret(&format!("{} API key", spec.label))
                .await?
                .context("cancelled")?
        };
        ensure!(!value.trim().is_empty(), "empty credential");
        super::entry(&c.credential_id()?)?.set_secret(value.trim().as_bytes())?;
    }
    config::switch_service(Some(&c), None, &[])?;
    tui::line!(
        "  {} connected · /new applies it to a fresh conversation",
        spec.label
    );
    Ok(())
}

fn google_credentials() -> Result<()> {
    gcloud_path()
        .context("set GOOGLE_OAUTH_ACCESS_TOKEN or NOVI_GCLOUD to an absolute gcloud executable")?;
    if let Some(path) = env::var_os("GOOGLE_APPLICATION_CREDENTIALS") {
        let path = std::path::Path::new(&path);
        ensure!(
            path.is_absolute() && path.is_file(),
            "GOOGLE_APPLICATION_CREDENTIALS must name an existing absolute file"
        );
    } else {
        let dir = match env::var_os("CLOUDSDK_CONFIG") {
            Some(path) => std::path::PathBuf::from(path),
            None if cfg!(windows) => {
                std::path::PathBuf::from(env::var_os("APPDATA").context("missing APPDATA")?)
                    .join("gcloud")
            }
            None => crate::platform::home()?.join(".config/gcloud"),
        };
        ensure!(
            dir.is_absolute() && dir.join("application_default_credentials.json").is_file(),
            "No Application Default Credentials · run gcloud auth application-default login"
        );
    }
    Ok(())
}
pub fn gcloud_path() -> Option<std::path::PathBuf> {
    if let Some(path) = env::var_os("NOVI_GCLOUD") {
        let path = std::path::PathBuf::from(path);
        return (path.is_absolute() && path.is_file()).then_some(path);
    }
    [
        "/usr/bin/gcloud",
        "/usr/local/bin/gcloud",
        "/opt/homebrew/bin/gcloud",
        "/opt/google-cloud-sdk/bin/gcloud",
    ]
    .into_iter()
    .map(std::path::PathBuf::from)
    .find(|p| p.is_file())
}
pub async fn google_token() -> Result<String> {
    use std::{process::Stdio, time::Duration};
    use tokio::io::AsyncReadExt;
    google_credentials()?;
    let program = gcloud_path().context("missing NOVI_GCLOUD")?;
    let mut child = crate::bash::ProcessGroup::spawn(
        tokio::process::Command::new(program)
            .args([
                "auth",
                "application-default",
                "print-access-token",
                "--quiet",
            ])
            .current_dir(crate::session::home()?)
            .env_clear()
            .envs(env::vars_os().filter(|(k, _)| {
                matches!(
                    k.to_str(),
                    Some(
                        "PATH"
                            | "HOME"
                            | "APPDATA"
                            | "GOOGLE_APPLICATION_CREDENTIALS"
                            | "CLOUDSDK_CONFIG"
                    )
                )
            }))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )?;
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut token = String::new();
        child
            .0
            .stdout
            .take()
            .context("gcloud output missing")?
            .take(16385)
            .read_to_string(&mut token)
            .await?;
        ensure!(
            token.len() <= 16384 && child.0.wait().await?.success(),
            "Google sign-in failed"
        );
        let value = token.trim();
        ensure!(
            !value.is_empty() && !value.chars().any(|c| c.is_control() || c.is_whitespace()),
            "invalid Google access token"
        );
        Ok(value.to_owned())
    })
    .await
    .context("Google sign-in timed out")?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gateway_secret_is_scoped_to_alias_target_and_source() {
        let gateway = |alias: &str, url: &str, key: &str| Connection {
            name: "gateway".into(),
            alias: alias.into(),
            model: "demo".into(),
            key_env: Some(key.into()),
            custom: Some(Custom {
                api_base: url.into(),
                provider: "openai-responses".into(),
                auto_route: false,
                accounts: BTreeMap::new(),
                anthropic_api_base: None,
            }),
            ..Default::default()
        };
        let base = "https://example.org/v1";
        let id = gateway("home", base, "KEY").credential_id().unwrap();
        for c in [
            gateway("office", base, "KEY"),
            gateway("home", "https://example.org/v2", "KEY"),
            gateway("home", base, "NEW_KEY"),
        ] {
            assert_ne!(id, c.credential_id().unwrap());
        }
        for url in [
            "http://example.org",
            "https://key@example.org",
            "https://example.org?key=foo",
            "https://example.org/#x",
            "https://example.org/\n",
        ] {
            assert!(gateway("home", url, "KEY").resolve().is_err());
        }
        assert!(gateway("../x", base, "KEY").resolve().is_err());
        assert!(gateway("home", base, "KEY=secret").resolve().is_err());
        assert!(
            gateway("home", "http://127.0.0.1:9001/v1", "KEY")
                .resolve()
                .is_ok()
        );
    }
    #[test]
    fn all_presets_have_fixed_https_destinations() {
        let presets = presets().unwrap();
        assert_eq!(presets.len(), 21);
        for (name, spec) in presets {
            let place = match spec.field().map(|f| f.0) {
                Some("project") => "demo-project",
                Some("region") => "us-east-1",
                Some("resource") => "example",
                _ => "",
            };
            let url = reqwest::Url::parse(&spec.address(place).unwrap()).unwrap();
            assert_eq!(url.scheme(), "https", "{name}");
            assert!(
                url.host_str().is_some()
                    && url.username().is_empty()
                    && url.query().is_none()
                    && url.fragment().is_none()
            );
            for bad in [
                "example.test/",
                "example@host",
                "us-east-1?key=x",
                "../escape",
                "anything#frag",
                "a\\b",
                "a%2fb",
            ] {
                assert!(spec.address(bad).is_err(), "{name} {bad}");
            }
        }
    }
}
