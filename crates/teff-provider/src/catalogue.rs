//! The embedded model catalogue: a filtered snapshot of the models.dev catalogue, and the
//! filter that produces it (shared with `teff update`).

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::WireFormat;

pub const SOURCE_URL: &str = "https://models.dev/api.json";

const SNAPSHOT: &str = include_str!("../catalogue/models.json");

// [SOT:catalogue:added] Providers the source does not carry; `filter` appends them to every snapshot.
const ADDED: &str = include_str!("../catalogue/added.json");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Catalogue {
    pub source: String,
    pub providers: Vec<CatalogueProvider>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogueProvider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub key_env: Vec<String>,
    pub format: WireFormat,
    /// Runs on this machine; a key is optional.
    #[serde(default, skip_serializing_if = "is_false")]
    pub local: bool,
    pub models: Vec<CatalogueModel>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogueModel {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_modalities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions_path: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub image_input: bool,
    pub id: String,
    /// Set only when it differs from the provider's format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<WireFormat>,
    /// Set only when the model is served from a different base URL than the provider's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    pub context: u64,
    pub max_output: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<Price>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub reasoning: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub tool_call: bool,
}

/// USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Catalogue {
    pub fn provider(&self, id: &str) -> Option<&CatalogueProvider> {
        self.providers.iter().find(|p| p.id == id)
    }

    // [SOT:catalogue:default] A provider is default when the catalogue lists it, custom otherwise.
    pub fn is_default(&self, id: &str) -> bool {
        self.provider(id).is_some()
    }
}

/// The providers in `catalogue/added.json`.
pub fn added() -> &'static [CatalogueProvider] {
    static ADDED_PROVIDERS: OnceLock<Vec<CatalogueProvider>> = OnceLock::new();
    ADDED_PROVIDERS.get_or_init(|| serde_json::from_str(ADDED).expect("added catalogue entries are valid"))
}

impl CatalogueProvider {
    pub fn model(&self, id: &str) -> Option<&CatalogueModel> {
        self.models.iter().find(|m| m.id == id)
    }
}

/// The snapshot compiled into the binary.
pub fn embedded() -> &'static Catalogue {
    static CATALOGUE: OnceLock<Catalogue> = OnceLock::new();
    CATALOGUE.get_or_init(|| serde_json::from_str(SNAPSHOT).expect("embedded catalogue is valid"))
}

/// SDK package name in the source catalogue -> wire format and the package's default base
/// URL (used when the entry names none).
pub const PACKAGE_FORMATS: &[(&str, WireFormat, Option<&str>)] = &[
    (
        "@ai-sdk/openai-compatible",
        WireFormat::ChatCompletions,
        None,
    ),
    (
        "@openrouter/ai-sdk-provider",
        WireFormat::ChatCompletions,
        None,
    ),
    (
        "@ai-sdk/openai",
        WireFormat::Responses,
        Some("https://api.openai.com/v1"),
    ),
    (
        "@ai-sdk/anthropic",
        WireFormat::Messages,
        Some("https://api.anthropic.com/v1"),
    ),
    (
        "@ai-sdk/google",
        WireFormat::Gemini,
        Some("https://generativelanguage.googleapis.com/v1beta"),
    ),
    (
        "@ai-sdk/xai",
        WireFormat::ChatCompletions,
        Some("https://api.x.ai/v1"),
    ),
    (
        "@ai-sdk/groq",
        WireFormat::ChatCompletions,
        Some("https://api.groq.com/openai/v1"),
    ),
    (
        "@ai-sdk/togetherai",
        WireFormat::ChatCompletions,
        Some("https://api.together.xyz/v1"),
    ),
    (
        "@ai-sdk/mistral",
        WireFormat::ChatCompletions,
        Some("https://api.mistral.ai/v1"),
    ),
    (
        "@ai-sdk/cerebras",
        WireFormat::ChatCompletions,
        Some("https://api.cerebras.ai/v1"),
    ),
    (
        "@ai-sdk/deepinfra",
        WireFormat::ChatCompletions,
        Some("https://api.deepinfra.com/v1/openai"),
    ),
    (
        "@ai-sdk/perplexity",
        WireFormat::ChatCompletions,
        Some("https://api.perplexity.ai"),
    ),
    (
        "@ai-sdk/gateway",
        WireFormat::ChatCompletions,
        Some("https://ai-gateway.vercel.sh/v1"),
    ),
];

