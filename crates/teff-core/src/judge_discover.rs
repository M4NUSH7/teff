//! Finds the decision model of every provider of the decision list that has a key.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use teff_gate::judge::JudgeMode;
use teff_provider::decision_family::{self, ListEntry};
use teff_provider::decisions::{
    DecisionProviders, DecisionSource, DecisionWire, DecisionsClient, Family, FamilyDef, Picked, probe,
};
use teff_provider::gemini_decision::{GeminiAnswer, GeminiClient, GeminiError, GeminiQuestion, GeminiRequest};
use teff_provider::provider::is_decisions;
use teff_provider::{ProviderEntry, Registry, Secret};

use crate::config::Settings;
use crate::judge_source::{self, Book, Inputs, Probe};

/// Takes the latest model of a family from a list; tests supply their own.
pub type PickFn = Arc<dyn Fn(Family, &[ListEntry]) -> Option<Picked> + Send + Sync>;

pub fn default_pick() -> PickFn {
    Arc::new(decision_family::pick)
}

/// The cached list of `provider` as entries; empty when nothing is cached.
pub fn listed(cache_dir: &Path, provider: &str) -> Vec<ListEntry> {
    teff_provider::model_list::cached_entries(cache_dir, provider)
}

/// The vault id of the key typed on the decision-provider row itself.
pub fn row_key_id(provider: &str) -> String {
    format!("decisions-{provider}")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    NoKey,
    /// No list yet, or the probe has not answered.
    Checking,
    /// The list holds no model of a supported family.
    NoModel,
    Ok,
    /// The probe failed, with its reason.
    Rejected(String),
}

/// Where the key that was used came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyFrom {
    Row,
    Provider,
    Local,
}

/// One provider of the list and one family it serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub provider: String,
    /// `None` for a provider that serves no family.
    pub family: Option<Family>,
    pub picked: Option<Picked>,
    pub state: State,
    pub key_from: Option<KeyFrom>,
    /// Unix seconds of the last probe.
    pub checked_at: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discovery {
    pub found: Vec<Found>,
    /// The provider that serves each family.
    pub serving: BTreeMap<Family, String>,
    /// Trace lines, one for each model that changed.
    pub changes: Vec<String>,
}

/// The row's own key, else the key of `/providers`; a local provider needs none; `None, None` is not set up.
pub(crate) fn key_of(
    entry: &ProviderEntry,
    key: &(dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync),
    row_key: &(dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync),
) -> (Option<Secret>, Option<KeyFrom>) {
    if let Some(secret) = row_key(entry) {
        return (Some(secret), Some(KeyFrom::Row));
    }
    match key(entry) {
        Some(secret) => (Some(secret), Some(KeyFrom::Provider)),
        None => (None, entry.local.then_some(KeyFrom::Local)),
    }
}

/// The provider `judge.provider` names; `None` for `auto`.
pub(crate) fn named(settings: &Settings) -> Option<&str> {
    let id = settings.config.judge.provider.trim();
    (!id.is_empty() && id != "auto").then_some(id)
}

/// One provider to search, the families it may serve and their endpoints.
struct Source {
    id: String,
    paths: BTreeMap<Family, String>,
    families: Vec<Family>,
    /// Defined by the user, outside the bundled list.
    custom: bool,
}

/// The bundled list in its order, then the user's own decision providers by id.
fn sources(i: &Inputs<'_>, list: &DecisionProviders, registry: &Registry) -> Vec<Source> {
    let mut out: Vec<Source> = list
        .providers
        .iter()
        .map(|p| Source {
            id: p.id.clone(),
            paths: p.paths.clone(),
            families: p.paths.keys().copied().collect(),
            custom: false,
        })
        .collect();
    let settings = &i.settings.config.providers;
    let mut own: Vec<&ProviderEntry> = registry
        .providers()
        .filter(|e| is_decisions(e) || settings.get(&e.id).is_some_and(|s| s.decisions_path.is_some()))
        .filter(|e| list.provider(&e.id).is_none())
        .collect();
    own.sort_by(|a, b| a.id.cmp(&b.id));
    out.extend(own.into_iter().map(|e| Source {
        id: e.id.clone(),
        paths: BTreeMap::new(),
        families: Family::ALL.to_vec(),
        custom: true,
    }));
    out
}

