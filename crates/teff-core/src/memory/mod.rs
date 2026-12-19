//! Memory the harness writes and the model never has to keep (plan 16, proposal 7).
//! Lives in the project's `teff.db`; retrieval is BM25 over FTS5 with the judge deciding relevance when one is set.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use teff_gate::ask::Asker;
use teff_gate::evidence::MemoryRef;

use crate::config::Settings;
use crate::engine::EngineBuilder;
use crate::gate::{GateBridge, MemorySource};
use crate::models::{Models, RoleModels};
use crate::session::Prepared;
use crate::sot::SotState;

pub mod archive;
pub mod ask;
pub mod backfill;
pub mod c2;
pub mod c2_questions;
pub mod candidates;
pub mod cards;
pub mod check;
pub mod cite;
pub mod dedupe;
pub mod dig;
pub mod eval_calib;
pub mod eval_inject;
pub mod eval_scribe;
pub mod eval_tiers;
pub mod failures;
pub mod harness_lookups;
pub mod hash;
pub mod ids;
pub mod inject;
pub mod ledger;
pub mod lookup;
pub mod packet;
pub mod passage;
pub mod pipeline;
pub mod route;
pub mod scribe;
pub mod sieve;
pub mod stale;
pub mod support;
pub mod tool;
mod commands;
mod compile;
mod compiler;
pub mod eval;
mod decisions;
mod keywords;
pub mod recall;
pub mod registry;
mod retrieve;
mod snapshot;
mod store;
pub mod tagging;
pub mod tiers;
pub mod tools;
pub mod verify;

pub use commands::{COMPILE_COMMAND, MEMORY_COMMAND, MEMORY_MENU, CompileCommand, MemoryCommand};
pub use compile::{CompileError, CompileReport, Compiler};
pub use compiler::{TurnCompiler, mechanical_summary};
pub use decisions::DecisionLog;
pub use keywords::{fts_query, jaccard, keywords};
pub use retrieve::Retrieval;
pub use snapshot::{ImportContext, ImportReport, export_jsonl, export_markdown, import_jsonl, snapshot_path};
pub use store::{
    AgentMemory, Filter, Hit, HitKind, Link, LinkKind, Memory, MemoryStore, MemoryType, MemoryWritten, NewMemory,
    RunMark, RunRecord, Staleness, Trust, VerifyState, check_content, short_id,
};

/// The longest memory, understanding or summary, in characters.
pub const MAX_CONTENT: usize = 200;

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error(transparent)]
    Store(#[from] teff_store::StoreError),
    #[error("{0}")]
    Invalid(String),
    #[error("no memory matches `{0}`")]
    NotFound(String),
    #[error("`{0}` fits several memories: {1}")]
    Ambiguous(String, String),
}

pub type Result<T, E = MemoryError> = std::result::Result<T, E>;

/// Models for the turn compiler and `/compile-memory`: a hook cannot reach the engine's own,
/// so memory commands hand them over, tests set them, else they are built once from settings.
pub struct ModelsCell {
    set: RwLock<Option<Arc<dyn Models>>>,
    lazy: Option<(Arc<Settings>, PathBuf)>,
    built: tokio::sync::OnceCell<std::result::Result<Arc<dyn Models>, String>>,
}

impl ModelsCell {
    /// Builds `RoleModels` from `settings` on first use.
    pub fn lazy(settings: Arc<Settings>, cache_dir: PathBuf) -> Self {
        ModelsCell {
            set: RwLock::new(None),
            lazy: Some((settings, cache_dir)),
            built: tokio::sync::OnceCell::new(),
        }
    }

    pub fn fixed(models: Arc<dyn Models>) -> Self {
        ModelsCell {
            set: RwLock::new(Some(models)),
            lazy: None,
            built: tokio::sync::OnceCell::new(),
        }
    }

    pub fn set(&self, models: Arc<dyn Models>) {
        *self.set.write().unwrap_or_else(|p| p.into_inner()) = Some(models);
    }

    /// The models in use; `Err` is the line to show when none can be built.
    pub async fn models(&self) -> std::result::Result<Arc<dyn Models>, String> {
        if let Some(m) = self.set.read().unwrap_or_else(|p| p.into_inner()).clone() {
            return Ok(m);
        }
        let Some((settings, cache)) = self.lazy.clone() else {
            return Err("no models are available".to_string());
        };
        self.built
            .get_or_init(|| async move {
                let built = tokio::task::spawn_blocking(move || RoleModels::new(settings, &cache))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                Ok(Arc::new(built) as Arc<dyn Models>)
            })
            .await
            .clone()
    }
}

/// The gate reads memories for contradiction checks through this.
pub struct GateMemory {
    store: Arc<MemoryStore>,
}

