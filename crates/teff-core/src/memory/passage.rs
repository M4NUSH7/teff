//! The passage check: the lines quoted from a record and whether they answer the question (47-10).

use teff_gate::ask::Asker;

/// Up to `max` non-empty lines of `body` that share keywords with `question`, in body order, each cut at 200 characters.
pub fn quote_lines(_body: &str, _question: &str, _max: usize) -> Vec<String> {
    unimplemented!("47-10: quote_lines")
}

/// One flag per row (id and quoted lines): kept when the model's probability of yes is at least `pass_at`; every row is kept with no model.
pub fn passage_check(_asker: Option<&Asker>, _question: &str, _rows: &[(String, Vec<String>)], _pass_at: f64) -> Vec<bool> {
    unimplemented!("47-10: passage_check")
}
