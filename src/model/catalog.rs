//! Cache only public model metadata, keyed by API and endpoint (never the key).
use super::*;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Metadata {
    pub window: Option<u64>,
    #[serde(default)]
    pub efforts: Option<Vec<String>>,
    pub image_max_bytes: Option<usize>,
    input: Option<f64>,
    cached: Option<f64>,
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
            efforts: [
                "reasoning_efforts",
                "supported_reasoning_efforts",
                "supported_reasoning_levels",
                "efforts",
            ]
            .iter()
            .find_map(|key| row[*key].as_array())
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
            cached: price("cache_read", "input_cache_read"),
            output: price("output", "completion"),
        }
    }
    pub fn cost(&self, usage: &Value) -> Option<f64> {
        let input = usage["input_tokens"].as_u64()?;
        let cached = usage["input_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or_default();
        let output = usage["output_tokens"].as_u64()?;
        let cost = input.checked_sub(cached)? as f64 * self.input?
            + cached as f64 * self.cached.or(self.input)?
            + output as f64 * self.output?;
        (cost.is_finite() && cost >= 0.).then_some(cost)
    }
}
#[derive(Serialize, Deserialize)]
struct Cache {
    endpoint: String,
    models: BTreeMap<String, Metadata>,
}
fn path() -> Result<PathBuf> {
    Ok(crate::session::home()?.join("models.json"))
}
pub fn cached(endpoint: &reqwest::Url) -> Option<BTreeMap<String, Metadata>> {
    let file = path().ok()?;
    let meta = file.symlink_metadata().ok()?;
    if !meta.is_file()
        || meta.len() > 8_000_000
        || meta.modified().ok()?.elapsed().ok()?.as_secs() > 86400
    {
        return None;
    }
    let cache: Cache = serde_json::from_slice(&crate::session::read(&file).ok()??).ok()?;
    (cache.endpoint == endpoint.as_str()).then_some(cache.models)
}
pub fn lookup(endpoint: &reqwest::Url, name: &str) -> Metadata {
    cached(endpoint)
        .and_then(|mut models| models.remove(name))
        .unwrap_or_default()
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
    let cache = Cache {
        endpoint: cfg.endpoint.to_string(),
        models,
    };
    let file = path()?;
    crate::session::write(&file, &serde_json::to_vec(&cache)?)?;
    Ok(cache.models.into_keys().collect())
}
#[cfg(test)]
mod tests {
    use super::*;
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
