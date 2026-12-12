//! The reviewer cascade: an unsure judge answer goes to the reviewer role's model, that question only.

use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{StreamExt, stream};
use serde::Deserialize;
use teff_gate::ask::Asker;
use teff_gate::judge::{JudgeError, ReviewReply, ReviewRequest, Reviewer};
use teff_gate::protocol::{Decoded, Kind, Question};
use teff_provider::ProviderError;
use teff_store::Db;
use tokio::runtime::Handle;

use crate::engine::EngineBuilder;
use crate::memory::ModelsCell;
use crate::models::PickError;
use crate::protocol::{Role, SessionId};
use crate::session::Prepared;
use crate::utility::{self, Recorder, UtilityError};

const SYSTEM: &str = "Answer one question about a software task. Reply with JSON only: {\"answer\": <value>}.";
const MAX_OUTPUT: u32 = 32;
const MAX_PROMPT_TOKENS: usize = 800;
const CONCURRENT: usize = 4;
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Deserialize)]
struct Reply {
    answer: serde_json::Value,
}

// [SOT:judge:cascade] Asks the reviewer role's model one question per request, at most four at once.
pub struct ReviewerJudge {
    models: Arc<ModelsCell>,
    handle: Handle,
    db: Option<Arc<Db>>,
    warned: AtomicBool,
    warning: Arc<dyn Fn(&str) + Send + Sync>,
}

impl ReviewerJudge {
    pub fn new(models: Arc<ModelsCell>, handle: Handle, db: Option<Arc<Db>>) -> Self {
        Self { models, handle, db, warned: AtomicBool::new(false), warning: Arc::new(|_| {}) }
    }

    pub fn set_warning_handler(&mut self, warning: Arc<dyn Fn(&str) + Send + Sync>) {
        self.warning = warning;
    }

    fn no_model(&self) -> JudgeError {
        if !self.warned.swap(true, Ordering::Relaxed) {
            (self.warning)("judge cascade: no reviewer model");
        }
        JudgeError::Unavailable("no reviewer model")
    }

    async fn ask(&self, req: &ReviewRequest<'_>) -> Result<ReviewReply, JudgeError> {
        let Ok(models) = self.models.models().await else { return Err(self.no_model()) };
        let model = match models.pick(Role::Reviewer) {
            Ok(picked) => picked.key.model,
            Err(PickError::NoModel { .. }) => return Err(self.no_model()),
            Err(PickError::Exhausted { .. }) => return Err(JudgeError::RateLimited),
        };
        let q = req.question;
        let Some(prompt) = prompt(req.card.text.as_str(), q) else {
            return Err(JudgeError::Unavailable("question over limit"));
        };
        let session = req.session.map(|s| SessionId(s.to_string()));
        let rec = self
            .db
            .as_deref()
            .zip(session.as_ref())
            .map(|(db, session)| Recorder { db, session, turn: 0 });
        let validate = |r: &Reply| value(q, &r.answer).map(|_| ()).ok_or_else(|| expected(q));
        let asked = utility::complete_json::<Reply>(models.as_ref(), Role::Reviewer, SYSTEM, &prompt, MAX_OUTPUT, validate, rec);
        match tokio::time::timeout(TIMEOUT, asked).await {
            Err(_) => Err(JudgeError::Timeout),
            Ok(Ok(reply)) => Ok(ReviewReply { decoded: value(q, &reply.answer).unwrap_or(Decoded::Unknown), model }),
            // An answer that could not be read leaves the question unsure.
            Ok(Err(UtilityError::Invalid { .. })) => Ok(ReviewReply { decoded: Decoded::Unknown, model }),
            Ok(Err(UtilityError::NoModel { .. })) => Err(self.no_model()),
            Ok(Err(UtilityError::Provider(e))) => Err(judge_error(e)),
            Ok(Err(UtilityError::FailedOver { error, notices })) => {
                for notice in &notices {
                    (self.warning)(notice);
                }
                Err(judge_error(error))
            }
        }
    }
}

fn judge_error(e: ProviderError) -> JudgeError {
    match e {
        ProviderError::Auth => JudgeError::Auth,
        ProviderError::RateLimited { .. } | ProviderError::QuotaExhausted { .. } => JudgeError::RateLimited,
        ProviderError::Server { .. } => JudgeError::Server,
        ProviderError::Network { detail } if detail == "timeout" => JudgeError::Timeout,
        _ => JudgeError::Unavailable("connection"),
    }
}

