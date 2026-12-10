//! `teff provider check`: the capability probe and its file, the cached catalogue and its
//! refresh.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::catalogue::{self, Catalogue, FilterReport};
use crate::error::ProviderError;
use crate::keys::Secret;
use crate::provider::{Provider, ProviderEntry, collect};
use crate::types::{
    ChatRequest, EventStream, Message, Part, StreamEvent, ToolSpec, Usage, WireFormat,
};
use crate::wire;

/// File names inside the cache directory (`~/.teff/cache`).
pub const CAPABILITIES_FILE: &str = "capabilities.json";
pub const CATALOGUE_FILE: &str = "catalogue.json";

/// The single tool every probe request defines and asks the model to call.
pub const PROBE_TOOL: &str = "report";

/// Sent as the session id so gateways that route by session see one stable value.
const PROBE_SESSION: &str = "teff-provider-check";

const PROBE_PROMPT: &str =
    "Call the `report` tool once with status \"ok\". Do not write any other text.";

/// Output budget of a probe request; reasoning models need room before the tool call.
const PROBE_MAX_OUTPUT: u32 = 1024;

pub fn format_name(format: WireFormat) -> &'static str {
    match format {
        WireFormat::ChatCompletions => "chat_completions",
        WireFormat::Responses => "responses",
        WireFormat::Messages => "messages",
        WireFormat::Gemini => "gemini",
        WireFormat::Decisions => "decisions",
    }
}

// ---- capability file ----

/// What one probe found out about one model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions: Option<bool>,
    /// Unix seconds.
    pub checked_at: u64,
    pub streaming: bool,
    pub tool_calls: bool,
    /// Only written when a probe measured it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    /// Usage counters the response carried with a non-zero value:
    /// `input`, `output`, `cache_read`, `cache_write`, `reasoning`.
    #[serde(default)]
    pub usage_fields: Vec<String>,
    pub format: WireFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CapabilityRecord {
    /// The record says what the model can do, as opposed to why a probe did not finish: it
    /// succeeded, or the stream worked and the model did not call the tool.
    pub fn conclusive(&self) -> bool {
        self.error.is_none() || (self.streaming && !self.tool_calls)
    }
}

/// The newest check of a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastCheck {
    /// Unix seconds.
    pub at: u64,
    /// Every wire format in that run has a successful record.
    pub ok: bool,
}

/// `cache/capabilities.json`: `{"<provider>/<model>": {...}}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CapabilityFile {
    records: BTreeMap<String, CapabilityRecord>,
}

impl CapabilityFile {
    /// A missing or unreadable file is an empty one: capabilities are a cache.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)? + "\n";
        write_atomic(path, &text)
    }

    pub fn insert(&mut self, provider: &str, model: &str, record: CapabilityRecord) {
        self.records.insert(format!("{provider}/{model}"), record);
    }

    pub fn get(&self, provider: &str, model: &str) -> Option<&CapabilityRecord> {
        self.records.get(&format!("{provider}/{model}"))
    }

    /// `(model, record)` of one provider.
    pub fn of_provider<'a>(
        &'a self,
        provider: &'a str,
    ) -> impl Iterator<Item = (&'a str, &'a CapabilityRecord)> {
        self.records.iter().filter_map(move |(key, record)| {
            let (p, model) = key.split_once('/')?;
            (p == provider).then_some((model, record))
        })
    }

    pub fn remove_provider(&mut self, provider: &str) {
        let prefix = format!("{provider}/");
        self.records.retain(|key, _| !key.starts_with(&prefix));
    }

    /// The newest run of `provider`: its time, and whether each format has a clean record.
    pub fn last_check(&self, provider: &str) -> Option<LastCheck> {
        let at = self
            .of_provider(provider)
            .map(|(_, r)| r.checked_at)
            .max()?;
        let mut formats = BTreeMap::new();
        for (_, record) in self.of_provider(provider).filter(|(_, r)| r.checked_at == at) {
            *formats.entry(format_name(record.format)).or_insert(false) |= record.error.is_none();
        }
        let ok = formats.values().all(|ok| *ok);
        Some(LastCheck { at, ok })
    }
}

