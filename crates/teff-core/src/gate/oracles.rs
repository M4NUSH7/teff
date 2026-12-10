use crate::plan_gate::{
    DepthAnswer, DepthOracle, NEEDS_PLAN_OPTIONS, NEEDS_PLAN_QUESTION, Need, REQUEST_TYPE_MIN_P,
};
use crate::policy::{Risk, RiskOracle};
use crate::sot::{AssignItem, Keyword, KeywordOracle};
use futures_util::future::BoxFuture;
use std::sync::Arc;
use teff_gate::{
    ask::{Asker, Use},
    card::CardBuilder,
};
use teff_gate::protocol::{Card, Decoded, Kind, Question};

pub struct AskerDepth {
    asker: Arc<Asker>,
}
impl AskerDepth {
    pub fn new(asker: Arc<Asker>) -> Self {
        Self { asker }
    }
}
impl DepthOracle for AskerDepth {
    fn classify(&self, card: &str) -> DepthAnswer {
        let q = Question {
            kind: Kind::Choice,
            text: NEEDS_PLAN_QUESTION.into(),
            options: NEEDS_PLAN_OPTIONS.map(str::to_string).to_vec(),
        };
        let a = &self
            .asker
            .ask(Use::NeedsPlan, &Card { text: card.into() }, &[q])[0];
        let (need, p) = match a.decoded {
            Decoded::Choice(i) if i < 4 => (
                Some([Need::Question, Need::SmallEdit, Need::Feature, Need::Fix][i]),
                a.probabilities.get(i).copied(),
            ),
            _ => (None, None),
        };
        let need = need.filter(|_| p.is_none_or(|p| p >= REQUEST_TYPE_MIN_P));
        DepthAnswer {
            need,
            p,
            checkpoint: a.checkpoint.clone(),
            cached: a.cached,
        }
    }
    fn warm(&self) {
        let asker = self.asker.clone();
        std::thread::spawn(move || {
            AskerDepth::new(asker).classify("prompt: hello");
        });
    }
}
pub struct AskerRisk(pub Arc<Asker>);
impl RiskOracle for AskerRisk {
    fn shell_risk<'a>(&'a self, command: &'a str) -> BoxFuture<'a, Option<Risk>> {
        let ask = self.0.clone();
        let command = command.to_string();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let card = Card {
                    text: format!("command: {command}"),
                };
                let q = Question {
                    kind: Kind::Choice,
                    text: "What risk does this command have?".into(),
                    options: vec![
                        "read-only: only reads files or state, changes nothing".into(),
                        "writes: creates or changes files or settings".into(),
                        "destructive: deletes data or rewrites history and cannot be undone".into(),
                    ],
                };
                match ask.ask(Use::ShellRisk, &card, &[q])[0].decoded {
                    Decoded::Choice(0) => Some(Risk::ReadOnly),
                    Decoded::Choice(1) => Some(Risk::Writes),
                    Decoded::Choice(2) => Some(Risk::Destructive),
                    _ => None,
                }
            })
            .await
            .ok()
            .flatten()
        })
    }
}
pub struct AskerKeyword(pub Arc<Asker>);
impl KeywordOracle for AskerKeyword {
    fn pick<'a>(
        &'a self,
        item: &'a AssignItem,
        active: &'a [Keyword],
    ) -> BoxFuture<'a, Option<String>> {
        let (ask, item, active) = (self.0.clone(), item.clone(), active.to_vec());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let mut card = CardBuilder::new(ask.counter(), 800);
                let descriptions = active
                    .iter()
                    .map(|k| format!("{}: {}", k.name, k.description))
                    .collect::<Vec<_>>()
                    .join("\n");
                card.field("path", item.path.as_deref().unwrap_or(&item.reference), 4)
                    .field("symbols", &item.symbols.join("; "), 2)
                    .field("text", &item.text, 1)
                    .field("keywords", &descriptions, 3);
                let mut options: Vec<_> = active.iter().map(|k| k.name.clone()).collect();
                options.push("none".into());
                let q = Question {
                    kind: Kind::Choice,
                    text: "Which keyword belongs to this item?".into(),
                    options,
                };
                match ask.ask(Use::SotKeyword, &card.build(), &[q])[0].decoded {
                    Decoded::Choice(i) => active.get(i).map(|k| k.name.clone()),
                    _ => None,
                }
            })
            .await
            .ok()
            .flatten()
        })
    }
}
