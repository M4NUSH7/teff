use crate::plan_gate::{DepthAnswer, DepthOracle, Need, REQUEST_TYPE_MIN_P};
use crate::policy::{Risk, RiskOracle};
use crate::sot::{AssignItem, Keyword, KeywordOracle};
use futures_util::future::BoxFuture;
use std::sync::Arc;
use teff_gate::{
    ask::{Asker, Use},
    templates::{self, TemplateId, Vars},
};
use teff_gate::protocol::Decoded;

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
        let rendered = templates::render(
            TemplateId::NeedsPlan,
            &Vars::new(self.asker.counter()).set("card", card),
        );
        let a = &self.asker.ask(Use::NeedsPlan, &rendered.card, &rendered.questions)[0];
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
    fn ready(&self) -> bool {
        self.asker.has_model_tier()
    }
    fn warm(&self) {
        if !self.ready() {
            return;
        }
        let asker = self.asker.clone();
        std::thread::spawn(move || {
            AskerDepth::new(asker).classify("prompt: hello");
        });
    }
}
pub struct AskerRisk(pub Arc<Asker>);
impl RiskOracle for AskerRisk {
    fn ready(&self) -> bool {
        self.0.has_model_tier()
    }
    fn shell_risk<'a>(&'a self, command: &'a str) -> BoxFuture<'a, Option<Risk>> {
        let ask = self.0.clone();
        let command = command.to_string();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let rendered = templates::render(
                    TemplateId::ShellRisk,
                    &Vars::new(ask.counter()).set("command", command),
                );
                // A cut command hides its tail from the model, so the risk is unknown.
                if rendered.cut > 0 {
                    return None;
                }
                match ask.ask(Use::ShellRisk, &rendered.card, &rendered.questions)[0].decoded {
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
    fn ready(&self) -> bool {
        self.0.has_model_tier()
    }
    fn pick<'a>(
        &'a self,
        item: &'a AssignItem,
        active: &'a [Keyword],
    ) -> BoxFuture<'a, Option<String>> {
        let (ask, item, active) = (self.0.clone(), item.clone(), active.to_vec());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let mut vars = Vars::new(ask.counter())
                    .set("path", item.path.as_deref().unwrap_or(&item.reference))
                    .list("symbols", item.symbols.iter().cloned())
                    .set("text", item.text.as_str());
                for keyword in &active {
                    vars = vars.item(
                        "keywords",
                        &[
                            ("name", keyword.name.as_str()),
                            ("description", keyword.description.as_str()),
                        ],
                    );
                }
                let rendered = templates::render(TemplateId::SotKeywordItem, &vars);
                match ask.ask(Use::SotKeyword, &rendered.card, &rendered.questions)[0].decoded {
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