/// Writes through a sibling temporary file so a crash never leaves half a file.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

pub fn unix_secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

// ---- probe ----

#[derive(Debug, Clone)]
pub struct ProbeOptions {
    /// Probe this model, whatever its wire format, instead of the cheapest of each format.
    pub model: Option<String>,
    /// Models tried per format before giving up; a rate-limited or odd free model moves on to
    /// the next cheapest.
    pub attempts: usize,
    /// For the model list and for each probe request.
    pub timeout: Duration,
}

impl Default for ProbeOptions {
    fn default() -> Self {
        ProbeOptions {
            model: None,
            attempts: 3,
            timeout: Duration::from_secs(90),
        }
    }
}

/// The outcome for one wire format of one provider.
#[derive(Debug, Clone)]
pub struct FormatReport {
    pub format: WireFormat,
    /// The model that was (last) probed; `None` when the check stopped before choosing one.
    pub model: Option<String>,
    pub ok: bool,
    /// One line, without a key.
    pub detail: String,
    /// Tokens the probe requests used.
    pub tokens: Usage,
}

#[derive(Debug, Clone)]
pub struct ProviderReport {
    pub decisions: Vec<crate::decisions::DecisionReport>,
    pub provider: String,
    /// Reachable model count from `GET /models`, or why it failed.
    pub listed: Result<usize, String>,
    pub formats: Vec<FormatReport>,
    /// What to store: `(model, record)`.
    pub records: Vec<(String, CapabilityRecord)>,
}

impl ProviderReport {
    pub fn ok(&self) -> bool {
        self.formats.iter().all(|f| f.ok) && self.decisions.iter().all(|d| d.ok)
    }

    /// Stores this run's records, replacing earlier ones for the same models.
    pub fn apply(&self, file: &mut CapabilityFile) {
        for (model, record) in &self.records {
            file.insert(&self.provider, model, record.clone());
        }
    }

    pub fn tokens(&self) -> Usage {
        let mut total = Usage::default();
        for f in &self.formats {
            add_usage(&mut total, &f.tokens);
        }
        for d in &self.decisions { add_usage(&mut total, &d.tokens); }
        total
    }

    /// `ok|fail  <provider>  <format>  <detail>`, one per format.
    pub fn lines(&self) -> Vec<String> {
        self.formats
            .iter()
            .map(|f| {
                format!(
                    "{:<4}  {}  {}  {}",
                    if f.ok { "ok" } else { "fail" },
                    self.provider,
                    format_name(f.format),
                    f.detail
                )
            })
            .collect()
    }
}

pub fn add_usage(total: &mut Usage, add: &Usage) {
    if let Some(cost) = add.cost_usd { total.cost_usd = Some(total.cost_usd.unwrap_or_default() + cost); }
    total.input += add.input;
    total.output += add.output;
    total.cache_read += add.cache_read;
    total.cache_write += add.cache_write;
    total.reasoning += add.reasoning;
    total.cache_write_known &= add.cache_write_known;
}

/// Runs the three steps for one provider: list the models, then per wire format one streamed
/// tool request to the cheapest model the key reaches, then the records to store.
pub async fn check_provider(
    entry: &ProviderEntry,
    key: Option<&Secret>,
    opts: &ProbeOptions,
    now: SystemTime,
) -> ProviderReport {
    check_provider_with_decisions(entry, key, opts, now, &DecisionsProbe {
        catalogue: catalogue::embedded(), settings: None, models: &[],
    }).await
}

pub struct DecisionsProbe<'a> {
    pub catalogue: &'a Catalogue,
    pub settings: Option<&'a crate::ProviderSettings>,
    pub models: &'a [String],
}

