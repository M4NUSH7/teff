mod chat;
mod messages;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use reqwest::header::{CONTENT_TYPE, HeaderValue};
use reqwest::{Client, Method, Request, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::classify;
use crate::http::{self, RetryPolicy};
use crate::wire::{chat::ChatCompletions, messages::Messages};
use crate::{
    CacheTtl, ChatRequest, ModelEntry, ProviderEntry, ProviderError, Secret, ToolChoice, Usage,
};

pub use support::{BatchSupport, Shape, parse_support, support_for};

#[derive(Debug, Clone)]
pub struct BatchRequest {
    pub custom_id: String,
    pub request: ChatRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchHandle {
    pub remote_id: String,
    pub shape: Shape,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchState {
    InProgress { done: u32, total: u32 },
    Ended,
    Failed(String),
    Expired,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatchReply {
    pub text: String,
    pub usage: Usage,
    pub model_served: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatchResult {
    pub custom_id: String,
    pub outcome: Result<BatchReply, String>,
}

#[derive(Debug, thiserror::Error)]
pub enum BatchError {
    #[error("provider does not support batches")]
    Unsupported,
    #[error("too many batch requests (limit {limit})")]
    TooMany { limit: u32 },
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error("could not decode batch: {0}")]
    Decode(String),
}

enum Adapter {
    Chat(ChatCompletions),
    Messages(Messages),
}

// [SOT:batch:client] Single-shot batches share adapter bodies, headers and HTTP policy.
pub struct BatchClient {
    support: BatchSupport,
    base: Url,
    key: Option<Secret>,
    client: Client,
    adapter: Adapter,
    template: Request,
    order: Mutex<BTreeMap<String, Vec<String>>>,
}

impl BatchClient {
    pub fn new(
        mut entry: ProviderEntry,
        key: Option<Secret>,
        model: &ModelEntry,
    ) -> Result<Self, BatchError> {
        let support = support_for(&entry.id).ok_or(BatchError::Unsupported)?;
        let base = Url::parse(entry.base_for(model).trim_end_matches('/'))
            .map_err(|_| BatchError::Decode("invalid batch base URL".into()))?;
        if base.cannot_be_a_base() {
            return Err(BatchError::Decode("invalid batch base URL".into()));
        }
        entry.models.retain(|m| m.id != model.id);
        entry.models.push(model.clone());
        let client = http::client()?;
        let req = ChatRequest {
            model: model.id.clone(),
            system: Vec::new(),
            messages: Vec::new(),
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            cache: Vec::new(),
            max_output: None,
            effort: None,
            parallel_tools: None,
            session: None,
            cache_ttl: CacheTtl::FiveMinutes,
        };
        let adapter = match support.shape {
            Shape::ChatCompletionsFile => Adapter::Chat(ChatCompletions::with_client(
                entry,
                key.clone(),
                client.clone(),
            )),
            Shape::MessagesBatch => {
                Adapter::Messages(Messages::with_client(entry, key.clone(), client.clone()))
            }
        };
        let template = match &adapter {
            Adapter::Chat(a) => a.build_request(&req, ""),
            Adapter::Messages(a) => a.build_request(&req, ""),
        }
        .map_err(|e| clean_provider(e, key.as_ref()))?;
        Ok(Self {
            support,
            base,
            key,
            client,
            adapter,
            template,
            order: Mutex::new(BTreeMap::new()),
        })
    }

    pub fn support(&self) -> &BatchSupport {
        &self.support
    }

    pub async fn submit(&self, reqs: &[BatchRequest]) -> Result<BatchHandle, BatchError> {
        if reqs.len() > self.support.max_requests as usize {
            return Err(BatchError::TooMany {
                limit: self.support.max_requests,
            });
        }
        if reqs.is_empty() {
            return Err(BatchError::Decode("no requests".into()));
        }
        let mut ids = BTreeSet::new();
        for r in reqs {
            if r.custom_id.is_empty() || !ids.insert(&r.custom_id) {
                return Err(BatchError::Decode(
                    "custom ids must be nonempty and unique".into(),
                ));
            }
        }
        let result = match self.support.shape {
            Shape::ChatCompletionsFile => chat::submit(self, reqs).await,
            Shape::MessagesBatch => messages::submit(self, reqs).await,
        };
        let remote_id = result.map_err(|e| self.clean(e))?;
        self.order
            .lock()
            .map_err(|_| decode("batch order unavailable"))?
            .insert(
                remote_id.clone(),
                reqs.iter().map(|r| r.custom_id.clone()).collect(),
            );
        Ok(BatchHandle {
            remote_id,
            shape: self.support.shape,
            count: reqs.len() as u32,
        })
    }

    pub async fn poll(&self, h: &BatchHandle) -> Result<BatchState, BatchError> {
        self.check_handle(h)?;
        let data = self
            .json(Method::GET, &self.batch_url(h, &[]), None)
            .await?;
        let state = match h.shape {
            Shape::ChatCompletionsFile => chat::state(&data),
            Shape::MessagesBatch => messages::state(&data),
        }
        .map_err(|e| self.clean(e))?;
        Ok(match state {
            BatchState::Failed(message) => BatchState::Failed(self.redact(&message)),
            other => other,
        })
    }

    pub async fn fetch(&self, h: &BatchHandle) -> Result<Vec<BatchResult>, BatchError> {
        self.check_handle(h)?;
        let results = match h.shape {
            Shape::ChatCompletionsFile => chat::fetch(self, h).await,
            Shape::MessagesBatch => messages::fetch(self, h).await,
        }
        .map_err(|e| self.clean(e))?;
        let mut seen = BTreeSet::new();
        for r in &results {
            if !seen.insert(&r.custom_id) {
                return Err(decode("duplicate custom id in batch results"));
            }
        }
        let order = self
            .order
            .lock()
            .map_err(|_| decode("batch order unavailable"))?;
        let mut results = if let Some(ids) = order.get(&h.remote_id) {
            let mut by_id: BTreeMap<_, _> = results
                .into_iter()
                .map(|r| (r.custom_id.clone(), r))
                .collect();
            ids.iter()
                .map(|id| {
                    by_id.remove(id).unwrap_or_else(|| BatchResult {
                        custom_id: id.clone(),
                        outcome: Err("no result returned".into()),
                    })
                })
                .collect()
        } else {
            results
        };
        for r in &mut results {
            if let Err(message) = &mut r.outcome {
                *message = self.redact(message);
            }
        }
        Ok(results)
    }

    pub async fn cancel(&self, h: &BatchHandle) -> Result<(), BatchError> {
        self.check_handle(h)?;
        let result = self
            .text(Method::POST, &self.batch_url(h, &["cancel"]), None)
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(BatchError::Provider(ProviderError::BadRequest { message }))
                if already_finished(&message) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn check_handle(&self, h: &BatchHandle) -> Result<(), BatchError> {
        if h.shape != self.support.shape || h.remote_id.is_empty() {
            return Err(decode("invalid batch handle"));
        }
        Ok(())
    }

    fn body(&self, req: &ChatRequest) -> Result<Value, BatchError> {
        let text = match &self.adapter {
            Adapter::Chat(a) => a.body(req),
            Adapter::Messages(a) => a.body(req),
        }?;
        let mut body: Value = serde_json::from_str(&text).map_err(decode)?;
        let obj = body
            .as_object_mut()
            .ok_or_else(|| decode("request body is not an object"))?;
        obj.remove("stream");
        obj.remove("stream_options");
        Ok(body)
    }

    fn url(&self, parts: &[&str]) -> Url {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(parts.iter().copied());
        }
        url
    }

    fn batch_url(&self, h: &BatchHandle, tail: &[&str]) -> Url {
        let mut parts = match h.shape {
            Shape::ChatCompletionsFile => vec!["batches", h.remote_id.as_str()],
            Shape::MessagesBatch => vec!["messages", "batches", h.remote_id.as_str()],
        };
        parts.extend_from_slice(tail);
        self.url(&parts)
    }

    async fn text(
        &self,
        method: Method,
        url: &Url,
        body: Option<(&str, &str)>,
    ) -> Result<String, BatchError> {
        // Upload and create are POSTs with a body and must not be sent twice; cancel has none.
        let policy = if method == Method::POST && body.is_some() {
            RetryPolicy {
                retries: 0,
                ..RetryPolicy::default()
            }
        } else {
            RetryPolicy::default()
        };
        let response = http::send(
            &self.client,
            match &self.adapter {
                Adapter::Chat(a) => crate::Provider::id(a),
                Adapter::Messages(a) => crate::Provider::id(a),
            },
            || {
                let mut req =
                    self.template
                        .try_clone()
                        .ok_or_else(|| ProviderError::BadRequest {
                            message: "batch request cannot be cloned".into(),
                        })?;
                *req.method_mut() = method.clone();
                *req.url_mut() = url.clone();
                *req.body_mut() = body.map(|(text, _)| text.to_owned().into());
                if let Some((_, content_type)) = body {
                    req.headers_mut().insert(
                        CONTENT_TYPE,
                        HeaderValue::from_str(content_type).map_err(|_| {
                            ProviderError::BadRequest {
                                message: "invalid content type".into(),
                            }
                        })?,
                    );
                }
                Ok(req)
            },
            policy,
            self.key.as_ref(),
            classify,
        )
        .await
        .map_err(|e| clean_provider(e, self.key.as_ref()))?;
        response
            .text()
            .await
            .map_err(|e| http::network(&e, self.key.as_ref()).into())
    }

    async fn json(
        &self,
        method: Method,
        url: &Url,
        body: Option<&Value>,
    ) -> Result<Value, BatchError> {
        let body = body.map(Value::to_string);
        let text = self
            .text(
                method,
                url,
                body.as_deref().map(|s| (s, "application/json")),
            )
            .await?;
        serde_json::from_str(&text).map_err(|e| self.clean(decode(e)))
    }

    fn redact(&self, text: &str) -> String {
        self.key
            .as_ref()
            .map_or_else(|| text.to_owned(), |k| k.redact(text))
    }

    fn clean(&self, e: BatchError) -> BatchError {
        match e {
            BatchError::Decode(message) => BatchError::Decode(self.redact(&message)),
            BatchError::Provider(e) => BatchError::Provider(clean_provider(e, self.key.as_ref())),
            other => other,
        }
    }
}

fn clean_provider(e: ProviderError, key: Option<&Secret>) -> ProviderError {
    let redact = |s: String| key.map_or_else(|| s.clone(), |k| k.redact(&s));
    match e {
        ProviderError::BadRequest { message } => ProviderError::BadRequest {
            message: redact(message),
        },
        ProviderError::Network { detail } => ProviderError::Network {
            detail: redact(detail),
        },
        ProviderError::Decode { detail } => ProviderError::Decode {
            detail: redact(detail),
        },
        other => other,
    }
}

fn already_finished(message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    (text.contains("already") || text.contains("cannot cancel"))
        && [
            "completed",
            "ended",
            "finished",
            "cancelled",
            "canceled",
            "expired",
            "failed",
        ]
        .iter()
        .any(|state| text.contains(state))
}

fn decode(e: impl std::fmt::Display) -> BatchError {
    BatchError::Decode(e.to_string())
}

fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str, BatchError> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| decode(format!("missing or invalid {key}")))
}

fn count(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn progress(done: u64, total: u64) -> Result<BatchState, BatchError> {
    Ok(BatchState::InProgress {
        done: u32::try_from(done).map_err(decode)?,
        total: u32::try_from(total).map_err(decode)?,
    })
}

fn lines(text: &str) -> impl Iterator<Item = Result<Value, BatchError>> + '_ {
    text.lines()
        .filter(|s| !s.trim().is_empty())
        .map(|s| serde_json::from_str(s).map_err(decode))
}

fn message(error: &Value) -> String {
    error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.pointer("/error/message").and_then(Value::as_str))
        .or_else(|| error.as_str())
        .unwrap_or("request failed")
        .to_owned()
}
