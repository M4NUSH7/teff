//! Shapes a call to a transport's hard limits: token estimate, groups and halving.

use std::ops::Range;

use teff_gate::judge::JudgeRequest;

use crate::judge_transport::TransportLimits;

/// Tokens of the card, the context if any, and each question's text and options.
pub fn request_tokens(req: &JudgeRequest<'_>, count: &dyn Fn(&str) -> usize) -> usize {
    let context = req.context.map_or(0, |c| count(&c.text));
    let questions: usize = req
        .questions
        .iter()
        .map(|q| count(&q.text) + q.options.iter().map(|o| count(o)).sum::<usize>())
        .sum();
    count(&req.card.text) + context + questions
}

// [SOT:judge:shape] Contiguous request ranges that each stay inside items, questions and tokens.
pub fn plan_groups(
    reqs: &[JudgeRequest<'_>],
    limits: &TransportLimits,
    count: &dyn Fn(&str) -> usize,
) -> Vec<Range<usize>> {
    let mut groups = Vec::new();
    let (mut start, mut questions, mut tokens) = (0, 0, 0);
    for (i, req) in reqs.iter().enumerate() {
        let (more_questions, more_tokens) = (req.questions.len(), request_tokens(req, count));
        let full = i > start
            && (i - start >= limits.max_items
                || questions + more_questions > limits.max_questions
                || tokens + more_tokens > limits.max_tokens);
        if full {
            groups.push(start..i);
            (start, questions, tokens) = (i, 0, 0);
        }
        questions += more_questions;
        tokens += more_tokens;
    }
    if start < reqs.len() {
        groups.push(start..reqs.len());
    }
    groups
}

/// Splits a range of two or more requests at the middle; `None` for one request.
pub fn halve(range: Range<usize>) -> Option<(Range<usize>, Range<usize>)> {
    if range.len() < 2 {
        return None;
    }
    let middle = range.start + range.len() / 2;
    Some((range.start..middle, middle..range.end))
}
