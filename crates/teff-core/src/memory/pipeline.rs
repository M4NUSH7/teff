//! The ask pipeline: route, lookup or candidates, sieve, passage check, packet (47-10).

use std::path::PathBuf;
use std::sync::Arc;

use teff_gate::ask::Asker;
use teff_store::Db;

use super::ask::{AskAnswer, AskPipeline, AskRequest, Trace};
use super::recall::RecallIndex;
use super::sieve::SieveCfg;
use super::verify::Verifier;
use crate::sot::SotState;

// [SOT:mem:pipeline] The default ask pipeline over one project's records.
pub struct DefaultPipeline {
    pub db: Arc<Db>,
    pub root: PathBuf,
    pub index: Arc<RecallIndex>,
    pub sot: Arc<SotState>,
    pub asker: Option<Arc<Asker>>,
    pub verifier: Arc<Verifier>,
    pub sieve: SieveCfg,
    /// A store of at most this many cards is sieved whole.
    pub exhaustive_max_cards: usize,
}

impl DefaultPipeline {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Arc<Db>,
        root: PathBuf,
        index: Arc<RecallIndex>,
        sot: Arc<SotState>,
        asker: Option<Arc<Asker>>,
        verifier: Arc<Verifier>,
        sieve: SieveCfg,
        exhaustive_max_cards: usize,
    ) -> Self {
        DefaultPipeline { db, root, index, sot, asker, verifier, sieve, exhaustive_max_cards }
    }

    /// `ask`, and the ids each stage left.
    pub fn ask_traced(&self, _req: &AskRequest, _budget_tokens: usize) -> Result<(AskAnswer, Trace), String> {
        unimplemented!("47-10: ask_traced")
    }
}

impl AskPipeline for DefaultPipeline {
    fn ask(&self, _req: &AskRequest, _budget_tokens: usize) -> Result<AskAnswer, String> {
        unimplemented!("47-10: ask")
    }
}