pub async fn check_provider_with_decisions(
    entry: &ProviderEntry,
    key: Option<&Secret>,
    opts: &ProbeOptions,
    now: SystemTime,
    decisions: &DecisionsProbe<'_>,
) -> ProviderReport {
    let clean = |text: String| match key {
        Some(k) => k.redact(&text),
        None => text,
    };
    let checked_at = unix_secs(now);

    let listing = list_models(entry, key, opts.timeout).await;
    let listed_ids: &[String] = listing.as_deref().unwrap_or(&[]);
    let listed = match &listing {
        Ok(ids) => Ok(ids.len()),
        Err(e) => Err(clean(describe(e))),
    };
    // Authentication and reachability failures hold for every format; skip the probes.
    let blocked = match &listing {
        Err(e @ (ProviderError::Auth | ProviderError::Network { .. })) => Some(describe(e)),
        _ => None,
    };

    let mut report = ProviderReport {
        decisions: Vec::new(),
        provider: entry.id.clone(),
        listed,
        formats: Vec::new(),
        records: Vec::new(),
    };

    let key_proven = listing.is_ok();
    for format in formats_to_probe(entry, opts.model.as_deref()) {
        let candidates = pick_candidates(
            entry,
            format,
            opts.model.as_deref(),
            listed_ids,
            opts.attempts,
        );
        if let Some(why) = &blocked {
            let model = candidates.first().cloned();
            report.records.push((
                model.clone().unwrap_or_else(|| "*".into()),
                failed_record(checked_at, format, clean(why.clone())),
            ));
            report.formats.push(FormatReport {
                format,
                model,
                ok: false,
                detail: clean(why.clone()),
                tokens: Usage::default(),
            });
            continue;
        }
        if candidates.is_empty() {
            let why = "no model with tool calls to probe; pass --model".to_string();
            report
                .records
                .push(("*".into(), failed_record(checked_at, format, why.clone())));
            report.formats.push(FormatReport {
                format,
                model: None,
                ok: false,
                detail: why,
                tokens: Usage::default(),
            });
            continue;
        }

        let mut tokens = Usage::default();
        let mut tried = 0;
        let mut last: Option<(String, Attempt)> = None;
        let adapter = match connect_format(entry, format, key.cloned()) {
            Ok(adapter) => adapter,
            Err(e) => {
                let why = clean(describe(&e));
                report.records.push((
                    candidates[0].clone(),
                    failed_record(checked_at, format, why.clone()),
                ));
                report.formats.push(FormatReport {
                    format,
                    model: Some(candidates[0].clone()),
                    ok: false,
                    detail: why,
                    tokens,
                });
                continue;
            }
        };
        for model in &candidates {
            tried += 1;
            let attempt = probe_model(
                adapter.as_ref(),
                model,
                format,
                checked_at,
                opts.timeout,
                key_proven,
            )
            .await;
            add_usage(&mut tokens, &attempt.usage);
            let mut record = attempt.record.clone();
            record.error = record.error.map(&clean);
            report.records.push((model.clone(), record));
            let done = attempt.record.error.is_none() || attempt.fatal;
            last = Some((model.clone(), attempt));
            if done {
                break;
            }
        }
        let (model, attempt) = last.expect("at least one candidate was tried");
        let ok = attempt.record.error.is_none();
        let detail = if ok {
            let count = match &report.listed {
                Ok(n) => format!("{n} models"),
                Err(why) => format!("model list: {why}"),
            };
            let fields = if attempt.record.usage_fields.is_empty() {
                "none".to_string()
            } else {
                attempt.record.usage_fields.join(",")
            };
            format!(
                "{model}; {count}; streaming ok; tool call ok; usage {fields}; tokens in {} out {}",
                tokens.input, tokens.output
            )
        } else {
            let more = if tried > 1 {
                format!(" (tried {tried} models)")
            } else {
                String::new()
            };
            clean(format!(
                "{model}; {}{more}",
                attempt.record.error.as_deref().unwrap_or("failed")
            ))
        };
        report.formats.push(FormatReport {
            format,
            model: Some(model),
            ok,
            detail,
            tokens,
        });
    }
    let data = crate::decisions::DecisionsData::default();
    let cat_provider = decisions.catalogue.provider(&entry.id);
    let mut models = crate::decisions::capable_models(entry, decisions.catalogue, &CapabilityFile::default(), decisions.settings);
    models.extend(decisions.models.iter().cloned());
    models.sort();
    models.dedup();
    for model in models {
        let cat_model = cat_provider.and_then(|p| p.model(&model));
        let path = cat_model.and_then(|m| m.decisions_path.as_deref())
            .or_else(|| decisions.settings.and_then(|s| s.decisions_path.as_deref()));
        let served = entry.model_or_default(&model);
        let url = crate::decisions::resolve_url(entry.base_for(&served), path, &data, &entry.id);
        let outcome = match crate::decisions::DecisionsClient::new(opts.timeout) {
            Ok(client) => crate::decisions::probe(&client, entry, key, &model, &url).await,
            Err(error) => crate::decisions::DecisionReport { model: model.clone(), ok: false, probability: None, latency_ms: 0, error: Some(clean(describe(&error))), tokens: Usage::default() },
        };
        let mut outcome = outcome;
        if outcome.tokens.cost_usd.is_none() { outcome.tokens.cost_usd = served.price.and_then(|p| crate::provider::cost(&p, &outcome.tokens)); }
        outcome.error = outcome.error.map(&clean);
        // A decisions-only record is inconclusive, so apply_capabilities ignores its tools and streaming.
        let index = report.records.iter().position(|(id, _)| id == &model).unwrap_or_else(|| {
            let note = outcome.error.clone().unwrap_or_else(|| "decisions probe only".into());
            report.records.push((model.clone(), failed_record(checked_at, served.format, note)));
            report.records.len() - 1
        });
        report.records[index].1.decisions = Some(outcome.ok);
        report.decisions.push(outcome);
    }
    report
}

