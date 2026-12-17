//! `teff memory export|import`: move the project's memories to and from a file.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Subcommand;
use teff_core::memory::eval::{EvalSet, score_on_index};
use teff_core::memory::recall::RecallIndex;
use teff_core::memory::{ImportContext, MemoryStore, export_jsonl, export_markdown, import_jsonl};
use teff_core::session;
use teff_core::sot::SotState;
use teff_store::{Db, TeffHome};

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum MemoryCommand {
    /// Write the project's fresh memories as JSONL (or markdown with --md)
    Export {
        /// Write to this file instead of standard output
        #[arg(long)]
        out: Option<PathBuf>,
        /// Markdown grouped by type instead of JSONL
        #[arg(long)]
        md: bool,
    },
    /// Add the memories of an export file to this project
    Import {
        /// A file written by `teff memory export`
        file: PathBuf,
    },
    /// Score the pinned recall question set with the tier 1 scorer (no model)
    Eval {
        /// The question set (default: the set built into teff)
        #[arg(long = "questions", id = "questions", value_name = "FILE")]
        set: Option<PathBuf>,
        /// One JSON object instead of the table
        #[arg(long)]
        json: bool,
        /// Run the eval through the memory tool with a model (24/05)
        #[arg(long)]
        agentic: bool,
        /// Questions sampled in agentic mode
        #[arg(long, default_value_t = 40)]
        sample: usize,
        /// Search the recall weights on half the set and validate on the other half (24/09)
        #[arg(long, conflicts_with = "agentic")]
        tune: bool,
    },
    /// Ask the project's records a question and print the packet that answers it
    Ask(super::memory_run::AskArgs),
    /// List the known failures on paths
    Failures(super::memory_run::FailuresArgs),
    /// Write memories from design commits in the history (--dry-run shows them first)
    Backfill(super::memory_run::BackfillArgs),
    /// Score the question set at a tier (t0 to t3, ta) and name where each miss was lost
    EvalTier(super::memory_run::EvalTierArgs),
    /// Run the sieve calibration eval
    Calibrate(super::memory_run::SeedArgs),
    /// Run the scribe write-quality eval
    EvalScribe(super::memory_run::SeedArgs),
    /// Run the injection eval
    EvalInject(super::memory_run::SeedArgs),
    /// Report missing memory writes and index lag (exit 1 when any count is non-zero)
    Check {
        /// One JSON object instead of the table
        #[arg(long)]
        json: bool,
    },
    /// Search the recall index
    Find(super::memory_find::FindArgs),
    /// Show one recall row with its sources, links and verify result
    Show(super::memory_find::ShowArgs),
    /// Dig through git history for a path or symbol
    Dig(super::memory_dig::DigArgs),
    /// Re-run every recall source
    Reindex(super::memory_dig::ReindexArgs),
    /// Move raw memory files older than the archive age into a zip
    Archive(super::memory_archive::ArchiveArgs),
}