/// The model of `family`, or why there is none to probe.
fn model_of(i: &Inputs<'_>, entry: &ProviderEntry, custom: bool, family: Family) -> Result<Picked, State> {
    if custom && !entry.models.is_empty() {
        let own: Vec<ListEntry> =
            entry.models.iter().map(|m| ListEntry { id: m.id.clone(), ..Default::default() }).collect();
        if let Some(picked) = (i.pick)(family, &own) {
            return Ok(picked);
        }
        // a named model of no known family is asked the typed way
        let other = (i.pick)(Family::GeminiDecision, &own);
        return match (family, other) {
            (Family::Jev, None) => {
                Ok(Picked { id: own[0].id.clone(), family, version: String::new(), alias: false })
            }
            _ => Err(State::NoModel),
        };
    }
    let entries = listed(i.cache_dir, &entry.id);
    if entries.is_empty() {
        return Err(State::Checking);
    }
    (i.pick)(family, &entries).ok_or(State::NoModel)
}

/// What one probe needs besides the model.
struct Target<'a> {
    entry: &'a ProviderEntry,
    key: Option<&'a Secret>,
    def: Option<&'a FamilyDef>,
    path: Option<String>,
}

/// The fixed one-question probe in the wire of the family's own provider.
async fn gemini_probe(i: &Inputs<'_>, target: &Target<'_>, model: &str) -> Result<(), String> {
    let request = GeminiRequest {
        model: model.into(),
        input: vec!["The sky is blue on a clear day.".into()],
        questions: vec![(
            "r0q0".into(),
            GeminiQuestion::Noul {
                instructions: "The sky is blue on a clear day.".into(),
                true_description: "The statement is true.".into(),
                false_description: "The statement is false.".into(),
            },
        )],
    };
    let client = GeminiClient::new().map_err(|_| "no http client".to_string())?;
    let timeout = Duration::from_millis(i.settings.config.judge.timeout_ms);
    let reply = client.decide(target.entry, target.key, &request, timeout).await.map_err(|e| match e {
        GeminiError::Auth => "auth".to_string(),
        GeminiError::RateLimited { .. } => "rate limited".to_string(),
        GeminiError::Server { status } => format!("server error {status}"),
        GeminiError::Timeout => "timeout".to_string(),
        GeminiError::Network => "connection".to_string(),
        _ => "no valid reply".to_string(),
    })?;
    match reply.answers.get("r0q0") {
        Some(GeminiAnswer::Noul(p)) if *p > 0.5 => Ok(()),
        _ => Err("expected a true noul above 0.5".into()),
    }
}

async fn typed_probe(i: &Inputs<'_>, target: &Target<'_>, model: &str) -> Result<(), String> {
    let timeout = Duration::from_millis(i.settings.config.judge.timeout_ms);
    let client = DecisionsClient::new(timeout).map_err(|_| "no http client".to_string())?;
    let source =
        DecisionSource { provider: target.entry.id.clone(), model: None, path: target.path.clone() };
    let url = judge_source::source_url(i, target.entry, &source, model);
    let report = probe(&client, target.entry, target.key, model, &url).await;
    if report.ok { Ok(()) } else { Err(report.error.unwrap_or_default()) }
}

async fn run_probe(i: &Inputs<'_>, target: &Target<'_>, model: &str) -> Probe {
    let gemini = target.def.is_some_and(|d| d.wire == DecisionWire::Gemini && d.direct == target.entry.id);
    let result = if gemini {
        gemini_probe(i, target, model).await
    } else {
        typed_probe(i, target, model).await
    };
    Probe {
        provider: target.entry.id.clone(),
        id: model.to_string(),
        ok: result.is_ok(),
        reason: result.err().map(|reason| judge_source::short(&reason, target.key)),
        at: i.now,
        key_tag: tag_of(target.key),
    }
}

fn tag_of(key: Option<&Secret>) -> String {
    judge_source::key_tag(&[key.map_or("", |k| k.expose())])
}

/// The last probe of `model` while it is still good, else a new one when `ask` allows it.
async fn checked(
    i: &Inputs<'_>,
    target: &Target<'_>,
    model: &str,
    book: &mut Book,
    new: &mut Vec<Probe>,
    ask: bool,
) -> Option<Probe> {
    let tag = tag_of(target.key);
    let known = book.probe_of(&target.entry.id, model, &tag).filter(|p| !i.force && p.fresh(i.now));
    if let Some(known) = known {
        return Some(known.clone());
    }
    if !ask {
        return None;
    }
    let probe = run_probe(i, target, model).await;
    book.keep(probe.clone());
    new.push(probe.clone());
    Some(probe)
}

/// The row of `provider` and `family` that was written last.
fn row_of<'a>(rows: &'a [Found], provider: &str, family: Family) -> Option<&'a Found> {
    rows.iter().find(|f| f.provider == provider && f.family == Some(family))
}