/// `GET /models` through the provider's default format.
async fn list_models(
    entry: &ProviderEntry,
    key: Option<&Secret>,
    timeout: Duration,
) -> Result<Vec<String>, ProviderError> {
    let adapter = connect_format(entry, entry.format, key.cloned())?;
    match tokio::time::timeout(timeout, adapter.list_models()).await {
        Ok(result) => result,
        Err(_) => Err(timed_out(timeout)),
    }
}

/// The adapter for `format`: `wire::connect` picks by model, so probe with a model of that format.
fn connect_format(
    entry: &ProviderEntry,
    format: WireFormat,
    key: Option<Secret>,
) -> Result<Arc<dyn Provider>, ProviderError> {
    let mut model = entry.model_or_default("");
    model.format = format;
    wire::connect(entry, &model, key)
}

fn timed_out(timeout: Duration) -> ProviderError {
    ProviderError::Network {
        detail: format!("timed out after {}s", timeout.as_secs()),
    }
}

/// The wire formats to probe: the one of `--model`, else every format the catalogue's models
/// use (the provider's own when it lists none), in a fixed order.
fn formats_to_probe(entry: &ProviderEntry, only: Option<&str>) -> Vec<WireFormat> {
    let mut formats = Vec::new();
    match only {
        Some(model) => formats.push(entry.model_or_default(model).format),
        None => {
            for m in &entry.models {
                if !formats.contains(&m.format) {
                    formats.push(m.format);
                }
            }
            if formats.is_empty() {
                formats.push(entry.format);
            }
        }
    }
    formats.sort_by_key(|f| format_name(*f));
    formats
}

