//! Shapes a call to a transport's hard limits: token estimate, groups and halving.

use std::ops::Range;

use teff_gate::judge::JudgeRequest;

use crate::judge_transport::TransportLimits;

/// Tokens of the card, the context if any, and each question's text and options.
pub fn request_tokens(req: &JudgeRequest<'_>, count: &dyn Fn(&str) -> usize) -> usize {
    let _ = (req, count);
    unimplemented!()
}

// [SOT:judge:shape] Contiguous request ranges that each stay inside items, questions and tokens.
pub fn plan_groups(
    reqs: &[JudgeRequest<'_>],
    limits: &TransportLimits,
    count: &dyn Fn(&str) -> usize,
) -> Vec<Range<usize>> {
    let _ = (reqs, limits, count);
    unimplemented!()
}

/// Splits a range of two or more requests at the middle; `None` for one request.
pub fn halve(range: Range<usize>) -> Option<(Range<usize>, Range<usize>)> {
    let _ = range;
    unimplemented!()
}
