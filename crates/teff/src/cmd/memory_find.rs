//! `teff memory find`, `teff memory show` and `teff memory eval --agentic` (24/05).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Args;
use serde_json::json;
use teff_core::memory::eval::{EvalSet, score_agentic};
use teff_core::memory::tools::{MemoryTools, find_query};
use teff_core::models::{Models, RoleModels};
use teff_core::protocol::{CallId, Role, SessionId};
use teff_core::session::Prepared;
use teff_core::tool::{AgentInfo, ToolCx, ToolProvider};
use teff_store::{Db, TeffHome};

/// `teff memory find <words...>` flags (06 section 3.1).
#[derive(Args, Debug)]
pub struct FindArgs {
    /// Words to search for
    pub words: Vec<String>,
    #[arg(long)]
    pub path: Option<String>,
    #[arg(long)]
    pub symbol: Option<String>,
    #[arg(long)]
    pub sot: Option<String>,
    #[arg(long)]
    pub kind: Option<String>,
    #[arg(long)]
    pub status: Option<String>,
    #[arg(long)]
    pub role: Option<String>,
    #[arg(long)]
    pub run: Option<String>,
    #[arg(long)]
    pub since: Option<String>,
    #[arg(long)]
    pub until: Option<String>,
    #[arg(long = "as-of")]
    pub as_of: Option<String>,
    #[arg(long)]
    pub deep: bool,
    #[arg(long, default_value_t = 10)]
    pub limit: usize,
}

/// `teff memory show <id> [--chain]` flags.
#[derive(Args, Debug)]
pub struct ShowArgs {
    /// A recall id such as `mem:<id>`, `dec:<id>` or `commit:<sha>`
    pub id: String,
    /// Follow supersede and source links
    #[arg(long)]
    pub chain: bool,
}

/// One line per hit for the project of `prepared`.
pub fn find(args: FindArgs, prepared: &Prepared, db: Arc<Db>) -> Result<String, String> {
    let query = find_query(&json!({
        "words": args.words, "path": args.path, "symbol": args.symbol, "sot": args.sot,
        "kind": args.kind, "status": args.status, "role": args.role, "run": args.run,
        "since": args.since, "until": args.until, "as_of": args.as_of, "deep": args.deep, "limit": args.limit
    }))?;
    MemoryTools::new(db, prepared.project.root.clone(), Arc::new(prepared.settings.clone()))
        .find(&query)
        .map_err(|e| e.to_string())
}

/// Body, sources, links and verify result of one row.
pub fn show(args: ShowArgs, prepared: &Prepared, db: Arc<Db>) -> Result<String, String> {
    MemoryTools::new(db, prepared.project.root.clone(), Arc::new(prepared.settings.clone()))
        .show(&args.id, args.chain)
        .map_err(|e| e.to_string())
}

/// `teff memory eval --agentic --sample N`: the eval through the two model tools.
pub fn eval_agentic(
    set: Option<PathBuf>,
    sample: usize,
    json: bool,
    home: &TeffHome,
    launch: &Path,
) -> Result<String, String> {
    let prepared = teff_core::session::prepare_in(home.clone(), launch).map_err(|e| e.to_string())?;
    let file = set.unwrap_or_else(|| prepared.project.root.join("benchmarks/memory/questions.toml"));
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let set = EvalSet::parse(&text).map_err(|e| e.at(&file.display().to_string()))?;
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).map_err(|e| e.to_string())?);
    let settings = Arc::new(prepared.settings);
    let memory = MemoryTools::new(db.clone(), prepared.project.root.clone(), settings.clone());
    let tools = memory.tools(&AgentInfo {
        role: Role::Orchestrator,
        depth: 0,
        writes: false,
        mcp: Vec::new(),
    });
    let models = RoleModels::new(settings.clone(), &home.cache()).map_err(|e| e.to_string())?;
    let picked = models
        .pick(Role::Orchestrator)
        .map_err(|e| format!("cannot select an eval model: {e:?}"))?;
    let (_cancel, cancel) = tokio::sync::watch::channel(false);
    let cx = ToolCx {
        session: SessionId(teff_store::new_id()),
        turn: 0,
        call: CallId(teff_store::new_id()),
        role: Role::Orchestrator,
        agent: None,
        root: prepared.project.root,
        folder: prepared.folder,
        db,
        harness: teff_core::config::HarnessCell::new(settings.config.harness),
        settings,
        index: None,
        write_set: None,
        cancel,
        access: None,
    };
    let report = crate::block_on(score_agentic(
        &set,
        sample,
        picked.provider.as_ref(),
        &picked.key.model,
        &tools,
        &cx,
    ))?;
    if json {
        serde_json::to_string(&report)
            .map(|s| s + "\n")
            .map_err(|e| e.to_string())
    } else {
        Ok(report.render())
    }
}
