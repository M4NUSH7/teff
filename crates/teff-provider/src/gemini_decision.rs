//! The Gemini Decision REST wire: one request of typed questions, one reply of probabilities.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use reqwest::header::HeaderMap;
use serde::ser::{SerializeMap, SerializeStruct};
use serde::{Serialize, Serializer};
use serde_json::{Value, json};

use crate::error::parse_reset;
use crate::http::{self, KeyHeader};
use crate::wire::gemini::GEMINI_KEY_HEADER;
use crate::{ProviderEntry, ProviderError, Secret};

pub const GEMINI_DECISION_MODEL: &str = "gemini-decision-1";
pub const MAX_QUESTIONS: usize = 1000;
pub const MAX_INPUT_TOKENS: usize = 262_144;
pub const INPUT_USD_PER_MTOK: f64 = 0.10;

const BLOCKED_CODES: [&str; 5] = [
    "safety",
    "prohibited_content",
    "blocklist",
    "image_safety",
    "content_blocked",
];
const LIMIT_WORDS: [&str; 4] = ["limit", "exceed", "too many", "maximum"];

/// `base_url` without a trailing slash plus `/decisions`.
pub fn endpoint(base_url: &str) -> String {
    format!("{}/decisions", base_url.trim_end_matches('/'))
}

/// Dollars for `input_tokens` of input; there are no output tokens.
pub fn cost_usd(input_tokens: u64) -> f64 {
    input_tokens as f64 * INPUT_USD_PER_MTOK / 1e6
}

// [SOT:judge:gemini-wire] The request of one Gemini Decision call: text blocks and keyed typed questions.
#[derive(Debug, Clone, PartialEq)]
pub struct GeminiRequest {
    pub input: Vec<String>,
    pub questions: Vec<(String, GeminiQuestion)>,
}

impl GeminiRequest {
    /// Refuses a bad or duplicate key, a bad question, option or level count and the option `none_of_the_above`.
    pub fn validate(&self) -> Result<(), GeminiError> {
        if !(1..=MAX_QUESTIONS).contains(&self.questions.len()) {
            return Err(GeminiError::BadRequest);
        }
        let mut seen = BTreeSet::new();
        for (key, question) in &self.questions {
            let key_ok = (1..=64).contains(&key.len())
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            let question_ok = match question {
                GeminiQuestion::Noul { .. } => true,
                GeminiQuestion::Choice { options, .. } => {
                    (2..=255).contains(&options.len())
                        && options.iter().all(|(k, _)| k != "none_of_the_above")
                }
                GeminiQuestion::Score { levels, .. } => (2..=255).contains(&levels.len()),
            };
            if !key_ok || !question_ok || !seen.insert(key) {
                return Err(GeminiError::BadRequest);
            }
        }
        Ok(())
    }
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

impl Serialize for GeminiRequest {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let input: Vec<Value> = self
            .input
            .iter()
            .map(|text| json!({"type": "text", "text": text}))
            .collect();
        let mut out = s.serialize_struct("GeminiRequest", 3)?;
        out.serialize_field("model", GEMINI_DECISION_MODEL)?;
        out.serialize_field("input", &input)?;
        out.serialize_field("questions", &Ordered(&self.questions))?;
        out.end()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GeminiQuestion {
    Noul {
        instructions: String,
        true_description: String,
        false_description: String,
    },
    Choice {
        instructions: String,
        options: Vec<(String, String)>,
    },
    Score {
        instructions: String,
        levels: Vec<String>,
    },
}

impl GeminiQuestion {
    fn kind(&self) -> &'static str {
        match self {
            Self::Noul { .. } => "noul",
            Self::Choice { .. } => "choice",
            Self::Score { .. } => "score",
        }
    }

