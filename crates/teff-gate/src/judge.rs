use crate::ask::Use;
use serde::{Deserialize, Serialize};
use crate::protocol::{Answer, Card, Decoded, Question};

/// Which tier answered a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tier {
    Remote,
    // The scripted slot; its stored value stays 'laya' (migration 0015 CHECK) until the table is renamed.
    #[serde(rename = "laya")] // stored value of the scripted tier
    Scripted,
    Fallback,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Remote => "remote",
            Self::Scripted => "laya", // stored value of the scripted tier
            Self::Fallback => "fallback",
        }
    }
}

/// `judge.mode`: which tiers may answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JudgeMode {
    #[default]
    Auto,
    Remote,
    Off,
}

impl JudgeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Remote => "remote",
            Self::Off => "off",
        }
    }

    /// The mode the asker runs under: without `judge.consent` no card can reach a remote tier.
    pub fn with_remote_consent(self, remote_ok: bool) -> Self {
        match (self, remote_ok) {
            (Self::Auto | Self::Remote, false) => Self::Off,
            (mode, _) => mode,
        }
    }
}

/// What one tier takes in a call: questions per item and tokens per card (card plus context).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_questions: usize,
    pub max_card_tokens: usize,
}

/// The harness context block that rides with a card to a tier that leaves the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JudgeContext {
    pub text: String,
    pub sha: String,
}

pub trait ContextSource: Send + Sync {
    fn context(&self, use_: Use, card: &Card) -> Option<JudgeContext>;
}

pub trait Redactor: Send + Sync {
    fn redact(&self, text: &str) -> String;
}

pub struct JudgeRequest<'a> {
    pub use_: Use,
    pub card: &'a Card,
    pub questions: &'a [Question],
    pub context: Option<&'a JudgeContext>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JudgeUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JudgeReply {
    pub answers: Vec<Answer>,
    pub usage: Option<JudgeUsage>,
    pub provider: String,
    pub model: String,
    pub latency_ms: u64,
}

/// A transport failure: the item stays pending and the next tier gets it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JudgeError {
    Unavailable(&'static str),
    Auth,
    RateLimited,
    Server,
    Timeout,
}

/// [SOT:judge:trait] One tier of the typed judge; `ask_batch` returns one result per request.
pub trait Judge: Send + Sync {
    fn tier(&self) -> Tier;
    fn leaves_machine(&self) -> bool;
    fn limits(&self) -> Limits;
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>>;
    /// False when the tier would refuse every request now, so no context is built for it.
    fn usable(&self) -> bool {
        true
    }
    /// `(provider, model)` for a remote tier; shown by `judge_status`.
    fn describe(&self) -> Option<(String, String)> {
        None
    }
}

/// One unsure question for the reviewer: the card the remote tier saw and only that question.
pub struct ReviewRequest<'a> {
    pub card: &'a Card,
    pub question: &'a Question,
    /// The session the reviewer's usage is recorded under, when the sink knows it.
    pub session: Option<&'a str>,
}

/// The reviewer's answer; `Decoded::Unknown` is a refusal or a reply that could not be read.
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewReply {
    pub decoded: Decoded,
    pub model: String,
}

/// [SOT:judge:cascade] The stronger model that settles an unsure answer; one result per request.
pub trait Reviewer: Send + Sync {
    fn review_batch(&self, reqs: &[ReviewRequest<'_>]) -> Vec<Result<ReviewReply, JudgeError>>;
}

/// What the sink records beside an answer.
#[derive(Clone, Debug, PartialEq)]
pub struct AnswerMeta {
    pub tier: Tier,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub context_sha: Option<String>,
    pub latency_ms: Option<u64>,
    pub cascade: Option<CascadeMeta>,
}

/// What the reviewer cascade did with one answer of the remote tier. `reviewer_model` is `Some`
/// once the question was sent (an empty string when the reply named no model).
#[derive(Clone, Debug, PartialEq)]
pub struct CascadeMeta {
    pub first_probabilities: Vec<f32>,
    pub reviewer_model: Option<String>,
    pub resolved: bool,
}

impl AnswerMeta {
    pub fn new(tier: Tier) -> Self {
        Self { tier, provider: None, model: None, context_sha: None, latency_ms: None, cascade: None }
    }
}
