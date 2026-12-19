use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use futures_util::{StreamExt, stream};
use teff_gate::ask::Use;
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Tier};
use teff_gate::labels::{answer_from_probabilities, labels_for};
use teff_gate::protocol::{Answer, Kind, Question};
use teff_provider::catalogue::{self, Catalogue};
use teff_provider::decisions::{DecisionsData, DecisionsRequest, WireKind, WireQuestion, resolve_url};
use teff_provider::{ProviderEntry, Registry, Secret};
use tokio::runtime::Handle;

use crate::config::{Settings, TeffHome};
use crate::judge_context::redact_secrets;
use crate::judge_transport::{DecisionTransport, JevTransport, Source, TransportError};

struct Model {
    entry: Option<ProviderEntry>,
    transport: Arc<dyn DecisionTransport>,
    id: String,
    has_key: bool,
    cooldown: Mutex<Cooldown>,
}

#[derive(Default)]
struct Cooldown {
    until: Option<Instant>,
    auth: bool,
}

pub const BAND_WARNING: &str = "judge remote: unsure band is not 0-1 with low at most high; using 0.30-0.90";
pub const MALFORMED_WARNING: &str = "judge remote: malformed reply";

/// How many probabilities a full answer to `q` holds.
pub(crate) fn answer_len(q: &Question) -> usize {
    if q.kind == Kind::Noul { 1 } else { q.options.len() }
}

/// The placeholder for a question the reply did not answer: its wrong count reads as unknown and is never cascaded.
pub(crate) fn unreadable(use_: Use, q: &Question) -> Vec<f32> {
    // memory routing reads a low first value as "out of scope", so it gets the middle
    let value = if use_ == Use::MemoryRelevant { 0.5 } else { 0.0 };
    vec![value; answer_len(q) + 1]
}

/// The note for a reply teff could not read: what, why (80 characters, redacted), what happens next.
pub(crate) fn malformed_note(source: Source, why: &str) -> String {
    let why: String = redact_secrets(why, &[]).chars().take(80).collect();
    let name = match source {
        Source::Google => "Google",
        Source::Jev => "Jev",
    };
    format!("{name} sent an answer teff could not read ({why}); teff uses its fixed rules for this step")
}

// [SOT:judge:remote] The remote tier bridges synchronous asks to at most four concurrent cards.
pub struct RemoteJudge {
    models: Vec<Model>,
    handle: Handle,
    cooldown: Duration,
    timeout: Duration,
    band: (f32, f32),
    band_fallback: bool,
    limits: Limits,
    warned: AtomicBool,
    band_warned: AtomicBool,
    warning: Arc<dyn Fn(&str) + Send + Sync>,
}

impl RemoteJudge {
    pub fn from_settings(s: &Settings, handle: Handle) -> Option<Self> {
        if s.workflow.judge_models().is_empty() {
            return None;
        }
        let catalogue = TeffHome::resolve()
            .ok()
            .map(|h| teff_provider::probe::effective_catalogue(&h.cache()))
            .unwrap_or_else(|| catalogue::embedded().clone());
        Self::from_parts(s, handle, &catalogue, &|e| {
            teff_provider::keys::lookup(&e.id, &e.key_env).map(|(key, _)| key)
        })
    }

    pub fn from_parts(
        s: &Settings,
        handle: Handle,
        catalogue: &Catalogue,
        key: &dyn Fn(&ProviderEntry) -> Option<Secret>,
    ) -> Option<Self> {
        if s.workflow.judge_models().is_empty() {
            return None;
        }
        let registry =
            Registry::from_catalogue(catalogue, &crate::providers::provider_settings(&s.config))
                .ok()?;
        let data = DecisionsData::default();
        let mut models = Vec::new();
        for model in s.workflow.judge_models() {
            let Some(entry) = registry.provider(&model.provider) else {
                continue;
            };
            if models.iter().any(|m: &Model| {
                m.id == model.model
                    && m.entry.as_ref().is_some_and(|e| e.id == model.provider)
            }) {
                continue;
            }
            let cat_model = catalogue
                .provider(&entry.id)
                .and_then(|p| p.model(&model.model));
            let path = cat_model
                .and_then(|m| m.decisions_path.as_deref())
                .or_else(|| {
                    s.config
                        .providers
                        .get(&entry.id)
                        .and_then(|s| s.decisions_path.as_deref())
                });
            let served = entry.model_or_default(&model.model);
            let secret = key(entry);
            let has_key = secret.is_some();
            let url = resolve_url(entry.base_for(&served), path, &data, &entry.id);
            let rpm = s.config.providers.get(&entry.id).and_then(|s| s.rpm);
            let transport =
                JevTransport::new(entry.clone(), secret, url, model.model.clone(), served.price, rpm)
                    .ok()?;
            models.push(Model {
                entry: Some(entry.clone()),
                transport: Arc::new(transport),
                id: model.model.clone(),
                has_key,
                cooldown: Mutex::new(Cooldown::default()),
            });
        }
        Some(Self::with_models(s, handle, models))
    }