/// Providers that need OAuth, a device login or cloud IAM request signing.
pub const AUTH_EXCLUDED: &[(&str, &str)] = &[
    ("github-copilot", "OAuth device login"),
    ("gitlab", "OAuth token"),
    ("amazon-bedrock", "AWS IAM request signing"),
    ("google-vertex", "Google Cloud IAM"),
    ("google-vertex-anthropic", "Google Cloud IAM"),
    ("sap-ai-core", "OAuth service key"),
    ("watsonx", "IBM Cloud IAM token exchange"),
];

pub fn package_format(package: &str) -> Option<(WireFormat, Option<&'static str>)> {
    PACKAGE_FORMATS
        .iter()
        .find(|(name, _, _)| *name == package)
        .map(|(_, f, base)| (*f, *base))
}

/// A per-model `shape` field in the source catalogue.
fn shape_format(shape: &str) -> Option<WireFormat> {
    match shape {
        "completions" => Some(WireFormat::ChatCompletions),
        "responses" => Some(WireFormat::Responses),
        _ => None,
    }
}

/// What the filter dropped and kept.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FilterReport {
    pub dropped_providers: Vec<(String, String)>,
    pub kept_providers: usize,
    pub kept_models: usize,
    pub dropped_models: usize,
}

/// Filters the raw models.dev catalogue into the snapshot shape.
pub fn filter(raw: &Value) -> Result<(Catalogue, FilterReport), String> {
    let providers = raw.as_object().ok_or("catalogue root is not an object")?;
    let mut report = FilterReport::default();
    let mut kept = Vec::new();
    for (id, p) in providers {
        match filter_provider(id, p, &mut report) {
            Ok(provider) => kept.push(provider),
            Err(reason) => report.dropped_providers.push((id.clone(), reason)),
        }
    }
    report.dropped_providers.sort();
    report.kept_providers = kept.len();
    for extra in added() {
        if !kept.iter().any(|p| p.id == extra.id) {
            kept.push(extra.clone());
        }
    }
    kept.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((
        Catalogue {
            source: SOURCE_URL.to_string(),
            providers: kept,
        },
        report,
    ))
}