// The reply's value for this question: true or false for yes/no, an option number from 0 otherwise.
fn value(q: &Question, answer: &serde_json::Value) -> Option<Decoded> {
    match q.kind {
        Kind::Noul => answer.as_bool().map(Decoded::Noul),
        Kind::Choice | Kind::Score => {
            let i = usize::try_from(answer.as_u64()?).ok().filter(|i| *i < q.options.len())?;
            Some(if q.kind == Kind::Choice { Decoded::Choice(i) } else { Decoded::Score(i) })
        }
    }
}

fn expected(q: &Question) -> String {
    match q.kind {
        Kind::Noul => "answer must be true or false".into(),
        _ => format!("answer must be an option number from 0 to {}", q.options.len().saturating_sub(1)),
    }
}

// `Card:`, the card, `Question:`, the question and its options; the card is cut to keep the prompt within 800 tokens.
fn prompt(card: &str, q: &Question) -> Option<String> {
    let mut question = q.text.clone();
    if q.kind == Kind::Noul {
        if q.options.len() == 2 {
            question.push_str(&format!("\nFalse means: {}\nTrue means: {}", q.options[0], q.options[1]));
        }
    } else {
        question.push_str("\nOptions:");
        for (i, option) in q.options.iter().enumerate() {
            question.push_str(&format!("\n{i}. {option}"));
        }
    }
    let build = |card: &str| format!("Card:\n{card}\nQuestion:\n{question}");
    let mut card = card.to_string();
    loop {
        let text = build(&card);
        let tokens = crate::tokens::count(&text);
        if tokens <= MAX_PROMPT_TOKENS {
            return Some(text);
        }
        let chars = card.chars().count();
        if chars == 0 {
            return None;
        }
        let keep = (chars * MAX_PROMPT_TOKENS / tokens).min(chars - 1);
        card = card.chars().take(keep).collect();
    }
}

impl Reviewer for ReviewerJudge {
    fn review_batch(&self, reqs: &[ReviewRequest<'_>]) -> Vec<Result<ReviewReply, JudgeError>> {
        let run = || {
            self.handle.block_on(async {
                let mut replies = stream::iter(
                    reqs.iter().enumerate().map(|(i, req)| async move { (i, self.ask(req).await) }),
                )
                .buffer_unordered(CONCURRENT)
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

pub fn install(b: &mut EngineBuilder, p: &Prepared, ask: &Arc<Asker>) {
    ask.set_cascade(p.settings.config.judge.cascade);
    let Ok(handle) = Handle::try_current() else { return };
    let models = Arc::new(ModelsCell::lazy(Arc::new(p.settings.clone()), p.home.cache()));
    let mut reviewer = ReviewerJudge::new(models, handle, b.db().cloned());
    // weak: the asker owns the reviewer, so a strong handle would be a cycle that never drops
    let warn = Arc::downgrade(ask);
    reviewer.set_warning_handler(warning_handler(warn));
    ask.set_reviewer(Arc::new(reviewer));
}

// The no-model text is raised once; any other text, such as a key failover notice, reaches the sink each time.
fn warning_handler(ask: Weak<Asker>) -> Arc<dyn Fn(&str) + Send + Sync> {
    Arc::new(move |text| {
        if let Some(ask) = ask.upgrade() {
            if text == "judge cascade: no reviewer model" {
                ask.warn_once("judge cascade: no reviewer model");
            } else {
                ask.warn_text(text);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use teff_gate::ask::{AnswerSink, Use};
    use teff_gate::protocol::Card;

    #[derive(Default)]
    struct Recording(Mutex<Vec<String>>);

    impl AnswerSink for Recording {
        fn record(&self, _use_: Use, _card: &Card, _q: &Question, _a: &teff_gate::protocol::Answer) {}
        fn warning(&self, cause: &str) {
            self.0.lock().unwrap().push(cause.to_string());
        }
    }

    #[test]
    fn failover_notice_keeps_its_text() {
        let sink = Arc::new(Recording::default());
        let ask = Arc::new(Asker::new(Arc::new(|s| s.split_whitespace().count()), Some(sink.clone())));
        let handler = warning_handler(Arc::downgrade(&ask));
        handler("keys: x switched to key y");
        handler("judge cascade: no reviewer model");
        handler("judge cascade: no reviewer model");
        assert_eq!(
            *sink.0.lock().unwrap(),
            vec!["keys: x switched to key y", "judge cascade: no reviewer model"]
        );
    }
}