    /// A judge over the given transports, tried in order; `None` when there are none.
    pub fn from_transports(
        s: &Settings,
        handle: Handle,
        transports: Vec<Arc<dyn DecisionTransport>>,
    ) -> Option<Self> {
        if transports.is_empty() {
            return None;
        }
        let models = transports
            .into_iter()
            .map(|transport| Model {
                id: transport.model().to_string(),
                entry: None,
                transport,
                has_key: true,
                cooldown: Mutex::new(Cooldown::default()),
            })
            .collect();
        Some(Self::with_models(s, handle, models))
    }

    fn with_models(s: &Settings, handle: Handle, models: Vec<Model>) -> Self {
        let judge = &s.config.judge;
        let (band, band_fallback) = unsure_band(judge.unsure_low, judge.unsure_high);
        Self {
            models,
            handle,
            cooldown: Duration::from_secs(judge.cooldown_s.min(600)),
            timeout: Duration::from_millis(judge.timeout_ms),
            band,
            band_fallback,
            limits: Limits {
                max_questions: 12,
                max_card_tokens: 800 + judge.context_tokens as usize,
            },
            warned: AtomicBool::new(false),
            band_warned: AtomicBool::new(false),
            warning: Arc::new(|message| eprintln!("{message}")),
        }
    }

    async fn ask(&self, req: &JudgeRequest<'_>) -> Result<JudgeReply, JudgeError> {
        if self.band_fallback && !self.band_warned.swap(true, Ordering::Relaxed) {
            (self.warning)(BAND_WARNING);
        }
        let mut last = None;
        let began = Instant::now();
        for model in &self.models {
            {
                let cooldown = model.cooldown.lock().unwrap_or_else(|p| p.into_inner());
                if cooldown.auth || cooldown.until.is_some_and(|until| until > Instant::now()) {
                    continue;
                }
            }
            if !model.has_key && model.entry.as_ref().is_some_and(|entry| !entry.local) {
                self.cool(model, JudgeError::Unavailable("no key"), None);
                last = Some(JudgeError::Unavailable("no key"));
                continue;
            }
            let start = Instant::now();
            let left = self.timeout.saturating_sub(began.elapsed());
            if left.is_zero() {
                return Err(JudgeError::Timeout);
            }
            // [SOT:judge:pace-bound] The transport bounds its pace wait by the rest of the ask's timeout; past it nothing is sent and no slot is taken.
            let reply = match model.transport.send(std::slice::from_ref(req), left).await {
                Ok(reply) => reply,
                Err(error) => {
                    let (error, retry_after) = match error {
                        TransportError::Auth => (JudgeError::Auth, None),
                        TransportError::RateLimited { retry_after } => {
                            (JudgeError::RateLimited, retry_after)
                        }
                        TransportError::Server { .. } => (JudgeError::Server, None),
                        TransportError::Timeout => (JudgeError::Timeout, None),
                        TransportError::LimitExceeded { .. }
                        | TransportError::Blocked { .. }
                        | TransportError::Malformed
                        | TransportError::Unavailable(_) => {
                            (JudgeError::Unavailable("connection"), None)
                        }
                    };
                    self.cool(model, error, retry_after.map(|d| SystemTime::now() + d));
                    last = Some(error);
                    continue;
                }
            };
            let checkpoint = if reply.model.is_empty() {
                model.transport.model()
            } else {
                &reply.model
            };
            let checkpoint = checkpoint.to_string();
            let mut malformed = false;
            let answers = req
                .questions
                .iter()
                .enumerate()
                .map(|(i, q)| {
                    let p = reply
                        .answers
                        .first()
                        .and_then(|answers| answers.get(i))
                        .cloned()
                        .flatten()
                        .unwrap_or_else(|| {
                            malformed = true;
                            unreadable(req.use_, q)
                        });
                    answer_from_probabilities(q, p, self.band, &checkpoint)
                })
                .collect::<Vec<Answer>>();
            if malformed && !self.warned.swap(true, Ordering::Relaxed) {
                (self.warning)(MALFORMED_WARNING);
            }
            let provider = model
                .entry
                .as_ref()
                .map(|entry| entry.id.clone())
                .unwrap_or_else(|| model.transport.source().as_str().to_string());
            return Ok(JudgeReply {
                answers,
                usage: reply.usage,
                provider,
                model: checkpoint,
                latency_ms: start.elapsed().as_millis() as u64,
            });
        }
        Err(last.unwrap_or(JudgeError::Unavailable("cooling")))
    }

    fn cool(&self, model: &Model, error: JudgeError, reset: Option<SystemTime>) {
        let retry = reset
            .and_then(|t| t.duration_since(SystemTime::now()).ok())
            .unwrap_or_default();
        let mut state = model.cooldown.lock().unwrap_or_else(|p| p.into_inner());
        state.auth |= error == JudgeError::Auth;
        state.until = Some(Instant::now() + self.cooldown.max(retry).min(Duration::from_secs(600)));
    }

    pub fn set_warning_handler(&mut self, warning: Arc<dyn Fn(&str) + Send + Sync>) {
        self.warning = warning;
    }