impl GateMemory {
    pub fn new(store: Arc<MemoryStore>) -> Self {
        GateMemory { store }
    }
}

impl MemorySource for GateMemory {
    fn candidates(&self, text: &str, n: usize) -> Vec<MemoryRef> {
        self.store
            .candidates(text, n)
            .unwrap_or_default()
            .into_iter()
            .map(|m| MemoryRef {
                id: m.id,
                content: m.content,
                kind: m.kind.as_str().into(),
                tags: m.sot_tags,
            })
            .collect()
    }

    fn failures(&self, paths: &[String]) -> Vec<String> {
        self.store.failures(paths).unwrap_or_default()
    }
}

/// The asker of a command-line run: the settings' judge mode and no remote lane, so a model tier is never assumed.
pub fn cli_asker(p: &Prepared, db: Arc<teff_store::Db>) -> Option<Arc<Asker>> {
    let sink = Arc::new(crate::gate::DecisionSink::new(db));
    let ask = Arc::new(Asker::new(Arc::new(crate::tokens::count), Some(sink)));
    let judge = &p.settings.config.judge;
    ask.set_mode(judge.mode);
    Some(ask)
}

/// The wiring line: the two hooks, the retrieval part, `/compile-memory` and `/memory`, the
/// gate's `MemorySource`, and the store, log and models cell in the builder's slots.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let (Some(db), Some(facts)) = (b.db().cloned(), b.facts().cloned()) else {
        return;
    };
    let store = Arc::new(MemoryStore::new(db.clone()).with_root(p.project.root.clone()));
    let log = Arc::new(DecisionLog::new(db.clone()));
    let models = Arc::new(ModelsCell::lazy(Arc::new(p.settings.clone()), p.home.cache()));
    let sot = b.get::<SotState>();
    let asker = b.get::<Asker>();
    let settings = Arc::new(p.settings.clone());
    let config = &p.settings.config;
    let root = p.project.root.clone();
    let sot_state = sot.clone().unwrap_or_else(|| Arc::new(SotState::load(root.clone(), Some(db.clone()))));
    let index = Arc::new(recall::RecallIndex::new(db.clone(), config.memory.recall.weights).with_floor(config.memory.recall.floor));
    let pipeline: Arc<dyn ask::AskPipeline> = Arc::new(pipeline::DefaultPipeline::new(
        db.clone(),
        root.clone(),
        index,
        sot_state.clone(),
        asker.clone(),
        Arc::new(verify::Verifier::new(db.clone(), root.clone())),
        sieve::SieveCfg::from_settings(&p.settings),
        config.memory.exhaustive_max_cards as usize,
    ));
    let packets = Arc::new(support::PacketLog::new());
    b.tools(Arc::new(
        tools::MemoryTools::new(db.clone(), root.clone(), settings.clone())
            .with_pipeline(pipeline.clone())
            .with_log(packets.clone())
            .with_sot(sot_state),
    ));
    b.hook(Arc::new(support::SupportCheck::new(db.clone(), asker.clone(), packets, config.memory.support_check)));
    b.hook(Arc::new(harness_lookups::PathTouch::new(db.clone(), settings)));
    let mut turn = TurnCompiler::new(db.clone(), facts, models.clone(), sot.clone())
        .with_triggers(p.settings.config.memory.compile.clone())
        .with_root(p.project.root.clone());
    if let Some(asker) = asker.clone() {
        turn = turn.with_asker(asker);
    }
    // gate::install runs first and puts the redactor; scribe rows pass through it (PM-MW-6).
    if let Some(redactor) = b.get::<crate::judge_privacy::RegexRedactor>() {
        turn = turn.with_redactor(redactor);
    }
    let compiler = Arc::new(turn);
    let harness = b.harness(p.settings.config.harness);
    b.hook(log.clone());
    b.hook(compiler.clone());
    b.turn_part(Arc::new(
        Retrieval::new(store.clone(), asker.clone(), p.settings.config.context.memory_budget as usize)
            .with_root(p.project.root.clone())
            .with_harness(harness)
            .with_weights(p.settings.config.memory.recall.weights)
            .with_pipeline(pipeline),
    ));
    if let Some(registry) = b.get::<crate::commands::Registry>() {
        let compile = Compiler::new(store.clone(), asker, sot.clone());
        registry.register(Arc::new(CompileCommand::new(compile, models.clone())));
        registry.register(Arc::new(MemoryCommand::new(store.clone(), sot, models.clone())));
    }
    if let Some(bridge) = b.get::<GateBridge>() {
        bridge.set_memory(Arc::new(harness_lookups::PlanMemory::new(GateMemory::new(store.clone()), db.clone())));
    }
    b.put(Arc::new(crate::workflow::UnderstandingSlot(log.clone())));
    b.put(store);
    b.put(log);
    b.put(models);
    b.put(compiler);
}
