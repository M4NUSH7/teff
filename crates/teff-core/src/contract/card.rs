//! The card and question the judge sees for a deviation.

use teff_gate::card::Counter;
use teff_gate::protocol::{Card, Question};
use teff_gate::templates::{self, TemplateId, Vars};

use super::Contract;

const TEXT_MAX: usize = 200;

pub fn question() -> Question {
    let counter: Counter = std::sync::Arc::new(|_: &str| 0);
    let vars = Vars::new(counter);
    templates::render(TemplateId::Deviation, &vars).questions.remove(0)
}

/// `action` is the tool and its relative path or command; `said` is the agent's own words.
pub fn card(count: Counter, c: &Contract, action: &str, said: Option<&str>) -> Card {
    let reason = said.map(|s| one_line(s, TEXT_MAX)).unwrap_or_default();
    let vars = Vars::new(count)
        .set("task", one_line(&c.intent, 400))
        .list("write_set", c.write_set.iter().cloned())
        .list("acceptance", c.acceptance.iter().cloned())
        .set("action", one_line(action, TEXT_MAX))
        .set("reason", reason);
    templates::render(TemplateId::Deviation, &vars).card
}

/// One line of at most `max` characters, so a value cannot add fields to the card.
pub fn one_line(text: &str, max: usize) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect()
}
