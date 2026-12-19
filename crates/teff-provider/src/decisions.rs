use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use serde::ser::{SerializeMap, SerializeStruct};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use crate::Usage;
use crate::catalogue::{Catalogue, CatalogueModel};
use crate::error::{ProviderError, parse_reset};
use crate::http::{self, KeyHeader};
use crate::keys::Secret;
use crate::probe::{CapabilityFile, CapabilityRecord};
use crate::provider::{ProviderEntry, ProviderSettings};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WireKind {
    Choice,
    Score,
    Noul,
}

// [SOT:judge:wire] Ordered state, questions and criteria encode as JSON objects.
#[derive(Debug, Clone)]
pub struct DecisionsRequest {
    pub model: String,
    pub state: Vec<(String, String)>,
    pub questions: Vec<WireQuestion>,
}

#[derive(Debug, Clone)]
pub struct WireQuestion {
    pub name: String,
    pub kind: WireKind,
    pub instructions: String,
    pub criteria: Vec<(String, String)>,
}

struct Ordered<'a, T>(&'a [(String, T)]);

impl<T: Serialize> Serialize for Ordered<'_, T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(self.0.len()))?;
        for (key, value) in self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

impl Serialize for WireQuestion {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut out =
            s.serialize_struct("Question", if self.kind == WireKind::Noul { 2 } else { 3 })?;
        out.serialize_field("type", &self.kind)?;
        out.serialize_field("instructions", &self.instructions)?;
        if self.kind != WireKind::Noul {
            out.serialize_field("criteria", &Ordered(&self.criteria))?;
        }
        out.end()
    }
}

impl Serialize for DecisionsRequest {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut out = s.serialize_struct("DecisionsRequest", 3)?;
        out.serialize_field("model", &self.model)?;
        out.serialize_field("state", &Ordered(&self.state))?;
        let questions: Vec<_> = self.questions.iter().map(|q| (q.name.clone(), q)).collect();
        out.serialize_field("questions", &Ordered(&questions))?;
        out.end()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum WireAnswer {
    Labelled(BTreeMap<String, f32>),
    Noul(f32),
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct WireUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    pub cost: Option<f64>,
}

impl WireUsage {
    pub fn usage(&self) -> Usage {
        Usage {
            input: self.input_tokens,
            output: self.output_tokens,
            cost_usd: self.cost,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecisionsResponse {
    pub model: String,
    pub answers: BTreeMap<String, WireAnswer>,
    pub usage: Option<WireUsage>,
}

/// One place that serves typed decisions: a provider, its model and the path of its endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DecisionSource {
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DecisionsData {
    pub default_path: String,
    /// The path of a provider whose endpoint differs from the default.
    #[serde(rename = "paths")]
    pub providers: BTreeMap<String, String>,
}

impl Default for DecisionsData {
    fn default() -> Self {
        serde_json::from_str(include_str!("../catalogue/decisions.json"))
            .expect("valid decisions data")
    }
}

/// A supported family of decision models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Family {
    GeminiDecision,
    Jev,
}

impl Family {
    pub const ALL: [Family; 2] = [Family::GeminiDecision, Family::Jev];

    pub fn as_str(self) -> &'static str {
        match self {
            Family::GeminiDecision => "gemini-decision",
            Family::Jev => "jev",
        }
    }
}

/// The decision model taken from a provider's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picked {
    /// The id as the provider lists it.
    pub id: String,
    pub family: Family,
    /// Digits and dots; empty for an alias.
    pub version: String,
    pub alias: bool,
}

/// The request shape a family is asked with by its direct provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionWire {
    Gemini,
    Typed,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FamilyDef {
    pub wire: DecisionWire,
    /// The catalogue id of the family's own provider.
    pub direct: String,
}

/// One entry of the decision-provider list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ListedProvider {
    /// The catalogue id.
    pub id: String,
    /// The decisions endpoint of each family it serves.
    #[serde(default)]
    pub paths: BTreeMap<Family, String>,
}

// [SOT:judge:provider-list] The decision providers in their order, and the families.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DecisionProviders {
    pub providers: Vec<ListedProvider>,
    pub families: BTreeMap<Family, FamilyDef>,
}

impl Default for DecisionProviders {
    fn default() -> Self {
        serde_json::from_str(include_str!("../catalogue/decisions.json"))
            .expect("valid decision providers")
    }
}

impl DecisionProviders {
    pub fn provider(&self, id: &str) -> Option<&ListedProvider> {
        self.providers.iter().find(|p| p.id == id)
    }
}

