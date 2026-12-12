//! The passage check: the lines quoted from a record and whether they answer the question (47-10).

use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Card, Decoded, Kind, Question};

use super::keywords::keywords;

/// The longest quoted line, in characters.
const LINE_CHARS: usize = 200;

/// The longest question the check writes into a request.
const QUESTION_CHARS: usize = 400;

fn cut(line: &str) -> String {
    line.chars().take(LINE_CHARS).collect()
}

/// Up to `max` non-empty lines of `body` that share keywords with `question`, in body order, each cut at 200 characters.
pub fn quote_lines(body: &str, question: &str, max: usize) -> Vec<String> {
    let wanted = keywords(question);
    let lines: Vec<&str> = body.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let mut scored: Vec<(usize, usize)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            let lower = line.to_lowercase();
            let score = wanted.iter().filter(|word| lower.contains(word.as_str())).count();
            (score > 0).then_some((score, i))
        })
        .collect();
    if scored.is_empty() {
        return lines.iter().take(max.min(1)).map(|line| cut(line)).collect();
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.truncate(max);
    scored.sort_by_key(|&(_, i)| i);
    scored.into_iter().map(|(_, i)| cut(lines[i])).collect()
}

/// One item: the lines between the sieve's delimiters and the single yes-or-no question.
fn item(lines: &[String], asked: &str) -> (Card, Vec<Question>) {
    let mut body = lines.join("\n");
    // Repeats until none is left: one pass turns `>>>>` into `>>>`.
    while body.contains("<<<") || body.contains(">>>") {
        body = body.replace("<<<", "<<").replace(">>>", ">>");
    }
    let card = Card { text: format!("card: <<<CARD\n{body}\nCARD>>>") };
    let question = Question { kind: Kind::Noul, text: asked.to_string(), options: Vec::new() };
    (card, vec![question])
}

/// One flag per row (id and quoted lines): kept when the model's probability of yes is at least `pass_at`; every row is kept with no model.
pub fn passage_check(asker: Option<&Asker>, question: &str, rows: &[(String, Vec<String>)], pass_at: f64) -> Vec<bool> {
    let Some(asker) = asker.filter(|a| a.has_model_tier() && !rows.is_empty()) else {
        return vec![true; rows.len()];
    };
    let head: String = question.chars().take(QUESTION_CHARS).collect();
    let asked = format!("Do these lines answer the question: {head}?");
    let items: Vec<(Card, Vec<Question>)> = rows.iter().map(|(_, lines)| item(lines, &asked)).collect();
    let answers = asker.ask_batch(Use::MemoryRelevant, &items);
    (0..rows.len())
        .map(|i| match answers.get(i).and_then(|row| row.first()) {
            Some(a) if a.decoded != Decoded::Unknown => a.probabilities.first().is_some_and(|p| f64::from(*p) >= pass_at),
            // A row the model did not answer is not rejected.
            _ => true,
        })
        .collect()
}