/// `teff memory eval --tune`: the weight search table, exit 1 on any error.
fn run_tune(set: Option<PathBuf>, json: bool) -> ExitCode {
    let result = TeffHome::resolve().map_err(|e| e.to_string()).and_then(|home| {
        let launch = std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
        super::memory_tune::tune(set, json, &home, &launch)
    });
    match result {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teff memory eval: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `teff memory check`: 0 when every count is zero, 1 when any is not, 2 when the checks could not run.
fn run_check(json: bool) -> ExitCode {
    let result = TeffHome::resolve().map_err(|e| e.to_string()).and_then(|home| {
        let launch = std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
        let prepared = session::prepare_in(home, &launch).map_err(|e| e.to_string())?;
        let db = Db::open(&prepared.folder.join("teff.db")).map_err(|e| e.to_string())?;
        teff_core::memory::check::run_checks(&db, &prepared.project.root).map_err(|e| e.to_string())
    });
    match result {
        Ok(report) => {
            print!("{}", if json { report.json() } else { report.text() });
            if report.clean() { ExitCode::SUCCESS } else { ExitCode::from(1) }
        }
        Err(e) => {
            eprintln!("teff memory check: {e}");
            ExitCode::from(2)
        }
    }
}

/// Why `eval` stopped: a set that does not load is exit 2, anything else exit 1.
enum EvalStop {
    Set(String),
    Other(String),
}

// [SOT:eval:embedded-set] The question set compiled into the binary.
pub(crate) const EMBEDDED_SET: &str = include_str!("../../../../benchmarks/memory/questions.toml");

/// The eval set text and the label used in its parse errors.
pub(crate) fn load_set(set: Option<PathBuf>) -> Result<(String, String), String> {
    match set {
        Some(path) => {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok((text, path.display().to_string()))
        }
        None => Ok((EMBEDDED_SET.to_string(), "embedded questions.toml".to_string())),
    }
}

pub fn run(cmd: MemoryCommand) -> ExitCode {
    if let MemoryCommand::Eval { set, json, agentic, sample, tune } = cmd {
        return if tune {
            run_tune(set, json)
        } else if agentic {
            run_agentic(set, sample, json)
        } else {
            run_eval(set, json)
        };
    }
    if let MemoryCommand::Check { json } = cmd {
        return run_check(json);
    }
    if let MemoryCommand::EvalTier(args) = cmd {
        return super::memory_run::eval_tier(args);
    }
    if let MemoryCommand::Ask(args) = cmd {
        return super::memory_run::ask(args);
    }
    if let MemoryCommand::Failures(args) = cmd {
        return super::memory_run::failures(args);
    }
    if let MemoryCommand::Backfill(args) = cmd {
        return super::memory_run::backfill(args);
    }
    if let MemoryCommand::Calibrate(args) = cmd {
        return super::memory_run::calibrate(args);
    }
    if let MemoryCommand::EvalScribe(args) = cmd {
        return super::memory_run::eval_scribe(args);
    }
    if let MemoryCommand::EvalInject(args) = cmd {
        return super::memory_run::eval_inject(args);
    }
    let result = TeffHome::resolve().map_err(|e| e.to_string()).and_then(|home| {
        let launch = std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
        run_in(cmd, &home, &launch)
    });
    match result {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teff memory: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_agentic(set: Option<PathBuf>, sample: usize, json: bool) -> ExitCode {
    let result = TeffHome::resolve().map_err(|e| e.to_string()).and_then(|home| {
        let launch = std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
        super::memory_find::eval_agentic(set, sample, json, &home, &launch)
    });
    match result {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teff memory eval: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_eval(set: Option<PathBuf>, json: bool) -> ExitCode {
    let result = TeffHome::resolve().map_err(|e| EvalStop::Other(e.to_string())).and_then(|home| {
        let launch = std::env::current_dir()
            .map_err(|e| EvalStop::Other(format!("cannot read the current folder: {e}")))?;
        eval_in(set, json, &home, &launch)
    });
    match result {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(EvalStop::Set(e)) => {
            eprintln!("teff memory eval: {e}");
            ExitCode::from(2)
        }
        Err(EvalStop::Other(e)) => {
            eprintln!("teff memory eval: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The eval table or JSON for the project around `launch`, scored on its memory and decision FTS.
fn eval_in(set: Option<PathBuf>, json: bool, home: &TeffHome, launch: &Path) -> Result<String, EvalStop> {
    let other = |e: String| EvalStop::Other(e);
    let prepared = session::prepare_in(home.clone(), launch).map_err(|e| other(e.to_string()))?;
    let (text, label) = load_set(set).map_err(EvalStop::Set)?;
    let questions = EvalSet::parse(&text).map_err(|e| EvalStop::Set(e.at(&label)))?;
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).map_err(|e| other(e.to_string()))?);
    // scored on the recall index (spec 24/02 item 7); a failed search is the error, never scored
    let index = RecallIndex::new(db, prepared.settings.config.memory.recall.weights)
        .with_floor(prepared.settings.config.memory.recall.floor);
    let report = score_on_index(&questions, &index).map_err(|e| other(format!("search failed: {e}")))?;
    if json {
        serde_json::to_string(&report).map(|s| s + "
").map_err(|e| other(e.to_string()))
    } else {
        Ok(report.render())
    }
}

/// What the command prints, for the project around `launch`.
fn run_in(cmd: MemoryCommand, home: &TeffHome, launch: &Path) -> Result<String, String> {
    let prepared = session::prepare_in(home.clone(), launch).map_err(|e| e.to_string())?;
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).map_err(|e| e.to_string())?);
    let store = MemoryStore::new(db.clone());
    match cmd {
        MemoryCommand::Eval { .. } => Err("eval runs through its own exit path".to_string()),
        MemoryCommand::Check { .. } => Err("check runs through its own exit path".to_string()),
        MemoryCommand::EvalTier(_) => Err("eval-tier is handled before this point".to_string()),
        MemoryCommand::Ask(_) => Err("ask is handled before this point".to_string()),
        MemoryCommand::Failures(_) => Err("failures is handled before this point".to_string()),
        MemoryCommand::Backfill(_) => Err("backfill is handled before this point".to_string()),
        MemoryCommand::Calibrate(_) => Err("calibrate is handled before this point".to_string()),
        MemoryCommand::EvalScribe(_) => Err("eval-scribe is handled before this point".to_string()),
        MemoryCommand::EvalInject(_) => Err("eval-inject is handled before this point".to_string()),
        MemoryCommand::Find(args) => super::memory_find::find(args, &prepared, db),
        MemoryCommand::Show(args) => super::memory_find::show(args, &prepared, db),
        MemoryCommand::Dig(args) => super::memory_dig::dig(args, &prepared, db),
        MemoryCommand::Reindex(args) => super::memory_dig::reindex(args, &prepared, db),
        MemoryCommand::Archive(args) => super::memory_archive::archive(args, &prepared, db),
        MemoryCommand::Export { out, md } => {
            let text = if md {
                export_markdown(&store)
            } else {
                export_jsonl(&store, &prepared.project.name)
            }
            .map_err(|e| e.to_string())?;
            match out {
                Some(path) => write(&path, &text).map(|()| format!("exported to {}\n", path.display())),
                None => Ok(text),
            }
        }
        MemoryCommand::Import { file } => {
            let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let sot = Arc::new(SotState::load(prepared.project.root.clone(), Some(db)));
            let report = import_jsonl(&store, &text, &ImportContext::for_project(&store, Some(sot)))
                .map_err(|e| e.to_string())?;
            Ok(format!("{}\n", report.line()))
        }
    }
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use teff_core::memory::{Filter, MemoryType, NewMemory};

    use super::*;

    struct Setup {
        _tmp: tempfile::TempDir,
        home: TeffHome,
        a: PathBuf,
        b: PathBuf,
    }

    fn setup() -> Setup {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("alpha"), tmp.path().join("beta"));
        for root in [&a, &b] {
            std::fs::create_dir_all(root.join(".teff")).unwrap();
        }
        std::fs::write(
            b.join(".teff/sot.toml"),
            "[[keyword]]\nname = \"GO\"\ndescription = \"Go code\"\n",
        )
        .unwrap();
        Setup {
            home: TeffHome::at(tmp.path().join("home")),
            _tmp: tmp,
            a,
            b,
        }
    }

    fn store_of(s: &Setup, root: &Path) -> MemoryStore {
        let prepared = session::prepare_in(s.home.clone(), root).unwrap();
        MemoryStore::new(Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap()))
    }

    #[test]
    fn export_then_import_moves_memories_into_another_project() {
        let s = setup();
        {
            let store = store_of(&s, &s.a);
            for (text, kind, tags) in [
                ("Go files use tabs", MemoryType::Convention, vec!["GO", "OLD"]),
                ("the build needs protoc", MemoryType::Fact, vec![]),
            ] {
                let mut n = NewMemory::new(text, kind).by(teff_core::memory::ledger::Writer::User);
                n.sot_tags = tags.into_iter().map(String::from).collect();
                store.insert(&n).unwrap();
            }
        }
        let file = s.a.join("m.jsonl");
        let out = run_in(MemoryCommand::Export { out: Some(file.clone()), md: false }, &s.home, &s.a).unwrap();
        assert_eq!(out, format!("exported to {}\n", file.display()));
        let first = std::fs::read_to_string(&file).unwrap();
        let header: serde_json::Value = serde_json::from_str(first.lines().next().unwrap()).unwrap();
        assert_eq!((header["teff_memory"].clone(), header["project"].clone()), (1.into(), "alpha".into()));

        let said = run_in(MemoryCommand::Import { file: file.clone() }, &s.home, &s.b).unwrap();
        assert_eq!(said, "imported 2 from alpha: 0 already present, 1 tags dropped, 0 symbols dropped, 0 lines skipped\n");
        let got = store_of(&s, &s.b).list(&Filter::default()).unwrap();
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|m| m.origin.as_deref() == Some("alpha")));
        assert_eq!(got.iter().find(|m| m.content == "Go files use tabs").unwrap().sot_tags, ["GO"]);
        // Again: nothing is added.
        let again = run_in(MemoryCommand::Import { file }, &s.home, &s.b).unwrap();
        assert!(again.starts_with("imported 0 from alpha: 2 already present"), "{again}");
    }

    #[test]
    fn export_without_a_file_returns_the_jsonl_and_md_returns_markdown() {
        let s = setup();
        let mut n = NewMemory::new("Go files use tabs", MemoryType::Convention).by(teff_core::memory::ledger::Writer::User);
        n.sot_tags = vec!["GO".into()];
        store_of(&s, &s.a).insert(&n).unwrap();
        let jsonl = run_in(MemoryCommand::Export { out: None, md: false }, &s.home, &s.a).unwrap();
        assert_eq!(jsonl.lines().count(), 2);
        assert!(jsonl.lines().nth(1).unwrap().contains("Go files use tabs"));
        let md = run_in(MemoryCommand::Export { out: None, md: true }, &s.home, &s.a).unwrap();
        assert_eq!(md, "## convention\n- Go files use tabs (convention; GO)\n\n");
    }

    #[test]
    fn import_refuses_a_file_that_is_not_an_export_and_a_missing_file() {
        let s = setup();
        let plain = s.a.join("notes.md");
        std::fs::write(&plain, "- just a note\n").unwrap();
        let err = run_in(MemoryCommand::Import { file: plain }, &s.home, &s.b).unwrap_err();
        assert!(err.contains("not a teff memory export"), "{err}");
        let err = run_in(MemoryCommand::Import { file: s.a.join("nope.jsonl") }, &s.home, &s.b).unwrap_err();
        assert!(err.contains("nope.jsonl"), "{err}");
        assert!(store_of(&s, &s.b).list(&Filter::default()).unwrap().is_empty());
    }

    #[test]
    fn eval_stops_on_a_search_error_instead_of_scoring_it() {
        let s = setup();
        let prepared = session::prepare_in(s.home.clone(), &s.a).unwrap();
        {
            let db = Db::open(&prepared.folder.join("teff.db")).unwrap();
            db.write(|tx| {
                tx.execute("DROP TABLE recall_rows", [])?;
                Ok(())
            })
            .unwrap();
        }
        let set = s.a.join("questions.toml");
        let question = "[[question]]\nid = \"q1\"\ncategory = \"abstention\"\ntext = \"Who deployed teff to Mars\"\n";
        let pin = "pinned_commit = \"107fee6f\"\npinned_date = \"2026-11-07\"\ngold = []\nphrased_by = \"second\"\n";
        std::fs::write(&set, format!("{question}{pin}")).unwrap();
        match eval_in(Some(set), false, &s.home, &s.a) {
            Err(EvalStop::Other(e)) => assert!(e.contains("search failed"), "{e}"),
            Err(EvalStop::Set(e)) => panic!("the set is fine: {e}"),
            Ok(table) => panic!("a failed search was scored: {table}"),
        }
    }
}