/// The ids in `cache/models/<provider>.json` (`{"fetched_at":..,"models":[..]}`); unreadable reads as none.
pub fn cached_model_ids(cache_dir: &Path, provider: &str) -> Vec<String> {
    crate::model_list::cached(cache_dir, provider).map(|f| f.models).unwrap_or_default()
}

pub fn resolve_url(
    base_url: &str,
    path: Option<&str>,
    data: &DecisionsData,
    provider_id: &str,
) -> String {
    let path = path
        .or_else(|| data.providers.get(provider_id).map(String::as_str))
        .unwrap_or(&data.default_path);
    if reqwest::Url::parse(path).is_ok() {
        return path.to_string();
    }
    reqwest::Url::parse(base_url)
        .and_then(|base| base.join(path))
        .map(String::from)
        .unwrap_or_else(|_| format!("{}{path}", base_url.trim_end_matches('/')))
}

// [SOT:judge:capable] A conclusive probe overrides catalogue and provider path flags.
pub fn judge_capable(
    model: &CatalogueModel,
    record: Option<&CapabilityRecord>,
    settings: Option<&ProviderSettings>,
) -> bool {
    record.and_then(|r| r.decisions).unwrap_or_else(|| {
        model.decisions_path.is_some()
            || model.output_modalities.iter().any(|m| m == "decisions")
            || settings.is_some_and(|s| s.decisions_path.is_some())
    })
}

pub fn capable_models(
    entry: &ProviderEntry,
    catalogue: &Catalogue,
    file: &CapabilityFile,
    settings: Option<&ProviderSettings>,
) -> Vec<String> {
    let provider = catalogue.provider(&entry.id);
    let mut ids: BTreeSet<String> = entry.models.iter().map(|m| m.id.clone()).collect();
    if let Some(p) = provider {
        ids.extend(p.models.iter().map(|m| m.id.clone()));
    }
    ids.extend(
        file.of_provider(&entry.id)
            .filter(|(id, _)| *id != "*")
            .map(|(id, _)| id.to_string()),
    );
    ids.into_iter()
        .filter(|id| {
            let record = file.get(&entry.id, id);
            match provider.and_then(|p| p.model(id)) {
                Some(model) => judge_capable(model, record, settings),
                None => record
                    .and_then(|r| r.decisions)
                    .unwrap_or_else(|| settings.is_some_and(|s| s.decisions_path.is_some())),
            }
        })
        .collect()
}

pub struct DecisionsClient {
    client: reqwest::Client,
    timeout: Duration,
}

impl DecisionsClient {
    pub fn new(timeout: Duration) -> Result<Self, ProviderError> {
        Ok(Self {
            client: http::client()?,
            timeout,
        })
    }

    // [SOT:judge:client] One HTTP execution, bounded across headers and body, without retries.
    pub async fn decide(
        &self,
        entry: &ProviderEntry,
        key: Option<&Secret>,
        url: &str,
        req: &DecisionsRequest,
    ) -> Result<DecisionsResponse, ProviderError> {
        self.decide_with_reset(entry, key, url, req).await.0
    }

    pub async fn decide_with_reset(
        &self,
        entry: &ProviderEntry,
        key: Option<&Secret>,
        url: &str,
        req: &DecisionsRequest,
    ) -> (Result<DecisionsResponse, ProviderError>, Option<SystemTime>) {
        let mut reset = None;
        let result = self.execute(entry, key, url, req, &mut reset).await;
        (result, reset)
    }