fn filter_provider(
    id: &str,
    p: &Value,
    report: &mut FilterReport,
) -> Result<CatalogueProvider, String> {
    if let Some((_, why)) = AUTH_EXCLUDED.iter().find(|(name, _)| *name == id) {
        return Err(why.to_string());
    }
    let package = p.get("npm").and_then(Value::as_str).unwrap_or("");
    let (format, default_base) = package_format(package)
        .ok_or_else(|| format!("SDK package `{package}` has no known wire format"))?;
    let base_url = p
        .get("api")
        .and_then(Value::as_str)
        .or(default_base)
        .ok_or("no base URL")?
        .trim_end_matches('/')
        .to_string();
    if base_url.contains("${") {
        return Err("base URL needs an account-specific value".into());
    }
    let key_env = p
        .get("env")
        .and_then(Value::as_array)
        .map(|vars| {
            vars.iter()
                .filter_map(Value::as_str)
                .filter(|v| is_key_var(v))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let local = is_local(&base_url);

    let mut models = Vec::new();
    if let Some(entries) = p.get("models").and_then(Value::as_object) {
        for m in entries.values() {
            match filter_model(m, format, &base_url) {
                Some(model) => models.push(model),
                None => report.dropped_models += 1,
            }
        }
    }
    if models.is_empty() {
        return Err("no usable models".into());
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    report.kept_models += models.len();
    Ok(CatalogueProvider {
        id: id.to_string(),
        name: p
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(id)
            .to_string(),
        base_url,
        key_env,
        format,
        local,
        models,
    })
}

fn filter_model(
    m: &Value,
    provider_format: WireFormat,
    provider_base: &str,
) -> Option<CatalogueModel> {
    if m.get("status").and_then(Value::as_str) == Some("deprecated") {
        return None;
    }
    let text_out = m
        .pointer("/modalities/output")
        .and_then(Value::as_array)
        .is_none_or(|out| out.iter().any(|o| o == "text" || o == "decisions"));
    if !text_out {
        return None;
    }
    let over = m.get("provider");
    let shape = over.and_then(|o| o.get("shape")).and_then(Value::as_str);
    let package = over.and_then(|o| o.get("npm")).and_then(Value::as_str);
    let format = match (shape, package) {
        (Some(s), _) => shape_format(s)?,
        (None, Some(pkg)) => package_format(pkg)?.0,
        (None, None) => provider_format,
    };
    let base_url = match over.and_then(|o| o.get("api")).and_then(Value::as_str) {
        Some(api) if api.contains("${") => return None,
        Some(api) => Some(api.trim_end_matches('/').to_string()).filter(|a| a != provider_base),
        None => None,
    };
    let num = |path: &str| m.pointer(path).and_then(Value::as_f64);
    let price = match (num("/cost/input"), num("/cost/output")) {
        (Some(input), Some(output)) => Some(Price {
            input,
            output,
            cache_read: num("/cost/cache_read"),
            cache_write: num("/cost/cache_write"),
        }),
        _ => None,
    };
    let flag = |key: &str| m.get(key).and_then(Value::as_bool).unwrap_or(false);
    Some(CatalogueModel {
        output_modalities: m.get("output_modalities").or_else(|| m.pointer("/modalities/output"))
            .and_then(Value::as_array).map(|out| out.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default(),
        decisions_path: m.get("decisions_path").and_then(Value::as_str).map(String::from),
        image_input: m.pointer("/modalities/input").and_then(Value::as_array)
            .is_some_and(|input| input.iter().any(|v| v == "image")),
        id: m.get("id")?.as_str()?.to_string(),
        format: (format != provider_format).then_some(format),
        base_url,
        context: m
            .pointer("/limit/context")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        max_output: m
            .pointer("/limit/output")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        price,
        reasoning: flag("reasoning"),
        tool_call: flag("tool_call"),
    })
}

/// Some entries list configuration variables (endpoints, regions) beside the key.
fn is_key_var(name: &str) -> bool {
    ![
        "_ENDPOINT",
        "_URL",
        "_HOST",
        "_REGION",
        "_LOCATION",
        "_PROJECT",
        "_ID",
    ]
    .iter()
    .any(|s| name.ends_with(s))
}

pub fn is_local(base_url: &str) -> bool {
    let rest = base_url.split_once("://").map_or(base_url, |(_, r)| r);
    let host = rest.split(['/', ':']).next().unwrap_or("");
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0")
}

/// Serialises a catalogue in the committed layout: one model per line, so refreshes diff
/// cleanly.
pub fn to_snapshot(catalogue: &Catalogue) -> Result<String, serde_json::Error> {
    #[derive(Serialize)]
    struct Head<'a> {
        id: &'a str,
        name: &'a str,
        base_url: &'a str,
        key_env: &'a [String],
        format: WireFormat,
        #[serde(skip_serializing_if = "is_false")]
        local: bool,
    }
    let mut out = format!(
        "{{\"source\":{},\"providers\":[\n",
        serde_json::to_string(&catalogue.source)?
    );
    for (i, p) in catalogue.providers.iter().enumerate() {
        let head = serde_json::to_string(&Head {
            id: &p.id,
            name: &p.name,
            base_url: &p.base_url,
            key_env: &p.key_env,
            format: p.format,
            local: p.local,
        })?;
        out.push_str(&head[..head.len() - 1]);
        out.push_str(",\"models\":[\n");
        let models = p
            .models
            .iter()
            .map(serde_json::to_string)
            .collect::<Result<Vec<_>, _>>()?;
        out.push_str(&models.join(",\n"));
        out.push_str("]}");
        out.push_str(if i + 1 < catalogue.providers.len() {
            ",\n"
        } else {
            "\n"
        });
    }
    out.push_str("]}\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn image_modalities_and_config_overrides() {
        use crate::{ModelSettings, ProviderSettings, Registry};
        use std::collections::BTreeMap;
        let raw = json!({"fixture": {
            "id": "fixture", "name": "Fixture", "npm": "@ai-sdk/openai-compatible",
            "api": "http://127.0.0.1:1", "env": [], "models": {
                "vision": {"id": "vision", "modalities": {"input": ["text", "image"], "output": ["text"]}},
                "text": {"id": "text", "modalities": {"input": ["text"], "output": ["text"]}},
                "unknown": {"id": "unknown"}
            }
        }});
        let (cat, _) = filter(&raw).unwrap();
        let p = cat.provider("fixture").unwrap();
        assert!(p.model("vision").unwrap().image_input);
        assert!(!p.model("text").unwrap().image_input);
        assert!(!p.model("unknown").unwrap().image_input);
        let settings = BTreeMap::from([("fixture".into(), ProviderSettings {
            models: [("vision".into(), false), ("text".into(), true), ("custom".into(), true)].into_iter()
                .map(|(id, flag)| (id, ModelSettings { image_input: Some(flag), ..Default::default() })).collect(),
            ..Default::default()
        })]);
        let registry = Registry::from_catalogue(&cat, &settings).unwrap();
        let p = registry.provider("fixture").unwrap();
        assert!(!p.model("vision").unwrap().caps.image_input);
        assert!(p.model("text").unwrap().caps.image_input);
        assert!(p.model("custom").unwrap().caps.image_input);
        assert!(!p.model_or_default("not-listed").caps.image_input);
        let old: CatalogueModel = serde_json::from_value(json!({"id":"old", "context":0, "max_output":0})).unwrap();
        assert!(!old.image_input);
        assert!(serde_json::to_value(old).unwrap().get("image_input").is_none());
    }

    #[test]
    fn embedded_snapshot_parses_and_round_trips() {
        let cat = embedded();
        assert!(cat.provider("openrouter").is_some());
        assert!(cat.provider("opencode-go").is_some());
        assert!(cat.provider("github-copilot").is_none());
        for (id, var) in [("vercel", "AI_GATEWAY_API_KEY"), ("typesafe", "TYPESAFE_API_KEY")] {
            assert_eq!(cat.providers.iter().filter(|p| p.id == id).count(), 1, "{id}");
            assert_eq!(cat.provider(id).unwrap().key_env, [var]);
        }
        assert_eq!(to_snapshot(cat).unwrap(), SNAPSHOT);
    }

    #[test]
    fn the_added_file_matches_the_embedded_entries() {
        for extra in added() {
            assert_eq!(embedded().provider(&extra.id), Some(extra), "{}", extra.id);
        }
    }

    #[test]
    fn filter_maps_formats_and_drops_auth_providers() {
        let raw = json!({
            "gw": {"id": "gw", "name": "Gateway", "npm": "@ai-sdk/openai-compatible",
                   "api": "https://gw.example/v1/", "env": ["GW_KEY"],
                   "models": {
                       "a": {"id": "a", "tool_call": true, "reasoning": false,
                             "limit": {"context": 1000, "output": 100},
                             "cost": {"input": 1.0, "output": 2.0, "cache_read": 0.1}},
                       "b": {"id": "b", "tool_call": true, "limit": {"context": 1, "output": 1},
                             "provider": {"npm": "@ai-sdk/anthropic", "api": "https://gw.example/anthropic/v1"}},
                       "c": {"id": "c", "status": "deprecated", "limit": {"context": 1, "output": 1}},
                       "d": {"id": "d", "limit": {"context": 1, "output": 1},
                             "provider": {"npm": "@ai-sdk/openai", "shape": "completions"}}
                   }},
            "github-copilot": {"id": "github-copilot", "name": "c", "npm": "@ai-sdk/openai-compatible",
                               "api": "https://x", "env": [], "models": {}},
            "odd": {"id": "odd", "name": "Odd", "npm": "odd-sdk", "env": [], "models": {}},
            "local": {"id": "local", "name": "L", "npm": "@ai-sdk/openai-compatible",
                      "api": "http://127.0.0.1:1234/v1", "env": ["L_KEY", "L_ENDPOINT"],
                      "models": {"m": {"id": "m", "limit": {"context": 1, "output": 1}}}}
        });
        let (cat, report) = filter(&raw).unwrap();
        assert_eq!(report.kept_providers, 2);
        assert_eq!(report.dropped_models, 1);
        let ids: Vec<_> = report
            .dropped_providers
            .iter()
            .map(|(id, _)| id.as_str())
            .collect();
        assert_eq!(ids, ["github-copilot", "odd"]);
        let gw = cat.provider("gw").unwrap();
        assert_eq!(gw.base_url, "https://gw.example/v1");
        assert_eq!(gw.model("a").unwrap().format, None);
        assert_eq!(gw.model("a").unwrap().price.unwrap().cache_read, Some(0.1));
        assert_eq!(gw.model("b").unwrap().format, Some(WireFormat::Messages));
        assert_eq!(
            gw.model("b").unwrap().base_url.as_deref(),
            Some("https://gw.example/anthropic/v1")
        );
        assert_eq!(gw.model("d").unwrap().format, None);
        assert!(cat.provider("local").unwrap().local);
        assert_eq!(cat.provider("local").unwrap().key_env, ["L_KEY"]);
    }
}