/// The last part of an id: `typesafe/jev-1.16` reads `jev-1.16`.
fn short_id(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

// [SOT:judge:provider-choice] The named provider alone, else the family's direct provider, then the list order.
fn choose(found: &[Found], family: Family, direct: &str, named: Option<&str>) -> Option<String> {
    let passed: Vec<&str> = found
        .iter()
        .filter(|f| f.family == Some(family) && f.state == State::Ok)
        .map(|f| f.provider.as_str())
        .filter(|id| named.is_none_or(|n| n == *id))
        .collect();
    passed.iter().find(|id| **id == direct).or_else(|| passed.first()).map(|id| id.to_string())
}

// [SOT:judge:discover] The list read, the pick and the probe of every provider with a key; nothing else is sent.
pub async fn discover(i: &Inputs<'_>) -> Discovery {
    sweep(i, None).await
}

/// [`discover`] with no new probe for `asked`, the family the caller has probed itself.
pub(crate) async fn sweep(i: &Inputs<'_>, asked: Option<Family>) -> Discovery {
    let mut out = Discovery::default();
    if i.settings.config.judge.mode == JudgeMode::Off {
        return out;
    }
    let settings = crate::providers::provider_settings(&i.settings.config);
    let Ok(registry) = Registry::from_catalogue(i.catalogue, &settings) else {
        return out;
    };
    let list = DecisionProviders::default();
    let named = named(i.settings);
    let mut book = judge_source::read_book(i.cache_dir);
    let before = book.found.clone();
    let mut new: Vec<Probe> = Vec::new();
    for source in sources(i, &list, &registry) {
        let Some(entry) = registry.provider(&source.id) else {
            continue;
        };
        let (key, key_from) = key_of(entry, i.key, i.row_key);
        let row = |family: Option<Family>, picked: Option<Picked>, state: State, checked_at: Option<u64>| Found {
            provider: source.id.clone(),
            family,
            picked,
            state,
            key_from,
            checked_at,
        };
        if source.families.is_empty() {
            let state = if key_from.is_none() { State::NoKey } else { State::NoModel };
            out.found.push(row(None, None, state, None));
            continue;
        }
        for &family in &source.families {
            if key_from.is_none() {
                out.found.push(row(Some(family), None, State::NoKey, None));
                continue;
            }
            let picked = match model_of(i, entry, source.custom, family) {
                Ok(picked) => picked,
                Err(state) => {
                    out.found.push(row(Some(family), None, state, None));
                    continue;
                }
            };
            let ask = named.is_none_or(|n| n == source.id) && asked != Some(family);
            let target = Target {
                entry,
                key: key.as_ref(),
                def: list.families.get(&family),
                path: source.paths.get(&family).cloned(),
            };
            let probed = checked(i, &target, &picked.id, &mut book, &mut new, ask).await;
            let previous = row_of(&before, &source.id, family);
            let in_use = previous.filter(|f| f.state == State::Ok).and_then(|f| f.picked.as_ref());
            let mut next = match &probed {
                Some(p) if p.ok => row(Some(family), Some(picked.clone()), State::Ok, Some(p.at)),
                Some(p) => {
                    let reason = p.reason.clone().unwrap_or_default();
                    row(Some(family), Some(picked.clone()), State::Rejected(reason), Some(p.at))
                }
                None => match previous.filter(|f| f.picked.is_some()) {
                    Some(f) => row(Some(family), f.picked.clone(), f.state.clone(), f.checked_at),
                    None => row(Some(family), Some(picked.clone()), State::Checking, None),
                },
            };
            // the model in use stays until the later one has passed its probe
            if next.state != State::Ok
                && let Some(old) = in_use.filter(|old| old.id != picked.id)
                && listed(i.cache_dir, &entry.id).iter().any(|e| e.id == old.id)
            {
                match checked(i, &target, &old.id, &mut book, &mut new, ask).await {
                    Some(p) if p.ok => next = row(Some(family), Some(old.clone()), State::Ok, Some(p.at)),
                    Some(_) => {}
                    None => next = row(Some(family), Some(old.clone()), State::Ok, previous.and_then(|f| f.checked_at)),
                }
            }
            if next.state == State::Ok
                && let (Some(old), Some(now)) = (in_use, &next.picked)
                && old.id != now.id
            {
                let (old, now) = (short_id(&old.id), short_id(&now.id));
                out.changes.push(format!("decision model: {old} -> {now} ({})", source.id));
            }
            out.found.push(next);
        }
    }
    for (family, def) in &list.families {
        if let Some(provider) = choose(&out.found, *family, &def.direct, named) {
            out.serving.insert(*family, provider);
        }
    }
    if i.write_cache && (!new.is_empty() || out.found != before) {
        // read again: a resolution may have written its choice meanwhile
        let mut latest = judge_source::read_book(i.cache_dir);
        latest.found.clone_from(&out.found);
        for probe in new {
            latest.keep(probe);
        }
        judge_source::write_book(i.cache_dir, &latest);
    }
    out
}
