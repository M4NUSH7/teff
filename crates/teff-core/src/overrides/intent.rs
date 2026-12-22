//! The yes/no question: does the user's own message authorise exactly this action?

use std::sync::Arc;

use futures_util::future::BoxFuture;
use teff_gate::ask::{Asker, Use};
use teff_gate::card::Counter;
use teff_gate::protocol::Decoded;
use teff_gate::templates::{self, TemplateId, Vars};

/// A yes needs at least this probability.
pub const INTENT_MIN_P: f32 = 0.8;

const ENTRY_HEAD: usize = 250;
const ENTRY_TAIL: usize = 150;

pub struct IntentRequest<'a> {
    /// The stored user texts of the turn, joined by a blank line.
    pub user_text: &'a str,
    /// The exact action line, supplied by the harness.
    pub action: &'a str,
    /// The rule label and detail, supplied by the harness.
    pub rule: &'a str,
}

pub trait IntentOracle: Send + Sync {
    /// `None` is unsure. An implementation that blocks must run off the async runtime thread.
    fn authorises<'a>(&'a self, req: IntentRequest<'a>) -> BoxFuture<'a, Option<bool>>;
    /// False while nothing can answer; the reader then acts as if no oracle is set.
    fn ready(&self) -> bool {
        true
    }
}

// [SOT:perm:override-intent] One Noul question over a card of harness text and stored user text.
pub struct AskerIntent(pub Arc<Asker>);

impl IntentOracle for AskerIntent {
    fn ready(&self) -> bool {
        self.0.has_model_tier()
    }
    fn authorises<'a>(&'a self, req: IntentRequest<'a>) -> BoxFuture<'a, Option<bool>> {
        let ask = self.0.clone();
        let (user_text, action, rule) = (req.user_text.to_string(), req.action.to_string(), req.rule.to_string());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let count = ask.counter();
                let message = user_text
                    .split("\n\n")
                    .map(|entry| cut(&count, entry))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let rendered = templates::render(
                    TemplateId::OverrideIntent,
                    &Vars::new(count)
                        .set("rule", rule)
                        .set("action", action)
                        .set("message", message),
                );
                let answer = ask.ask(Use::OverrideIntent, &rendered.card, &rendered.questions).remove(0);
                match answer.decoded {
                    Decoded::Noul(true) if answer.probabilities.first().is_some_and(|p| *p >= INTENT_MIN_P) => Some(true),
                    Decoded::Noul(false) => Some(false),
                    _ => None,
                }
            })
            .await
            .ok()
            .flatten()
        })
    }
}

/// Keeps a text that fits 400 tokens whole; otherwise its first 250 and last 150 tokens.
fn cut(count: &Counter, text: &str) -> String {
    if count(text) <= ENTRY_HEAD + ENTRY_TAIL {
        return text.to_string();
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let head = fit(&words, ENTRY_HEAD, count, false);
    let tail = fit(&words[head..], ENTRY_TAIL, count, true);
    format!("{} ... {}", words[..head].join(" "), words[words.len() - tail..].join(" "))
}

/// How many words from the start (or the end) fit `limit` tokens.
fn fit(words: &[&str], limit: usize, count: &Counter, from_end: bool) -> usize {
    let part = |n: usize| if from_end { words[words.len() - n..].join(" ") } else { words[..n].join(" ") };
    let (mut lo, mut hi) = (0, words.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if count(&part(mid)) <= limit {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}
