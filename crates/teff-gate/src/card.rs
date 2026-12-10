use std::sync::Arc;
use crate::protocol::Card;

pub type Counter = Arc<dyn Fn(&str) -> usize + Send + Sync>;

pub struct CardBuilder {
    count: Counter,
    budget: usize,
    fields: Vec<(String, String, u8)>,
}
impl CardBuilder {
    pub fn new(count: Counter, budget: usize) -> Self {
        Self {
            count,
            budget,
            fields: vec![],
        }
    }
    pub fn field(&mut self, label: &str, text: &str, priority: u8) -> &mut Self {
        self.fields.push((label.into(), text.into(), priority));
        self
    }
    pub fn build(&self) -> Card {
        let mut fields = self.fields.clone();
        let mut order: Vec<usize> = (0..fields.len()).collect();
        order.sort_by_key(|&i| fields[i].2);
        let render = |fields: &[(String, String, u8)]| {
            fields
                .iter()
                .filter(|(_, text, _)| !text.is_empty())
                .map(|(label, text, _)| format!("{label}: {text}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut text = render(&fields);
        for i in order {
            if (self.count)(&text) <= self.budget {
                break;
            }
            let words: Vec<&str> = self.fields[i].1.split_whitespace().collect();
            // Try longest prefixes first: token counters need not be monotonic.
            for n in (0..words.len()).rev() {
                fields[i].1 = if n == 0 {
                    "…".into()
                } else {
                    format!("{}…", words[..n].join(" "))
                };
                text = render(&fields);
                if (self.count)(&text) <= self.budget {
                    return Card { text };
                }
            }
            fields[i].1.clear();
            text = render(&fields);
        }
        Card { text }
    }
}
