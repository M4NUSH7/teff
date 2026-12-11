//! Routes a question to one of five kinds and resolves its scope (47-07).

use teff_gate::ask::Asker;

use super::ask::AskRequest;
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

// [SOT:mem:route] One decision request for the kind and the scope check, one more to resolve an empty scope.
pub fn route(asker: Option<&Asker>, vocab: &Vocabulary, req: &AskRequest) -> Routed {
    let _ = (asker, vocab, req);
    unimplemented!("47-07: route")
}
