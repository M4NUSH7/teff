//! The files listed at the start of a request, each dropped after its first read.

use serde_json::Value;
use teff_store::Db;

use super::CodeIndex;
use crate::sot::Vocabulary;

// [SOT:nav:candidates] Up to ten files likely to matter, with the reason for each; no symbols.
pub struct CandidateSet;

/// The candidate files for `prompt`, at most `max`; reads the index, the vocabulary and the store, never a model.
pub fn build(_index: &CodeIndex, _db: &Db, _vocab: &Vocabulary, _prompt: &str, _max: usize) -> CandidateSet {
    unimplemented!()
}

impl CandidateSet {
    /// The section text, or `None` when the set is empty.
    pub fn render(&self) -> Option<String> {
        unimplemented!()
    }

    /// Drops each of `paths` (project-relative) from the set; a path not in it changes nothing.
    pub fn retire(&self, _paths: &[String]) {
        unimplemented!()
    }

    /// Retires what a finished `read` or `code` call opened: `paths` are its action paths, `input` its arguments.
    pub fn retire_call(&self, _tool: &str, _input: &Value, _paths: &[String], _index: Option<&CodeIndex>) {}
}