/// The models to try for `format`, best first: the cheapest the key reaches (a free model
/// wins, ties keep the catalogue's order), at most `attempts` of them. `only` is `--model`.
/// Models the provider reports but the catalogue lacks follow the catalogue's.
pub fn pick_candidates(
    entry: &ProviderEntry,
    format: WireFormat,
    only: Option<&str>,
    listed: &[String],
    attempts: usize,
) -> Vec<String> {
    if let Some(model) = only {
        return vec![model.to_string()];
    }
    let mut models: Vec<_> = entry
        .models
        .iter()
        .filter(|m| m.format == format && m.caps.tools)
        .collect();
    // What the key reaches, unless the catalogue and the live list share nothing (a stale
    // snapshot): then the catalogue is all there is to go on.
    let reached: Vec<_> = models
        .iter()
        .copied()
        .filter(|m| listed.iter().any(|id| id == &m.id))
        .collect();
    if !reached.is_empty() {
        models = reached;
    }
    let rank =
        |m: &crate::provider::ModelEntry| m.price.map_or(f64::INFINITY, |p| p.input + p.output);
    models.sort_by(|a, b| rank(a).total_cmp(&rank(b)));
    let mut ids: Vec<String> = models
        .iter()
        .take(attempts.max(1))
        .map(|m| m.id.clone())
        .collect();
    // Models the provider reports and the catalogue does not know come last: they cover a
    // provider without catalogue entries and a key that cannot use the catalogue's models.
    if entry.format == format {
        for id in listed {
            if ids.len() >= attempts.max(1) {
                break;
            }
            if !ids.contains(id) && entry.model(id).is_none() {
                ids.push(id.clone());
            }
        }
    }
    ids
}

struct Attempt {
    record: CapabilityRecord,
    usage: Usage,
    /// Trying another model of the same provider cannot help.
    fatal: bool,
}

fn probe_request(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.to_string(),
        system: vec![Part::Text(
            "You are a connectivity probe. Answer only by calling the tool.".into(),
        )],
        messages: vec![Message::user(PROBE_PROMPT)],
        tools: vec![ToolSpec {
            name: PROBE_TOOL.into(),
            description: "Report that the probe ran.".into(),
            schema: json!({
                "type": "object",
                "properties": {"status": {"type": "string"}},
                "required": ["status"]
            }),
        }],
        max_output: Some(PROBE_MAX_OUTPUT),
        session: Some(PROBE_SESSION.into()),
        ..Default::default()
    }
}