    async fn execute(
        &self,
        entry: &ProviderEntry,
        key: Option<&Secret>,
        url: &str,
        req: &DecisionsRequest,
        reset: &mut Option<SystemTime>,
    ) -> Result<DecisionsResponse, ProviderError> {
        let body = serde_json::to_string(req).map_err(|_| malformed())?;
        let request = http::post_json(
            entry,
            key,
            KeyHeader::Bearer,
            url,
            &body,
            None,
            "teff-judge",
            &[],
        )
        .map_err(|_| ProviderError::BadRequest {
            message: "invalid decisions request".into(),
        })?;
        let run = async {
            let response = self.client.execute(request).await.map_err(network)?;
            let status = response.status().as_u16();
            *reset = parse_reset(response.headers(), SystemTime::now());
            match status {
                401 | 403 => return Err(ProviderError::Auth),
                429 => return Err(ProviderError::RateLimited { reset: *reset }),
                500..=599 => return Err(ProviderError::Server { status }),
                200 => {}
                _ => {
                    return Err(ProviderError::BadRequest {
                        message: "decisions request refused; next: check the judge model and base URL in the provider settings, then retry".into(),
                    });
                }
            }
            let bytes = response.bytes().await.map_err(network)?;
            let value: Value = serde_json::from_slice(&bytes).map_err(|_| malformed())?;
            let answers = value
                .get("answers")
                .and_then(Value::as_object)
                .ok_or_else(malformed)?;
            let mut decoded = BTreeMap::new();
            for q in &req.questions {
                let Some(answer) = answers.get(&q.name) else {
                    continue;
                };
                let expected = match q.kind {
                    WireKind::Choice => "choice",
                    WireKind::Score => "score",
                    WireKind::Noul => "noul",
                };
                if answer.get("type").and_then(Value::as_str) != Some(expected) {
                    continue;
                }
                let parsed = if q.kind == WireKind::Noul {
                    answer
                        .get("noul")
                        .and_then(Value::as_f64)
                        .map(|p| p as f32)
                        .filter(|p| p.is_finite())
                        .map(WireAnswer::Noul)
                } else {
                    answer
                        .get("probabilities")
                        .and_then(|p| serde_json::from_value(p.clone()).ok())
                        .map(WireAnswer::Labelled)
                };
                if let Some(parsed) = parsed {
                    decoded.insert(q.name.clone(), parsed);
                }
            }
            Ok(DecisionsResponse {
                model: value
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or(&req.model)
                    .to_string(),
                answers: decoded,
                usage: value
                    .get("usage")
                    .and_then(|u| serde_json::from_value(u.clone()).ok()),
            })
        };
        tokio::time::timeout(self.timeout, run)
            .await
            .unwrap_or_else(|_| {
                Err(ProviderError::Network {
                    detail: "timeout".into(),
                })
            })
    }
}

fn malformed() -> ProviderError {
    ProviderError::Decode {
        detail: "malformed decisions reply".into(),
    }
}

fn network(error: reqwest::Error) -> ProviderError {
    ProviderError::Network {
        detail: if error.is_timeout() {
            "timeout"
        } else {
            "connection"
        }
        .into(),
    }
}

#[derive(Debug, Clone)]
pub struct DecisionReport {
    pub model: String,
    pub ok: bool,
    pub probability: Option<f32>,
    pub latency_ms: u64,
    pub error: Option<String>,
    pub tokens: Usage,
}

impl DecisionReport {
    pub fn line(&self) -> String {
        if self.ok {
            format!(
                "judge: ok {} (p={:.3}, {} ms)",
                self.model,
                self.probability.unwrap_or_default(),
                self.latency_ms
            )
        } else {
            format!(
                "judge: failed {}: {}",
                self.model,
                self.error.as_deref().unwrap_or("malformed reply")
            )
        }
    }
}

pub async fn probe(
    client: &DecisionsClient,
    entry: &ProviderEntry,
    key: Option<&Secret>,
    model: &str,
    url: &str,
) -> DecisionReport {
    let req = DecisionsRequest {
        model: model.into(),
        state: vec![("card".into(), "The sky is blue on a clear day.".into())],
        questions: vec![
            WireQuestion {
                name: "q0".into(),
                kind: WireKind::Choice,
                instructions: "What colour is the sky?".into(),
                criteria: vec![
                    ("0_blue".into(), "blue".into()),
                    ("1_green".into(), "green".into()),
                ],
            },
            WireQuestion {
                name: "q1".into(),
                kind: WireKind::Noul,
                instructions: "The sky is blue on a clear day.".into(),
                criteria: vec![],
            },
        ],
    };
    let start = Instant::now();
    let result = client.decide(entry, key, url, &req).await;
    let mut report = DecisionReport {
        model: model.into(),
        ok: false,
        probability: None,
        latency_ms: start.elapsed().as_millis() as u64,
        error: None,
        tokens: Usage::default(),
    };
    match result {
        Err(error) => report.error = Some(crate::probe::describe(&error)),
        Ok(reply) => {
            report.tokens = reply.usage.map(|u| u.usage()).unwrap_or_default();
            let choice_ok = match reply.answers.get("q0") {
                Some(WireAnswer::Labelled(p)) => {
                    p.len() == 2
                        && req.questions[0].criteria.iter().all(|(label, _)| {
                            p.get(label)
                                .is_some_and(|v| v.is_finite() && (0.0..=1.0).contains(v))
                        })
                        && (p.values().map(|p| f64::from(*p)).sum::<f64>() - 1.0).abs() <= 0.05
                }
                _ => false,
            };
            report.probability = match reply.answers.get("q1") {
                Some(WireAnswer::Noul(p)) => Some(*p),
                _ => None,
            };
            report.ok = choice_ok && report.probability.is_some_and(|p| p > 0.5 && p <= 1.0);
            if !report.ok {
                report.error = Some(
                    "expected labelled probabilities summing to 1 and true noul above 0.5".into(),
                );
            }
        }
    }
    report
}
