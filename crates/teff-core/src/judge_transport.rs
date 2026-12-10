//! The seam between the remote judge and the wire that carries its questions.

use std::time::{Duration, Instant, SystemTime};

use futures_util::future::{BoxFuture, join_all};
use teff_gate::judge::{JudgeRequest, JudgeUsage};
use teff_gate::labels::probabilities_from_labels;
use teff_gate::protocol::Kind;
use teff_provider::catalogue::Price;
use teff_provider::decisions::{DecisionsClient, DecisionsResponse, WireAnswer};
use teff_provider::{ProviderEntry, ProviderError, Secret};

use crate::judge_remote::build_request;

/// The vendor behind a transport: Google (Gemini Decision) or Jev (the gateways and custom providers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Google,
    Jev,
}

impl Source {
    /// `"google"` or `"jev"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Jev => "jev",
        }
    }

    /// `"Google"` or `"Jev"`.
    pub fn vendor(self) -> &'static str {
        match self {
            Self::Google => "Google",
            Self::Jev => "Jev",
        }
    }
}

// [SOT:judge:source-of] The catalogue provider id `google` is source Google; every other id is Jev.
pub fn source_of(provider_id: &str) -> Source {
    if provider_id == "google" {
        Source::Google
    } else {
        Source::Jev
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TransportError {
    Auth,
    RateLimited { retry_after: Option<Duration> },
    Server { status: u16 },
    Timeout,
    LimitExceeded { rule: String },
    Blocked { code: String },
    Malformed,
    Unavailable(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportLimits {
    pub max_items: usize,
    pub max_questions: usize,
    pub max_tokens: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransportReply {
    pub model: String,
    /// `answers[i][j]`: the probabilities of question `j` of request `i`; `None` when missing or malformed.
    pub answers: Vec<Vec<Option<Vec<f32>>>>,
    pub usage: Option<JudgeUsage>,
}

// [SOT:judge:transport] One wire that answers the typed questions of a batch of judge requests.
pub trait DecisionTransport: Send + Sync {
    fn source(&self) -> Source;
    fn model(&self) -> &str;
    fn limits(&self) -> TransportLimits;
    fn send<'a>(
        &'a self,
        reqs: &'a [JudgeRequest<'a>],
        timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>>;
}

/// The Jev wire (`DecisionsClient`) behind the transport trait.
pub struct JevTransport {
    entry: ProviderEntry,
    key: Option<Secret>,
    url: String,
    model: String,
    price: Option<Price>,
    rpm: Option<u32>,
    client: DecisionsClient,
}

type Answered = (String, Vec<Option<Vec<f32>>>, Option<JudgeUsage>);

impl JevTransport {
    pub fn new(
        entry: ProviderEntry,
        key: Option<Secret>,
        url: String,
        model: String,
        price: Option<Price>,
        rpm: Option<u32>,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            entry,
            key,
            url,
            model,
            price,
            rpm,
            // The largest allowed `judge_timeout_ms`; each call is bounded by its own timeout.
            client: DecisionsClient::new(Duration::from_millis(30_000))?,
        })
    }

    async fn one(
        &self,
        req: &JudgeRequest<'_>,
        left: Duration,
    ) -> Result<Answered, TransportError> {
        if tokio::time::timeout(left, teff_provider::pace::wait(&self.entry.id, self.rpm))
            .await
            .is_err()
        {
            return Err(TransportError::Timeout);
        }
        let wire = build_request(&self.model, req);
        let call = self.client.decide_with_reset(&self.entry, self.key.as_ref(), &self.url, &wire);
        let Ok((result, _)) = tokio::time::timeout(left, call).await else {
            return Err(TransportError::Timeout);
        };
        match result {
            Err(ProviderError::Decode { .. }) => Ok((String::new(), vec![None; req.questions.len()], None)),
            Err(error) => Err(transport_error(error)),
            Ok(reply) => {
                let answers = answers(req, &reply);
                let usage = usage(&reply, self.price);
                Ok((reply.model, answers, usage))
            }
        }
    }
}

impl DecisionTransport for JevTransport {
    fn source(&self) -> Source {
        source_of(&self.entry.id)
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn limits(&self) -> TransportLimits {
        TransportLimits {
            max_items: 1,
            max_questions: 12,
            max_tokens: 800,
        }
    }

    fn send<'a>(
        &'a self,
        reqs: &'a [JudgeRequest<'a>],
        timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        Box::pin(async move {
            let began = Instant::now();
            let mut replies = Vec::with_capacity(reqs.len());
            let mut base = 0;
            for chunk in reqs.chunks(4) {
                let left = timeout.saturating_sub(began.elapsed());
                let futures = chunk.iter().map(|req| self.one(req, left));
                let results = join_all(futures).await;
                replies.extend(results.into_iter().enumerate().map(|(k, r)| (base + k, r)));
                base += chunk.len();
            }
            replies.sort_by_key(|(i, _)| *i);
            let mut model = self.model.clone();
            let mut usage = None;
            let mut answers = Vec::with_capacity(replies.len());
            for (i, result) in replies {
                let (reply_model, reply_answers, reply_usage) = result?;
                if i == 0 {
                    model = reply_model;
                    usage = reply_usage;
                }
                answers.push(reply_answers);
            }
            Ok(TransportReply {
                model,
                answers,
                usage,
            })
        })
    }
}

fn transport_error(error: ProviderError) -> TransportError {
    match error {
        ProviderError::Auth => TransportError::Auth,
        ProviderError::RateLimited { reset } | ProviderError::QuotaExhausted { reset } => {
            TransportError::RateLimited {
                retry_after: reset.and_then(|t| t.duration_since(SystemTime::now()).ok()),
            }
        }
        ProviderError::Server { status } => TransportError::Server { status },
        ProviderError::Network { detail } if detail == "timeout" => TransportError::Timeout,
        _ => TransportError::Unavailable("connection"),
    }
}

fn answers(req: &JudgeRequest<'_>, reply: &DecisionsResponse) -> Vec<Option<Vec<f32>>> {
    req.questions
        .iter()
        .enumerate()
        .map(|(i, q)| match (q.kind, reply.answers.get(&format!("q{i}"))) {
            (Kind::Noul, Some(WireAnswer::Noul(p))) if p.is_finite() => {
                Some(vec![p.clamp(0.0, 1.0)])
            }
            (Kind::Choice | Kind::Score, Some(WireAnswer::Labelled(p))) => {
                probabilities_from_labels(q, p).ok()
            }
            _ => None,
        })
        .collect()
}

fn usage(reply: &DecisionsResponse, price: Option<Price>) -> Option<JudgeUsage> {
    reply.usage.as_ref().map(|u| JudgeUsage {
        input_tokens: u.input_tokens,
        output_tokens: u.output_tokens,
        cost_usd: u
            .cost
            .or_else(|| price.and_then(|p| teff_provider::provider::cost(&p, &u.usage()))),
    })
}
