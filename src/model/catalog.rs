//! Cache public metadata by connection, credential source and active protocol.
use super::*;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Metadata {
    pub window: Option<u64>,
    #[serde(default)]
    pub output_limit: Option<u64>,
    #[serde(default)]
    pub efforts: Option<Vec<String>>,
    pub image_max_bytes: Option<usize>,
    input: Option<f64>,
    cached: Option<f64>,
    write: Option<f64>,
    output: Option<f64>,
}
impl Metadata {
    fn parse(row: &Value) -> Self {
        let number = |v: &Value| {
            v.as_f64()
                .or_else(|| v.as_str()?.parse().ok())
                .filter(|v| *v >= 0. && v.is_finite())
        };
        let price = |field: &str, per_token: &str| {
            number(&row["cost"][field])
                .map(|p| p / 1e6)
                .or_else(|| number(&row["pricing"][per_token]))
        };
        Self {
            output_limit: row["limit"]["output"]
                .as_u64()
                .filter(|n| (1..=100_000_000).contains(n)),
            efforts: [
                "reasoning_efforts",
                "supported_reasoning_efforts",
                "supported_reasoning_levels",
                "efforts",
            ]
            .iter()
            .find_map(|key| row[*key].as_array())
            .or_else(|| {
                row["reasoning_options"]
                    .as_array()?
                    .iter()
                    .find(|option| option["type"] == "effort")?["values"]
                    .as_array()
            })
            .and_then(|levels| {
                let found: Vec<_> = crate::config::EFFORTS
                    .iter()
                    .filter(|e| {
                        levels
                            .iter()
                            .any(|v| v.as_str().or_else(|| v["effort"].as_str()) == Some(**e))
                    })
                    .map(|e| e.to_string())
                    .collect();
                (levels.is_empty() || !found.is_empty()).then_some(found)
            }),
            image_max_bytes: row["image_max_bytes"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n > 0),
            window: [
                &row["context_window"],
                &row["context_length"],
                &row["limit"]["context"],
                &row["context"],
            ]
            .into_iter()
            .find_map(|v| v.as_u64().filter(|n| *n > 0)),
            input: price("input", "prompt"),
            write: price("cache_write", "input_cache_write"),
            cached: price("cache_read", "input_cache_read"),
            output: price("output", "completion"),
        }
    }
    pub(super) fn cache_rates(&self) -> Option<(f64, f64)> {
        Some((self.cached?, self.write.or(self.input)?))
    }
    pub fn cost(&self, usage: &Value) -> Option<f64> {
        let input = usage["input_tokens"].as_u64()?;
        let cached = usage["input_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or_default();
        let output = usage["output_tokens"].as_u64()?;
        let written = usage["input_tokens_details"]["cache_write_tokens"]
            .as_u64()
            .unwrap_or_default();
        let cost = input.checked_sub(cached)?.checked_sub(written)? as f64 * self.input?
            + written as f64 * self.write.or(self.input)?
            + cached as f64 * self.cached.or(self.input)?
            + output as f64 * self.output?;
        (cost.is_finite() && cost >= 0.).then_some(cost)
    }
}
// A binding includes the credential source and routing configuration, not
// the secret. Routed connections can reach more than one protocol/endpoint.
pub fn scope(
    binding: &str,
    service: Option<&crate::account::services::Connection>,
    provider: Provider,
    endpoint: &reqwest::Url,
) -> Result<String> {
    use sha2::{Digest, Sha256};
    let identity = serde_json::to_vec(&(
        binding,
        service.map(|s| s.account()),
        provider.name(),
        endpoint.as_str(),
    ))?;
    Ok(format!("{:x}", Sha256::digest(identity)))
}
fn path(scope: &str) -> Result<PathBuf> {
    Ok(crate::session::home()?.join(format!("models-{scope}.json")))
}
pub fn cached(cfg: &Config) -> Option<BTreeMap<String, Metadata>> {
    read_cache(&cfg.catalog_scope, false)
}
pub fn available(cfg: &Config) -> Option<BTreeMap<String, Metadata>> {
    read_cache(&cfg.catalog_scope, true)
}
fn read_cache(scope: &str, stale: bool) -> Option<BTreeMap<String, Metadata>> {
    let file = path(scope).ok()?;
    let meta = file.symlink_metadata().ok()?;
    if !meta.is_file()
        || meta.len() > 8_000_000
        || !stale && meta.modified().ok()?.elapsed().ok()?.as_secs() > 86400
    {
        return None;
    }
    serde_json::from_slice(&crate::session::read(&file).ok()??).ok()
}
pub fn lookup(scope: &str, endpoint: &reqwest::Url, name: &str) -> Metadata {
    // Selected public windows and provider effort lists from FreeHand model-metadata.json (models.dev).
    static DATA: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("capabilities.json")).unwrap_or_default()
    });
    let mut row = read_cache(scope, true)
        .and_then(|mut models| models.remove(name))
        .unwrap_or_default();
    let slug = name.rsplit('/').next().unwrap_or(name);
    if let Some(catalog) = public() {
        if let Some(meta) = endpoint
            .host_str()
            .and_then(|h| catalog.providers.get(h))
            .and_then(|entries| entries.get(name).or_else(|| entries.get(slug)))
        {
            row.window = row.window.or(meta.window);
            row.output_limit = row.output_limit.or(meta.output_limit);
            if row.efforts.is_none() {
                row.efforts.clone_from(&meta.efforts);
            }
            if row.input.is_none() && row.output.is_none() {
                row.input = meta.input;
                row.output = meta.output;
                row.cached = meta.cached;
                row.write = meta.write;
            }
        }
        row.window = row.window.or_else(|| {
            catalog
                .windows
                .get(name)
                .or_else(|| catalog.windows.get(slug))
                .copied()
        });
    }
    row.window = row
        .window
        .or_else(|| DATA["windows"][name].as_u64())
        .or_else(|| DATA["windows"][slug].as_u64());
    if row.efforts.is_none()
        && let Some(host) = endpoint.host_str()
        && let Some(list) = DATA["efforts"][host][name].as_str()
    {
        row.efforts = Some(list.split_whitespace().map(str::to_owned).collect());
    }
    row
}
pub fn store(cfg: &Config, value: Value) -> Result<Vec<String>> {
    let mut models = BTreeMap::new();
    for row in value["data"].as_array().context("missing model list")? {
        if let Some(id) = row["id"].as_str()
            && !id.is_empty()
            && id.len() <= 256
            && !id.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            models.insert(id.to_owned(), Metadata::parse(row));
        }
    }
    ensure!(!models.is_empty(), "no models available");
    let file = path(&cfg.catalog_scope)?;
    crate::session::write(&file, &serde_json::to_vec(&models)?)?;
    Ok(models.into_keys().collect())
}