async fn probe_model(
    provider: &dyn Provider,
    model: &str,
    format: WireFormat,
    checked_at: u64,
    timeout: Duration,
    key_proven: bool,
) -> Attempt {
    let req = probe_request(model);
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    let run = async {
        let stream = provider.stream(&req).await?;
        let counted: EventStream = Box::pin(stream.inspect(move |event| {
            if !matches!(event, Ok(StreamEvent::Done { .. })) {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        }));
        collect(counted).await
    };
    let outcome = match tokio::time::timeout(timeout, run).await {
        Ok(result) => result,
        Err(_) => Err(timed_out(timeout)),
    };
    match outcome {
        Err(e) => Attempt {
            // Once the model list accepted the key, a refusal is about this model.
            fatal: matches!(e, ProviderError::QuotaExhausted { .. })
                || (!key_proven && matches!(e, ProviderError::Auth)),
            record: failed_record(
                checked_at,
                format,
                if key_proven && e == ProviderError::Auth {
                    "auth (the key, or its access to this model, was refused)".to_string()
                } else {
                    describe(&e)
                },
            ),
            usage: Usage::default(),
        },
        Ok(turn) => {
            let call = turn.message.parts.iter().find_map(|part| match part {
                Part::ToolCall { name, args, .. } if name == PROBE_TOOL => Some(args),
                _ => None,
            });
            let error = match call {
                Some(args) if args.is_object() => None,
                Some(_) => Some("tool call arguments are not a JSON object".to_string()),
                None => Some(format!("no tool call returned (stopped: {:?})", turn.stop)),
            };
            Attempt {
                record: CapabilityRecord {
                    checked_at,
                    streaming: seen.load(Ordering::Relaxed) > 0,
                    tool_calls: error.is_none(),
                    decisions: None,
                    parallel_tool_calls: None,
                    usage_fields: usage_fields(turn.usage.as_ref()),
                    format,
                    error,
                },
                usage: turn.usage.unwrap_or_default(),
                fatal: false,
            }
        }
    }
}

fn usage_fields(usage: Option<&Usage>) -> Vec<String> {
    let Some(u) = usage else { return Vec::new() };
    [
        ("input", u.input),
        ("output", u.output),
        ("cache_read", u.cache_read),
        ("cache_write", u.cache_write),
        ("reasoning", u.reasoning),
    ]
    .into_iter()
    .filter(|(_, n)| *n > 0)
    .map(|(name, _)| name.to_string())
    .collect()
}

fn failed_record(checked_at: u64, format: WireFormat, error: String) -> CapabilityRecord {
    CapabilityRecord {
        checked_at,
        streaming: false,
        tool_calls: false,
        decisions: None,
        parallel_tool_calls: None,
        usage_fields: Vec::new(),
        format,
        error: Some(error),
    }
}

/// The short reason shown after `fail`.
pub fn describe(e: &ProviderError) -> String {
    let text = match e {
        ProviderError::Auth => "auth".to_string(),
        ProviderError::RateLimited { .. } => "rate limited".to_string(),
        ProviderError::QuotaExhausted { .. } => "quota exhausted".to_string(),
        ProviderError::ContextTooLong => "context too long".to_string(),
        ProviderError::BadRequest { message } => format!("bad request: {message}"),
        ProviderError::Server { status } => format!("server error {status}"),
        ProviderError::Network { detail } => format!("network: {detail}"),
        ProviderError::Decode { detail } => format!("decode: {detail}"),
    };
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(240)
        .collect()
}

// ---- cached catalogue ----

/// `cache/catalogue.json` when it parses and is newer than `newer_than` (the binary, which
/// carries the embedded snapshot); `None` otherwise.
pub fn cached_catalogue(cache_dir: &Path, newer_than: Option<SystemTime>) -> Option<Catalogue> {
    let path = cache_dir.join(CATALOGUE_FILE);
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
    if newer_than.is_some_and(|binary| modified < binary) {
        return None;
    }
    let catalogue: Catalogue = serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
    (!catalogue.providers.is_empty()).then_some(catalogue)
}

/// The catalogue the registry is built from: the refreshed copy in `cache_dir` when it is
/// newer than this binary, else the embedded snapshot.
pub fn effective_catalogue(cache_dir: &Path) -> Catalogue {
    let binary = std::env::current_exe()
        .and_then(std::fs::metadata)
        .and_then(|m| m.modified())
        .ok();
    cached_catalogue(cache_dir, binary).unwrap_or_else(|| catalogue::embedded().clone())
}

/// Fetches `url` (models.dev), runs the snapshot filter and writes `cache_dir/catalogue.json`.
pub async fn refresh_catalogue(
    client: &reqwest::Client,
    url: &str,
    cache_dir: &Path,
) -> Result<FilterReport, String> {
    let resp = client
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("fetching {url}: {e}"))?;
    let raw: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("reading {url}: {e}"))?;
    let (catalogue, report) = catalogue::filter(&raw)?;
    if catalogue.providers.is_empty() {
        return Err(format!(
            "{url} held no usable providers; the cached catalogue is unchanged"
        ));
    }
    let text = catalogue::to_snapshot(&catalogue).map_err(|e| e.to_string())?;
    write_atomic(&cache_dir.join(CATALOGUE_FILE), &text)
        .map_err(|e| format!("writing {}: {e}", cache_dir.join(CATALOGUE_FILE).display()))?;
    Ok(report)
}

/// Scratch folders for tests.
#[cfg(test)]
pub(crate) mod scratch {
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A scratch folder under the system temp directory, removed on drop.
    pub(crate) struct TempDir(std::path::PathBuf);