    // None when the answer has another type or does not fit this question.
    fn decode(&self, answer: &Value) -> Option<GeminiAnswer> {
        if answer.get("type").and_then(Value::as_str) != Some(self.kind()) {
            return None;
        }
        match self {
            Self::Noul { .. } => answer
                .get("noul")
                .and_then(Value::as_f64)
                .filter(|p| (0.01..=0.99).contains(p))
                .map(|p| GeminiAnswer::Noul(p as f32)),
            Self::Choice { options, .. } => {
                let given = answer.get("probabilities")?.as_object()?;
                let mut decoded = BTreeMap::new();
                for (key, _) in options {
                    decoded.insert(key.clone(), probability(given.get(key)?)?);
                }
                let sum: f32 = decoded.values().sum();
                ((sum - 1.0).abs() <= 0.05).then_some(GeminiAnswer::Choice(decoded))
            }
            Self::Score { levels, .. } => {
                let values = match answer.get("probabilities")? {
                    Value::Array(items) => items.iter().map(probability).collect(),
                    Value::Object(items) => items
                        .iter()
                        .map(|(k, v)| Some((k.parse::<i64>().ok()?, probability(v)?)))
                        .collect::<Option<BTreeMap<_, _>>>()
                        .map(|ordered| ordered.into_values().collect()),
                    _ => None,
                };
                values
                    .filter(|v: &Vec<f32>| v.len() == levels.len())
                    .map(GeminiAnswer::Score)
            }
        }
    }
}

fn probability(value: &Value) -> Option<f32> {
    value.as_f64().map(|p| p as f32).filter(|p| (0.0..=1.0).contains(p))
}

impl Serialize for GeminiQuestion {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut out = s.serialize_struct("GeminiQuestion", 3)?;
        out.serialize_field("type", self.kind())?;
        match self {
            Self::Noul {
                instructions,
                true_description,
                false_description,
            } => {
                out.serialize_field("instructions", instructions)?;
                let criteria = json!({
                    "true_description": true_description,
                    "false_description": false_description,
                });
                out.serialize_field("criteria", &criteria)?;
            }
            Self::Choice {
                instructions,
                options,
            } => {
                out.serialize_field("instructions", instructions)?;
                out.serialize_field("criteria", &Ordered(options))?;
            }
            Self::Score {
                instructions,
                levels,
            } => {
                out.serialize_field("instructions", instructions)?;
                out.serialize_field("criteria", levels)?;
            }
        }
        out.end()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GeminiAnswer {
    Noul(f32),
    Choice(BTreeMap<String, f32>),
    Score(Vec<f32>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeminiReply {
    pub answers: BTreeMap<String, GeminiAnswer>,
    pub input_tokens: Option<u64>,
}

// [SOT:judge:gemini-error] Every documented failure of the wire, typed so the router can split, switch or wait.
#[derive(Debug, Clone, PartialEq)]
pub enum GeminiError {
    Auth,
    RateLimited { retry_after: Option<Duration> },
    Server { status: u16 },
    Timeout,
    Network,
    LimitExceeded { rule: String },
    Blocked { code: String },
    BadRequest,
    Malformed,
}

pub struct GeminiClient {
    client: reqwest::Client,
}

impl GeminiClient {
    pub fn new() -> Result<Self, ProviderError> {
        Ok(Self {
            client: http::client()?,
        })
    }

    // [SOT:judge:gemini-client] One POST to the decisions endpoint with the key header, bounded by `timeout`.
    pub async fn decide(
        &self,
        entry: &ProviderEntry,
        key: Option<&Secret>,
        req: &GeminiRequest,
        timeout: Duration,
    ) -> Result<GeminiReply, GeminiError> {
        req.validate()?;
        let body = serde_json::to_string(req).map_err(|_| GeminiError::BadRequest)?;
        let request = http::post_json(
            entry,
            key,
            KeyHeader::Named(GEMINI_KEY_HEADER),
            &endpoint(&entry.base_url),
            &body,
            None,
            "teff-judge",
            &[],
        )
        .map_err(|_| GeminiError::BadRequest)?;
        let run = async {
            let response = self.client.execute(request).await.map_err(transport)?;
            let status = response.status().as_u16();
            match status {
                200 => {}
                401 | 403 => return Err(GeminiError::Auth),
                429 => {
                    let headers = response.headers().clone();
                    let body = response.text().await.unwrap_or_default();
                    return Err(GeminiError::RateLimited {
                        retry_after: retry_after(&headers, &body),
                    });
                }
                500..=599 => return Err(GeminiError::Server { status }),
                400 => {
                    let body = response.text().await.unwrap_or_default();
                    let body = match key {
                        Some(k) => k.redact(&body),
                        None => body,
                    };
                    return Err(refusal(&body));
                }
                _ => return Err(GeminiError::BadRequest),
            }
            let bytes = response.bytes().await.map_err(transport)?;
            reply(&bytes, req)
        };
        tokio::time::timeout(timeout, run)
            .await
            .unwrap_or(Err(GeminiError::Timeout))
    }
}

fn transport(error: reqwest::Error) -> GeminiError {
    if error.is_timeout() {
        GeminiError::Timeout
    } else {
        GeminiError::Network
    }
}

fn reply(bytes: &[u8], req: &GeminiRequest) -> Result<GeminiReply, GeminiError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| GeminiError::Malformed)?;
    let answers = value
        .get("answers")
        .and_then(Value::as_object)
        .ok_or(GeminiError::Malformed)?;
    Ok(GeminiReply {
        answers: req
            .questions
            .iter()
            .filter_map(|(key, q)| Some((key.clone(), q.decode(answers.get(key)?)?)))
            .collect(),
        input_tokens: value.pointer("/usage/input_tokens").and_then(Value::as_u64),
    })
}

// The error of a 400, from a body that already has the key redacted.
fn refusal(body: &str) -> GeminiError {
    let value: Value = serde_json::from_str(body).unwrap_or_default();
    let text = |path| value.pointer(path).and_then(Value::as_str);
    if let Some(code) = text("/error/code").filter(|c| BLOCKED_CODES.contains(c)) {
        return GeminiError::Blocked { code: code.into() };
    }
    match text("/error/message") {
        Some(message) if names_limit(message) => GeminiError::LimitExceeded {
            rule: message.into(),
        },
        _ => GeminiError::BadRequest,
    }
}

fn names_limit(message: &str) -> bool {
    let message = message.to_lowercase();
    LIMIT_WORDS.iter().any(|word| message.contains(word))
}

// The longer of the `retry-after` header and any `retryDelay` in the error details.
fn retry_after(headers: &HeaderMap, body: &str) -> Option<Duration> {
    let now = SystemTime::now();
    let header = parse_reset(headers, now).and_then(|at| at.duration_since(now).ok());
    let value: Value = serde_json::from_str(body).unwrap_or_default();
    value
        .pointer("/error/details")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|detail| detail.get("retryDelay").and_then(Value::as_str))
        .filter_map(|delay| delay.trim_end_matches('s').parse::<f64>().ok())
        .filter_map(|secs| Duration::try_from_secs_f64(secs).ok())
        .chain(header)
        .max()
}
