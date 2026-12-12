//! Routes a question to one of five kinds and resolves its scope (47-07).

use teff_gate::ask::{Asker, Use};
use teff_gate::card::CardBuilder;
use teff_gate::protocol::{Decoded, Kind, Question};

use super::ask::AskRequest;
use super::tagging::{globs_for, pick_tags, resolve_phrase};
use crate::sot::Vocabulary;

/// What kind of question it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskKind {
    Timeline,
    Latest,
    Lookup,
    Why,
    Open,
}

/// The tags, path globs and time window a question is about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    pub tags: Vec<String>,
    pub paths: Vec<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
}

impl Scope {
    /// True when the scope names a tag or a path.
    pub fn is_resolved(&self) -> bool {
        !self.tags.is_empty() || !self.paths.is_empty()
    }
}

/// The routing of one question; `in_scope` is false when it is not about the project's own history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Routed {
    pub kind: AskKind,
    pub scope: Scope,
    pub in_scope: bool,
}

const KIND_Q: &str = "What kind of question about the project's past work is this?";
const SCOPE_Q: &str = "in scope: does the question ask about this project's own past work, decisions, changes or history?";

const KINDS: [AskKind; 5] = [AskKind::Timeline, AskKind::Latest, AskKind::Lookup, AskKind::Why, AskKind::Open];

const OPTIONS: [&str; 5] = [
    "timeline: how something changed over time",
    "latest: the most recent change or decision on something",
    "lookup: one fact, or where something is",
    "why: the reason for a decision",
    "open: anything else",
];

/// The kind the question's words alone give, in the order why, timeline, latest, lookup, open.
fn rule_kind(question: &str) -> AskKind {
    let q = question.to_lowercase();
    if q.starts_with("why") || q.contains("why did") || q.contains("why was") || q.contains("reason for") {
        AskKind::Why
    } else if ["over time", "timeline", "history of", "how did", "evolve"].iter().any(|p| q.contains(*p)) {
        AskKind::Timeline
    } else if ["last ", "latest", "most recent", "newest", "previous"].iter().any(|p| q.contains(*p)) {
        AskKind::Latest
    } else if ["where is", "where does", "which file", "what is"].iter().any(|p| q.contains(*p)) {
        AskKind::Lookup
    } else {
        AskKind::Open
    }
}

/// The question's whitespace-separated tokens that look like a path.
fn path_tokens(question: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in question.split_whitespace() {
        let token = raw.trim_end_matches(['.', ',', ';', ':', ')', '!', '?']);
        let looks_like_path = (token.contains('/') && token.contains('.')) || token.ends_with('/');
        if token.is_empty() || !looks_like_path {
            continue;
        }
        push_unique(&mut out, token.to_string());
    }
    out
}

fn push_unique(out: &mut Vec<String>, item: String) {
    if !out.contains(&item) {
        out.push(item);
    }
}

// [SOT:mem:route] One decision request for the kind and the scope check, one more to resolve an empty scope.
pub fn route(asker: Option<&Asker>, vocab: &Vocabulary, req: &AskRequest) -> Routed {
    let question = req.question.as_str();
    let mut kind = rule_kind(question);
    let mut in_scope = true;
    if let Some(asker) = asker.filter(|a| a.has_model_tier()) {
        let mut card = CardBuilder::new(asker.counter(), 800);
        card.field("question", question, 1);
        let card = card.build();
        let questions = vec![
            Question { kind: Kind::Choice, text: KIND_Q.into(), options: OPTIONS.map(String::from).to_vec() },
            Question { kind: Kind::Noul, text: SCOPE_Q.into(), options: Vec::new() },
        ];
        let answers = asker.ask_batch(Use::MemoryRelevant, &[(card, questions)]);
        let given = answers.first();
        let choice = given.and_then(|a| a.first()).map(|a| a.decoded);
        if let Some(Decoded::Choice(i)) = choice
            && let Some(k) = KINDS.get(i)
        {
            kind = *k;
        }
        if let Some(a) = given.and_then(|a| a.get(1)) {
            in_scope = a.probabilities.first().is_none_or(|p| *p >= 0.30);
        }
    }
    let mut tags: Vec<String> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    if let Some(scope) = req.scope.as_deref() {
        tags = resolve_phrase(vocab, scope);
        if scope.contains('/') || scope.contains('.') {
            push_unique(&mut paths, scope.to_string());
        }
    }
    if tags.is_empty() {
        tags = resolve_phrase(vocab, question);
    }
    if tags.is_empty() && !vocab.is_empty() && let Some(asker) = asker {
        tags = pick_tags(asker, vocab, question);
    }
    for glob in globs_for(vocab, &tags) {
        push_unique(&mut paths, glob);
    }
    for token in path_tokens(question) {
        push_unique(&mut paths, token);
    }
    Routed {
        kind,
        scope: Scope { tags, paths, since: req.since, until: None },
        in_scope,
    }
}