// Public suggestions are kept apart from authenticated model lists. Never use
// this file to decide which models the current account can access.
#[derive(Default, Serialize, Deserialize)]
struct PublicCatalog {
    providers: BTreeMap<String, BTreeMap<String, Metadata>>,
    windows: BTreeMap<String, u64>,
}
fn public_path() -> Result<PathBuf> {
    Ok(crate::session::home()?.join("model-catalog.json"))
}
fn public() -> Option<&'static PublicCatalog> {
    static DATA: std::sync::OnceLock<Option<PublicCatalog>> = std::sync::OnceLock::new();
    DATA.get_or_init(|| {
        let path = public_path().ok()?;
        if path.symlink_metadata().ok()?.len() > 32_000_000 {
            return None;
        }
        serde_json::from_slice(&crate::session::read(&path).ok()??).ok()
    })
    .as_ref()
}
impl PublicCatalog {
    fn parse(raw: &Value) -> Self {
        let mut catalog = Self::default();
        for (provider, service) in raw.as_object().into_iter().flatten() {
            let Some(models) = service["models"].as_object() else {
                continue;
            };
            let host = service["api"]
                .as_str()
                .and_then(|s| reqwest::Url::parse(s).ok())
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_else(|| {
                    match provider.as_str() {
                        "openai" => "api.openai.com",
                        "anthropic" => "api.anthropic.com",
                        "google" => "generativelanguage.googleapis.com",
                        "mistral" => "api.mistral.ai",
                        "deepseek" => "api.deepseek.com",
                        "groq" => "api.groq.com",
                        "xai" => "api.x.ai",
                        other => other,
                    }
                    .to_owned()
                });
            for (id, row) in models {
                if id.is_empty()
                    || id.len() > 256
                    || id.chars().any(|c| c.is_control() || c.is_whitespace())
                    || !row.is_object()
                {
                    continue;
                }
                let mut data = Metadata::parse(row);
                data.window = data.window.filter(|&n| n <= 100_000_000);
                if data.efforts.is_none()
                    && (row["reasoning"] == false
                        || row["reasoning_options"]
                            .as_array()
                            .is_some_and(Vec::is_empty))
                {
                    data.efforts = Some(vec![]);
                }
                if row["reasoning_options"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v["type"] == "toggle"))
                {
                    let levels = data.efforts.get_or_insert_with(|| vec!["high".into()]);
                    if !levels.iter().any(|s| s == "none") {
                        levels.insert(0, "none".into());
                    }
                }
                if let Some(window) = data.window {
                    catalog
                        .windows
                        .entry(id.clone())
                        .and_modify(|w| *w = (*w).min(window))
                        .or_insert(window);
                }
                if data.window.is_some()
                    || data.efforts.is_some()
                    || data.output_limit.is_some()
                    || data.input.is_some() && data.output.is_some()
                {
                    catalog
                        .providers
                        .entry(host.clone())
                        .or_default()
                        .insert(id.clone(), data);
                }
            }
        }
        // A bare model name must never mask an exact catalog ID. Use the
        // smallest window if more than one namespace publishes an alias.
        let mut aliases = BTreeMap::<String, u64>::new();
        for (name, &window) in &catalog.windows {
            if let Some((_, bare)) = name.rsplit_once('/')
                && !bare.is_empty()
                && !catalog.windows.contains_key(bare)
            {
                aliases
                    .entry(bare.to_owned())
                    .and_modify(|w| *w = (*w).min(window))
                    .or_insert(window);
            }
        }
        catalog.windows.extend(aliases);
        catalog
    }
}
pub async fn sync(url: &str) -> Result<usize> {
    crate::config::validate_base(url)?;
    let mut response = Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .get(url)
        .send()
        .await?
        .error_for_status()?;
    ensure!(response.status().is_success(), "catalog redirect refused");
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            data.len() + chunk.len() <= 32_000_000,
            "catalog exceeds 32 MB"
        );
        data.extend_from_slice(&chunk);
    }
    let catalog =
        PublicCatalog::parse(&serde_json::from_slice(&data).context("invalid public catalog")?);
    let count = catalog.providers.values().map(BTreeMap::len).sum();
    ensure!(
        count > 0,
        "no usable model entries; previous catalog retained"
    );
    let encoded = serde_json::to_vec(&catalog)?;
    ensure!(
        encoded.len() <= 32_000_000,
        "processed catalog exceeds 32 MB"
    );
    crate::session::write(&public_path()?, &encoded)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn known_model_window_without_service_data() {
        let data: Value = serde_json::from_str(include_str!("capabilities.json")).unwrap();
        assert_eq!(data["windows"]["gpt-4o"], 128000);
        assert!(data["efforts"]["api.openai.com"].is_object());
    }
    #[test]
    fn explicit_units_and_cached_price() {
        let metadata = Metadata::parse(
            &json!({"context_length":1234,"cost":{"input":2,"cache_read":1,"output":10}}),
        );
        assert_eq!(metadata.window, Some(1234));
        let usage = json!({"input_tokens":1000,"input_tokens_details":{"cached_tokens":100},"output_tokens":10});
        assert!((metadata.cost(&usage).unwrap() - 0.002).abs() < 1e-10);
        assert_eq!(Metadata::default().cost(&usage), None);
    }
}
