//! The provider trait, the registry built from the catalogue plus `[providers.*]`, and a
//! collector that folds a stream into one assistant turn.

use std::collections::BTreeMap;
use std::path::Path;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use serde::Deserialize;

use crate::catalogue::{Catalogue, CatalogueModel, CatalogueProvider, Price};
use crate::decision_family::ListEntry;
use crate::error::ProviderError;
use crate::model_list;
use crate::probe::{self, CAPABILITIES_FILE, CapabilityFile};
use crate::types::{
    ChatRequest, EventStream, Message, Part, Role, StopReason, StreamEvent, Usage, WireFormat,
};

pub trait Provider: Send + Sync {
    fn id(&self) -> &str;
    fn stream<'a>(
        &'a self,
        req: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<EventStream, ProviderError>>;
    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>>;
    /// The list with each entry's `type` and `family`; only the ids unless the adapter reads more.
    fn list_entries(&self) -> BoxFuture<'_, Result<Vec<ListEntry>, ProviderError>> {
        Box::pin(async move {
            let ids = self.list_models().await?;
            Ok(ids.into_iter().map(|id| ListEntry { id, ..Default::default() }).collect())
        })
    }
    /// What the user should know about the requests sent so far; each text is given once.
    fn take_notices(&self) -> Vec<String> {
        Vec::new()
    }
}

/// What a model can do, from the catalogue until `teff provider check` probes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    pub image_input: bool,
    pub tools: bool,
    pub parallel_tools: bool,
    pub reasoning: bool,
    /// The provider caches only at explicit `cache_control` breakpoints for this model.
    pub cache_breakpoints: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelEntry {
    pub id: String,
    pub format: WireFormat,
    /// Overrides the provider's base URL for this model.
    pub base_url: Option<String>,
    pub context: u64,
    pub max_output: u64,
    pub price: Option<Price>,
    pub caps: Capabilities,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderEntry {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub key_env: Vec<String>,
    pub format: WireFormat,
    pub local: bool,
    /// Extra request headers from config.
    pub headers: BTreeMap<String, String>,
    pub models: Vec<ModelEntry>,
}

impl ProviderEntry {
    pub fn model(&self, id: &str) -> Option<&ModelEntry> {
        self.models.iter().find(|m| m.id == id)
    }

    /// The model's entry, or a default one for ids the catalogue does not list.
    pub fn model_or_default(&self, id: &str) -> ModelEntry {
        self.model(id).cloned().unwrap_or_else(|| ModelEntry {
            id: id.to_string(),
            format: self.format,
            base_url: None,
            context: 0,
            max_output: 0,
            price: None,
            caps: Capabilities {
                image_input: false,
                tools: true,
                parallel_tools: false,
                reasoning: false,
                cache_breakpoints: needs_breakpoints(&self.base_url, id),
            },
        })
    }

    pub fn base_for<'a>(&'a self, model: &'a ModelEntry) -> &'a str {
        model.base_url.as_deref().unwrap_or(&self.base_url)
    }
}

/// `[providers.<id>]` from config. Custom providers need `base_url` and `format`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderSettings {
    pub decisions_path: Option<String>,
    pub base_url: Option<String>,
    pub format: Option<WireFormat>,
    pub key_env: Option<String>,
    pub headers: BTreeMap<String, String>,
    /// Plan window used when no reset header arrives (read by the router).
    pub window: Option<String>,
    /// Requests per minute; absent or zero disables request pacing.
    pub rpm: Option<u32>,
    /// Switch to the next stored key of this provider when the active one is rate limited.
    pub key_failover: bool,
    pub models: BTreeMap<String, ModelSettings>,
}