    /// Sends this tier's warnings through the asker's sink, once each, as the other judge notes go.
    pub fn route_warnings(&mut self, ask: &Arc<teff_gate::ask::Asker>) {
        // weak: the asker owns this judge, so a strong handle would be a cycle that never drops
        let ask = Arc::downgrade(ask);
        let source = self.models.first().map_or(Source::Jev, |m| m.transport.source());
        self.warning = Arc::new(move |message| {
            let Some(ask) = ask.upgrade() else { return };
            if message == BAND_WARNING {
                ask.warn_once(BAND_WARNING);
            } else if message == MALFORMED_WARNING {
                ask.warn_text(&malformed_note(source, "the reply had no usable answer"));
            }
        });
    }
}

/// [SOT:judge:unsure] The yes/no band from `judge.unsure_low` and `judge.unsure_high`; reversed or outside 0-1 gives the defaults and `true`.
pub fn unsure_band(low: f64, high: f64) -> ((f32, f32), bool) {
    if (0.0..=1.0).contains(&low) && (0.0..=1.0).contains(&high) && low <= high {
        ((low as f32, high as f32), false)
    } else {
        ((0.30, 0.90), true)
    }
}

pub fn build_request(model: &str, req: &JudgeRequest<'_>) -> DecisionsRequest {
    let mut state = vec![("card".into(), req.card.text.clone())];
    if let Some(context) = req.context {
        state.push(("context".into(), context.text.clone()));
    }
    let questions = req
        .questions
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let mut instructions = q.text.clone();
            if q.kind == Kind::Noul && q.options.len() == 2 {
                instructions.push_str(&format!(
                    "\nTrue means: {}\nFalse means: {}",
                    q.options[1], q.options[0]
                ));
            }
            WireQuestion {
                name: format!("q{i}"),
                kind: match q.kind {
                    Kind::Choice => WireKind::Choice,
                    Kind::Score => WireKind::Score,
                    Kind::Noul => WireKind::Noul,
                },
                instructions,
                criteria: labels_for(q),
            }
        })
        .collect();
    DecisionsRequest {
        model: model.into(),
        state,
        questions,
    }
}

impl Judge for RemoteJudge {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        true
    }
    fn limits(&self) -> Limits {
        self.limits
    }
    fn usable(&self) -> bool {
        let now = Instant::now();
        self.models.iter().any(|m| {
            let cooldown = m.cooldown.lock().unwrap_or_else(|p| p.into_inner());
            !cooldown.auth
                && !cooldown.until.is_some_and(|until| until > now)
                && (m.has_key || m.entry.as_ref().is_some_and(|entry| entry.local))
        })
    }
    fn describe(&self) -> Option<(String, String)> {
        self.models.first().map(|m| {
            let provider = m
                .entry
                .as_ref()
                .map(|entry| entry.id.clone())
                .unwrap_or_else(|| m.transport.source().as_str().to_string());
            (provider, m.id.clone())
        })
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        let run = || {
            self.handle.block_on(async {
                let mut replies = stream::iter(
                    reqs.iter()
                        .enumerate()
                        .map(|(i, req)| async move { (i, self.ask(req).await) }),
                )
                .buffer_unordered(4)
                .collect::<Vec<_>>()
                .await;
                replies.sort_by_key(|(i, _)| *i);
                replies.into_iter().map(|(_, result)| result).collect()
            })
        };
        // block_on panics on a thread inside a runtime, so run it on a scoped thread there.
        if Handle::try_current().is_ok() {
            std::thread::scope(|s| match s.spawn(run).join() {
                Ok(replies) => replies,
                Err(panic) => std::panic::resume_unwind(panic),
            })
        } else {
            run()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Instructions, TrustState, Workflow};
    use serde_json::json;

    #[tokio::test]
    async fn retry_after_is_capped_and_auth_cools_only_its_model_for_the_session() {
        let catalogue: Catalogue = serde_json::from_value(json!({"source":"fixture","providers":[{
            "id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1/v1","key_env":[],"format":"chat_completions","local":true,"models":[]
        }]})).unwrap();
        let settings = Settings {
            config: Config::default(),
            workflow: serde_json::from_value::<Workflow>(
                json!({"roles":{"judge":["fixture/first","fixture/second"]}}),
            )
            .unwrap(),
            instructions: Instructions::default(),
            trust: TrustState::NotNeeded,
            warnings: vec![],
        };
        let judge =
            RemoteJudge::from_parts(&settings, Handle::current(), &catalogue, &|_| None).unwrap();
        judge.cool(
            &judge.models[0],
            JudgeError::RateLimited,
            Some(SystemTime::now() + Duration::from_secs(6000)),
        );
        let first = judge.models[0].cooldown.lock().unwrap();
        let delay = first.until.unwrap().duration_since(Instant::now());
        assert!(delay > Duration::from_secs(599) && delay <= Duration::from_secs(600));
        drop(first);
        judge.cool(&judge.models[0], JudgeError::Auth, None);
        assert!(judge.models[0].cooldown.lock().unwrap().auth);
        assert!(judge.models[1].cooldown.lock().unwrap().until.is_none());
    }
}