    impl TempDir {
        pub(crate) fn new() -> Self {
            static COUNT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "teff-probe-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::scratch::TempDir;
    use super::*;
    use crate::catalogue::Price;
    use crate::provider::{Capabilities, ModelEntry};

    fn model(id: &str, format: WireFormat, price: Option<(f64, f64)>, tools: bool) -> ModelEntry {
        ModelEntry {
            id: id.into(),
            format,
            base_url: None,
            context: 0,
            max_output: 0,
            price: price.map(|(input, output)| Price {
                input,
                output,
                cache_read: None,
                cache_write: None,
            }),
            caps: Capabilities {
                image_input: false,
                tools,
                parallel_tools: tools,
                reasoning: false,
                cache_breakpoints: false,
            },
        }
    }

    fn entry(models: Vec<ModelEntry>) -> ProviderEntry {
        ProviderEntry {
            id: "gw".into(),
            name: "gw".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            key_env: vec![],
            format: WireFormat::ChatCompletions,
            local: false,
            headers: Default::default(),
            models,
        }
    }

    fn record(at: u64, error: Option<&str>) -> CapabilityRecord {
        CapabilityRecord {
            checked_at: at,
            streaming: true,
            tool_calls: error.is_none(),
            decisions: None,
            parallel_tool_calls: None,
            usage_fields: vec!["input".into(), "output".into()],
            format: WireFormat::ChatCompletions,
            error: error.map(String::from),
        }
    }

    #[test]
    fn capability_file_round_trips() {
        let dir = TempDir::new();
        let path = dir.path().join("cache").join(CAPABILITIES_FILE);
        let mut file = CapabilityFile::default();
        file.insert("openrouter", "vendor/model:free", record(100, None));
        let mut failed = record(100, Some("auth"));
        failed.parallel_tool_calls = Some(false);
        file.insert("deepseek", "chat", failed);
        file.save(&path).unwrap();

        let back = CapabilityFile::load(&path);
        assert_eq!(back, file);
        assert_eq!(
            back.get("openrouter", "vendor/model:free")
                .unwrap()
                .checked_at,
            100
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"openrouter/vendor/model:free\""), "{text}");
        assert!(!text.contains("\"error\": null"), "{text}");
        assert!(!dir.path().join("cache").join("capabilities.tmp").exists());
    }

    #[test]
    fn unreadable_file_is_empty_and_last_check_uses_the_newest_run() {
        let dir = TempDir::new();
        let path = dir.path().join(CAPABILITIES_FILE);
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(CapabilityFile::load(&path), CapabilityFile::default());
        assert_eq!(
            CapabilityFile::load(&dir.path().join("none.json")),
            CapabilityFile::default()
        );

        let mut file = CapabilityFile::default();
        assert_eq!(file.last_check("gw"), None);
        file.insert("gw", "old", record(100, Some("auth")));
        file.insert("gw", "new", record(200, None));
        file.insert("gw", "new2", record(200, None));
        file.insert("other", "m", record(900, Some("x")));
        assert_eq!(file.last_check("gw"), Some(LastCheck { at: 200, ok: true }));
        file.insert("gw", "new2", record(200, Some("rate limited")));
        assert_eq!(
            file.last_check("gw"),
            Some(LastCheck { at: 200, ok: true })
        );
        file.remove_provider("gw");
        assert_eq!(file.last_check("gw"), None);
        assert!(file.get("other", "m").is_some());
    }

    #[test]
    fn conclusive_records() {
        assert!(record(1, None).conclusive());
        // The stream worked and the model did not call the tool: that is the model's answer.
        assert!(record(1, Some("no tool call returned")).conclusive());
        let mut broken = record(1, Some("auth"));
        broken.streaming = false;
        assert!(!broken.conclusive());
    }

    #[test]
    fn cheapest_model_wins_free_first_ties_keep_catalogue_order() {
        let e = entry(vec![
            model("paid", WireFormat::ChatCompletions, Some((0.5, 1.0)), true),
            model(
                "free-b",
                WireFormat::ChatCompletions,
                Some((0.0, 0.0)),
                true,
            ),
            model(
                "free-a",
                WireFormat::ChatCompletions,
                Some((0.0, 0.0)),
                true,
            ),
            model(
                "no-tools",
                WireFormat::ChatCompletions,
                Some((0.0, 0.0)),
                false,
            ),
            model("unpriced", WireFormat::ChatCompletions, None, true),
            model("claude", WireFormat::Messages, Some((3.0, 15.0)), true),
        ]);
        let chat = pick_candidates(&e, WireFormat::ChatCompletions, None, &[], 10);
        assert_eq!(chat, ["free-b", "free-a", "paid", "unpriced"]);
        assert_eq!(
            pick_candidates(&e, WireFormat::ChatCompletions, None, &[], 2),
            ["free-b", "free-a"]
        );
        assert_eq!(
            pick_candidates(&e, WireFormat::Messages, None, &[], 3),
            ["claude"]
        );
        assert!(pick_candidates(&e, WireFormat::Gemini, None, &[], 3).is_empty());
        assert_eq!(
            pick_candidates(&e, WireFormat::ChatCompletions, Some("anything"), &[], 3),
            ["anything"]
        );
    }