/// Whether the provider serves typed decisions only (format `decisions`).
pub fn is_decisions(entry: &ProviderEntry) -> bool {
    entry.format == WireFormat::Decisions
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelSettings {
    pub image_input: Option<bool>,
    pub price: Option<Price>,
    pub context: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ConfigError {
    #[error("provider `{0}` is not in the catalogue and needs `base_url` and `format`")]
    IncompleteCustom(String),
}

/// OpenRouter documents `cache_control` on content parts for Anthropic and Gemini models,
/// which cache only at explicit breakpoints.
fn needs_breakpoints(base_url: &str, model: &str) -> bool {
    base_url.contains("openrouter.ai")
        && (model.starts_with("anthropic/") || model.starts_with("google/gemini"))
}

#[derive(Debug, Clone, Default)]
pub struct Registry {
    providers: BTreeMap<String, ProviderEntry>,
}

impl Registry {
    pub fn from_catalogue(
        catalogue: &Catalogue,
        settings: &BTreeMap<String, ProviderSettings>,
    ) -> Result<Self, ConfigError> {
        Self::from_catalogue_with(catalogue, settings, &BTreeMap::new())
    }

    /// [`Registry::from_catalogue`] with the providers' own model lists (provider id to ids):
    /// a listed provider's models become the listed ids, before `settings` apply on top.
    pub fn from_catalogue_with(
        catalogue: &Catalogue,
        settings: &BTreeMap<String, ProviderSettings>,
        lists: &BTreeMap<String, Vec<String>>,
    ) -> Result<Self, ConfigError> {
        let mut providers: BTreeMap<String, ProviderEntry> = catalogue
            .providers
            .iter()
            .map(|p| (p.id.clone(), entry_from(p)))
            .collect();
        for (id, ids) in lists {
            if let Some(entry) = providers.get_mut(id) {
                merge_list(entry, ids);
            }
        }
        for (id, s) in settings {
            let entry = match providers.remove(id) {
                Some(entry) => entry,
                None => {
                    let (Some(base_url), Some(format)) = (&s.base_url, s.format) else {
                        return Err(ConfigError::IncompleteCustom(id.clone()));
                    };
                    let mut entry = ProviderEntry {
                        id: id.clone(),
                        name: id.clone(),
                        base_url: base_url.clone(),
                        key_env: Vec::new(),
                        format,
                        local: crate::catalogue::is_local(base_url),
                        headers: BTreeMap::new(),
                        models: Vec::new(),
                    };
                    if let Some(ids) = lists.get(id) {
                        merge_list(&mut entry, ids);
                    }
                    entry
                }
            };
            providers.insert(id.clone(), apply(entry, s));
        }
        for id in providers.keys() {
            crate::pace::configure(id, settings.get(id).and_then(|s| s.rpm));
        }
        Ok(Registry { providers })
    }

    /// The registry as `teff` runs it: the refreshed catalogue in `cache_dir` when it is newer
    /// than the embedded snapshot, each provider's cached model list in place of its catalogue
    /// rows, `settings` on top, then the capabilities `teff provider check` probed.
    pub fn load(
        cache_dir: &Path,
        settings: &BTreeMap<String, ProviderSettings>,
    ) -> Result<Self, ConfigError> {
        let lists = model_list::all_cached(cache_dir);
        let mut registry =
            Self::from_catalogue_with(&probe::effective_catalogue(cache_dir), settings, &lists)?;
        registry.apply_capabilities(&CapabilityFile::load(&cache_dir.join(CAPABILITIES_FILE)));
        Ok(registry)
    }

    /// Probed capabilities replace the catalogue's flags for the models they name. A record
    /// that only says the probe did not finish (auth, network, a rate limit) changes nothing.
    pub fn apply_capabilities(&mut self, file: &CapabilityFile) {
        for provider in self.providers.values_mut() {
            let id = provider.id.clone();
            for (model, record) in file.of_provider(&id).filter(|(_, r)| r.conclusive()) {
                if provider.model(model).is_none() {
                    let entry = provider.model_or_default(model);
                    provider.models.push(entry);
                }
                let Some(entry) = provider.models.iter_mut().find(|m| m.id == model) else {
                    continue;
                };
                entry.caps.tools = record.tool_calls;
                entry.caps.parallel_tools = match (record.tool_calls, record.parallel_tool_calls) {
                    (false, _) => false,
                    (true, Some(parallel)) => parallel,
                    (true, None) => entry.caps.parallel_tools,
                };
            }
        }
    }

    pub fn provider(&self, id: &str) -> Option<&ProviderEntry> {
        self.providers.get(id)
    }

    pub fn providers(&self) -> impl Iterator<Item = &ProviderEntry> {
        self.providers.values()
    }

    pub fn model(&self, provider: &str, model: &str) -> Option<&ModelEntry> {
        self.provider(provider)?.model(model)
    }

    /// Cost of `usage` from the catalogue price; the provider's own figure wins when present.
    pub fn price(&self, provider: &str, model: &str, usage: &Usage) -> Option<f64> {
        usage
            .cost_usd
            .or_else(|| cost(&self.model(provider, model)?.price?, usage))
    }
}

pub fn cost(price: &Price, usage: &Usage) -> Option<f64> {
    let per_m = |tokens: u64, rate: f64| tokens as f64 * rate / 1_000_000.0;
    Some(
        per_m(usage.input, price.input)
            + per_m(usage.output, price.output)
            + per_m(usage.cache_read, price.cache_read.unwrap_or(price.input))
            + per_m(usage.cache_write, price.cache_write.unwrap_or(price.input)),
    )
}

/// The provider's models become `ids`: catalogue metadata where the id matches, defaults
/// otherwise; catalogue rows the list lacks are dropped.
// [SOT:models:list-cache] the registry side of the merge
fn merge_list(entry: &mut ProviderEntry, ids: &[String]) {
    let mut seen = std::collections::BTreeSet::new();
    let models = ids
        .iter()
        .filter(|id| seen.insert(id.as_str()))
        .map(|id| entry.model_or_default(id))
        .collect();
    entry.models = models;
}

fn entry_from(p: &CatalogueProvider) -> ProviderEntry {
    ProviderEntry {
        id: p.id.clone(),
        name: p.name.clone(),
        base_url: p.base_url.clone(),
        key_env: p.key_env.clone(),
        format: p.format,
        local: p.local,
        headers: BTreeMap::new(),
        models: p.models.iter().map(|m| model_from(p, m)).collect(),
    }
}

fn model_from(p: &CatalogueProvider, m: &CatalogueModel) -> ModelEntry {
    ModelEntry {
        id: m.id.clone(),
        format: m.format.unwrap_or(p.format),
        base_url: m.base_url.clone(),
        context: m.context,
        max_output: m.max_output,
        price: m.price,
        caps: Capabilities {
            image_input: m.image_input,
            tools: m.tool_call,
            parallel_tools: m.tool_call,
            reasoning: m.reasoning,
            cache_breakpoints: needs_breakpoints(
                m.base_url.as_deref().unwrap_or(&p.base_url),
                &m.id,
            ),
        },
    }
}

fn apply(mut entry: ProviderEntry, s: &ProviderSettings) -> ProviderEntry {
    if let Some(base) = &s.base_url {
        let old = std::mem::replace(&mut entry.base_url, base.trim_end_matches('/').to_string());
        entry.local = crate::catalogue::is_local(&entry.base_url);
        // Per-model URLs that hung off the old base (OpenCode serves its Messages and Gemini
        // models from sibling paths) move with it, or fall back to the new base.
        for m in &mut entry.models {
            m.base_url = m
                .base_url
                .take()
                .and_then(|url| rebase(&old, &entry.base_url, &url));
        }
    }
    if let Some(format) = s.format {
        // A format override applies to models that followed the provider default.
        let old = entry.format;
        for m in entry.models.iter_mut().filter(|m| m.format == old) {
            m.format = format;
        }
        entry.format = format;
    }
    if let Some(var) = &s.key_env {
        entry.key_env = vec![var.clone()];
    }
    entry
        .headers
        .extend(s.headers.iter().map(|(k, v)| (k.clone(), v.clone())));
    for (id, ms) in &s.models {
        if entry.model(id).is_none() {
            let m = entry.model_or_default(id);
            entry.models.push(m);
        }
        let m = entry
            .models
            .iter_mut()
            .find(|m| &m.id == id)
            .expect("inserted above");
        if let Some(price) = ms.price {
            m.price = Some(price);
        }
        if let Some(context) = ms.context {
            m.context = context;
        }
        if let Some(image_input) = ms.image_input {
            m.caps.image_input = image_input;
        }
    }
    entry
}

/// Moves `url`, a per-model URL on the same host as the provider's `old` base, under the
/// provider's `new` base: `old` = `https://a/x/openai/v1`, `url` = `https://a/x/anthropic/v1`
/// and `new` = `https://proxy/x/openai/v1` give `https://proxy/x/anthropic/v1`. `None` when
/// the new base does not end the way the old one did (or `url` was on another host):
/// the model then uses the new base itself.
fn rebase(old: &str, new: &str, url: &str) -> Option<String> {
    let segments = |u: &str| -> Vec<String> {
        u.trim_end_matches('/')
            .split('/')
            .map(String::from)
            .collect()
    };
    let (old, new, url) = (segments(old), segments(new), segments(url));
    // `https:`, ``, `host` must match.
    let common = old.iter().zip(&url).take_while(|(a, b)| a == b).count();
    if common < 3 {
        return None;
    }
    let old_rest = &old[common..];
    if new.len() < old_rest.len() || new[new.len() - old_rest.len()..] != *old_rest {
        return None;
    }
    let mut out = new[..new.len() - old_rest.len()].to_vec();
    out.extend_from_slice(&url[common..]);
    Some(out.join("/"))
}

/// One assistant turn folded from a stream.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    /// Assistant message: thinking first, then text, then tool calls in index order.
    pub message: Message,
    pub usage: Option<Usage>,
    pub stop: StopReason,
    pub model_served: Option<String>,
}

/// Folds a stream into a [`Turn`]. Tool-call argument fragments are joined per index and
/// parsed as JSON.
pub async fn collect(mut stream: EventStream) -> Result<Turn, ProviderError> {
    let mut thinking: Vec<Part> = Vec::new();
    let mut thinking_text = String::new();
    let mut text = String::new();
    let mut calls: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
    let mut usage = None;
    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::TextDelta(t) => text.push_str(&t),
            StreamEvent::ThinkingDelta(t) => thinking_text.push_str(&t),
            StreamEvent::Thinking(part) => thinking.push(part),
            StreamEvent::ToolCallStart { index, id, name } => {
                calls.insert(index, (id, name, String::new()));
            }
            StreamEvent::ToolCallArgs { index, fragment } => {
                calls.entry(index).or_default().2.push_str(&fragment);
            }
            StreamEvent::ToolCallEnd { .. } => {}
            StreamEvent::Usage(u) => usage = Some(u),
            StreamEvent::Done { stop, model_served } => {
                if thinking.is_empty() && !thinking_text.is_empty() {
                    thinking.push(Part::Thinking {
                        text: Some(thinking_text),
                        opaque: None,
                    });
                }
                let mut parts = thinking;
                if !text.is_empty() {
                    parts.push(Part::Text(text));
                }
                for (id, name, args) in calls.into_values() {
                    let args = if args.trim().is_empty() {
                        serde_json::Value::Object(Default::default())
                    } else {
                        serde_json::from_str(&args).map_err(|e| ProviderError::Decode {
                            detail: format!("tool `{name}` arguments: {e}"),
                        })?
                    };
                    parts.push(Part::ToolCall { id, name, args });
                }
                return Ok(Turn {
                    message: Message {
                        role: Role::Assistant,
                        parts,
                    },
                    usage,
                    stop,
                    model_served,
                });
            }
        }
    }
    Err(ProviderError::Network {
        detail: "stream ended before it finished".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue::embedded;

    #[test]
    fn registry_overrides_and_custom_providers() {
        let mut settings = BTreeMap::new();
        settings.insert(
            "openrouter".to_string(),
            ProviderSettings {
                key_env: Some("MY_OR_KEY".into()),
                headers: BTreeMap::from([("x-title".to_string(), "teff".to_string())]),
                models: BTreeMap::from([(
                    "anthropic/claude-sonnet-4.6".to_string(),
                    ModelSettings {
                        image_input: None,
                        context: Some(1234),
                        price: None,
                    },
                )]),
                ..Default::default()
            },
        );
        settings.insert(
            "custom".to_string(),
            ProviderSettings {
                base_url: Some("https://example.com/v1/".into()),
                format: Some(WireFormat::ChatCompletions),
                key_env: Some("EXAMPLE_API_KEY".into()),
                ..Default::default()
            },
        );
        let reg = Registry::from_catalogue(embedded(), &settings).unwrap();
        let or = reg.provider("openrouter").unwrap();
        assert_eq!(or.key_env, ["MY_OR_KEY"]);
        assert_eq!(or.headers["x-title"], "teff");
        let sonnet = or.model("anthropic/claude-sonnet-4.6").unwrap();
        assert_eq!(sonnet.context, 1234);
        assert!(sonnet.caps.cache_breakpoints);
        let custom = reg.provider("custom").unwrap();
        assert_eq!(custom.base_url, "https://example.com/v1");
        assert_eq!(custom.key_env, ["EXAMPLE_API_KEY"]);

        let bad = BTreeMap::from([("nowhere".to_string(), ProviderSettings::default())]);
        assert_eq!(
            Registry::from_catalogue(embedded(), &bad).unwrap_err(),
            ConfigError::IncompleteCustom("nowhere".into())
        );
    }

    fn record(tool_calls: bool, parallel: Option<bool>, error: Option<&str>) -> probe::CapabilityRecord {
        probe::CapabilityRecord {
            checked_at: 1,
            // Only a probe that got a stream and no tool call is conclusive without success.
            streaming: tool_calls || error.is_some_and(|e| e.starts_with("no tool call")),
            tool_calls,
            decisions: None,
            parallel_tool_calls: parallel,
            usage_fields: Vec::new(),
            format: WireFormat::ChatCompletions,
            error: error.map(String::from),
        }
    }

    /// First catalogue model of `provider` the catalogue says takes parallel tool calls.
    fn tool_model(reg: &Registry, provider: &str) -> String {
        reg.provider(provider)
            .unwrap()
            .models
            .iter()
            .find(|m| m.caps.tools && m.caps.parallel_tools)
            .expect("catalogue has a tool-calling model")
            .id
            .clone()
    }

    #[test]
    fn probed_capabilities_override_catalogue_flags() {
        let mut reg = Registry::from_catalogue(embedded(), &BTreeMap::new()).unwrap();
        let all: Vec<String> = reg
            .provider("openrouter")
            .unwrap()
            .models
            .iter()
            .filter(|m| m.caps.tools && m.caps.parallel_tools)
            .take(3)
            .map(|m| m.id.clone())
            .collect();
        assert_eq!(all.len(), 3);
        let (no_tools, no_parallel, unfinished) = (&all[0], &all[1], &all[2]);

        let mut file = CapabilityFile::default();
        file.insert("openrouter", no_tools, record(false, None, Some("no tool call returned")));
        file.insert("openrouter", no_parallel, record(true, Some(false), None));
        file.insert("openrouter", unfinished, record(false, None, Some("rate limited")));
        file.insert("openrouter", "vendor/not-in-catalogue", record(true, None, None));
        file.insert("nowhere", "m", record(true, None, None));
        reg.apply_capabilities(&file);

        let caps = |id: &str| reg.model("openrouter", id).unwrap().caps;
        assert!(!caps(no_tools).tools && !caps(no_tools).parallel_tools);
        assert!(caps(no_parallel).tools && !caps(no_parallel).parallel_tools);
        // A probe that did not finish says nothing about the model.
        assert!(caps(unfinished).tools && caps(unfinished).parallel_tools);
        assert!(caps("vendor/not-in-catalogue").tools);
        assert!(reg.provider("nowhere").is_none());
    }

    #[test]
    fn load_reads_the_cached_catalogue_and_capabilities() {
        let dir = probe::scratch::TempDir::new();
        // Nothing cached: the embedded snapshot.
        let plain = Registry::load(dir.path(), &BTreeMap::new()).unwrap();
        assert!(plain.provider("openrouter").is_some());
        let model = tool_model(&plain, "openrouter");

        let mut trimmed = embedded().clone();
        trimmed.providers.retain(|p| p.id == "openrouter");
        std::fs::write(
            dir.path().join(probe::CATALOGUE_FILE),
            crate::catalogue::to_snapshot(&trimmed).unwrap(),
        )
        .unwrap();
        let mut file = CapabilityFile::default();
        file.insert("openrouter", &model, record(false, None, Some("no tool call returned")));
        file.save(&dir.path().join(CAPABILITIES_FILE)).unwrap();

        let loaded = Registry::load(dir.path(), &BTreeMap::new()).unwrap();
        assert_eq!(loaded.providers().count(), 1, "the refreshed catalogue replaces the snapshot");
        assert!(!loaded.model("openrouter", &model).unwrap().caps.tools);
    }

    #[test]
    fn a_base_url_override_moves_per_model_urls_with_it() {
        let provider = |id: &str, base: &str| {
            let settings = BTreeMap::from([(
                id.to_string(),
                ProviderSettings {
                    base_url: Some(base.to_string()),
                    ..Default::default()
                },
            )]);
            Registry::from_catalogue(embedded(), &settings)
                .unwrap()
                .provider(id)
                .unwrap()
                .clone()
        };
        let urls = |p: &ProviderEntry| {
            p.models
                .iter()
                .filter_map(|m| m.base_url.clone())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let stock = Registry::from_catalogue(embedded(), &BTreeMap::new()).unwrap();
        assert!(
            urls(stock.provider("opencode").unwrap())
                .contains("https://opencode.ai/inference/anthropic/v1")
        );

        // A proxy that mirrors the layout: the sibling paths follow.
        let mirrored = provider("opencode", "https://proxy.test/inference/openai/v1/");
        assert_eq!(
            urls(&mirrored),
            [
                "https://proxy.test/inference/anthropic/v1".to_string(),
                "https://proxy.test/inference/google/v1beta".to_string()
            ]
            .into()
        );
        let model = mirrored
            .models
            .iter()
            .find(|m| m.format == WireFormat::Messages)
            .unwrap();
        assert!(mirrored.base_for(model).starts_with("https://proxy.test/"));

        // A proxy with its own layout: nothing keeps pointing at opencode.ai.
        let flat = provider("opencode", "https://proxy.test/v1");
        assert!(urls(&flat).is_empty());
        assert!(
            flat.models
                .iter()
                .all(|m| flat.base_for(m) == "https://proxy.test/v1")
        );
    }

    #[test]
    fn price_from_catalogue_unless_provider_reports_cost() {
        let price = Price {
            input: 3.0,
            output: 15.0,
            cache_read: Some(0.3),
            cache_write: None,
        };
        let usage = Usage {
            input: 1_000_000,
            output: 100_000,
            cache_read: 2_000_000,
            cache_write: 1_000_000,
            ..Default::default()
        };
        let c = cost(&price, &usage).unwrap();
        assert!((c - (3.0 + 1.5 + 0.6 + 3.0)).abs() < 1e-9);
        let reg = Registry::default();
        let reported = Usage {
            cost_usd: Some(0.5),
            ..usage.clone()
        };
        assert_eq!(reg.price("x", "y", &reported), Some(0.5));
        assert_eq!(reg.price("x", "y", &usage), None);
    }
}