    #[test]
    fn candidates_prefer_what_the_key_reaches() {
        let e = entry(vec![
            model(
                "free-a",
                WireFormat::ChatCompletions,
                Some((0.0, 0.0)),
                true,
            ),
            model("paid", WireFormat::ChatCompletions, Some((1.0, 1.0)), true),
        ]);
        let listed = vec!["paid".to_string(), "other".to_string()];
        assert_eq!(
            pick_candidates(&e, WireFormat::ChatCompletions, None, &listed, 3),
            ["paid", "other"]
        );
        assert_eq!(
            pick_candidates(&e, WireFormat::ChatCompletions, None, &listed, 1),
            ["paid"]
        );
        // Nothing in common (a stale snapshot): the catalogue order stands.
        let stale = vec!["unknown".to_string()];
        assert_eq!(
            pick_candidates(&e, WireFormat::ChatCompletions, None, &stale, 3),
            ["free-a", "paid", "unknown"]
        );
        // A provider the catalogue knows no models of: the models it reports.
        let bare = entry(vec![]);
        assert_eq!(
            pick_candidates(&bare, WireFormat::ChatCompletions, None, &stale, 3),
            ["unknown"]
        );
        assert!(pick_candidates(&bare, WireFormat::Messages, None, &stale, 3).is_empty());
    }

    #[test]
    fn formats_follow_the_models() {
        let e = entry(vec![
            model("a", WireFormat::Responses, None, true),
            model("b", WireFormat::ChatCompletions, None, true),
            model("c", WireFormat::Responses, None, true),
        ]);
        assert_eq!(
            formats_to_probe(&e, None),
            [WireFormat::ChatCompletions, WireFormat::Responses]
        );
        assert_eq!(formats_to_probe(&e, Some("a")), [WireFormat::Responses]);
        // An id the catalogue does not list takes the provider's format.
        assert_eq!(
            formats_to_probe(&e, Some("zzz")),
            [WireFormat::ChatCompletions]
        );
        assert_eq!(
            formats_to_probe(&entry(vec![]), None),
            [WireFormat::ChatCompletions]
        );
    }

    #[test]
    fn usage_fields_list_only_what_came_back() {
        assert!(usage_fields(None).is_empty());
        let u = Usage {
            input: 10,
            output: 2,
            cache_read: 5,
            reasoning: 1,
            ..Default::default()
        };
        assert_eq!(
            usage_fields(Some(&u)),
            ["input", "output", "cache_read", "reasoning"]
        );
    }

    #[test]
    fn cached_catalogue_needs_to_be_newer_than_the_binary() {
        let dir = TempDir::new();
        assert!(cached_catalogue(dir.path(), None).is_none());
        let text = catalogue::to_snapshot(catalogue::embedded()).unwrap();
        std::fs::write(dir.path().join(CATALOGUE_FILE), &text).unwrap();
        let now = SystemTime::now();
        assert!(cached_catalogue(dir.path(), None).is_some());
        assert!(cached_catalogue(dir.path(), Some(now - Duration::from_secs(3600))).is_some());
        assert!(cached_catalogue(dir.path(), Some(now + Duration::from_secs(3600))).is_none());
        std::fs::write(dir.path().join(CATALOGUE_FILE), "{}").unwrap();
        assert!(cached_catalogue(dir.path(), None).is_none());
    }

    #[test]
    fn describe_is_one_short_line() {
        assert_eq!(describe(&ProviderError::Auth), "auth");
        let long = ProviderError::BadRequest {
            message: format!("line one\nline two {}", "x".repeat(400)),
        };
        let text = describe(&long);
        assert!(
            !text.contains('\n') && text.chars().count() <= 240,
            "{text}"
        );
    }
}
