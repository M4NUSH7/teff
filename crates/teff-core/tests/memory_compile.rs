//! `/compile-memory` on seeded databases: grouping, extraction, tag validation, the judge's same-fact
//! and contradiction answers, agent memory, and the marks that stop a second run.

#[path = "memory_support.rs"]
mod support;

use std::sync::Arc;

use support::*;
use teff_core::memory::{
    CompileError, CompileReport, Compiler, Filter, LinkKind, Memory, MemoryStore, MemoryType, NewMemory, Staleness,
};
use teff_core::models::Models;
use teff_core::protocol::{Role, SessionId};
use teff_core::sot::{SotState, Vocabulary};
use teff_gate::ask::Asker;
use teff_provider::{ChatRequest, Part};
use teff_store::Db;

const SOT: &str = "[[keyword]]\nname = \"GO\"\ndescription = \"Go code\"\npaths = [\"**/*.go\"]\n\n\
[[keyword]]\nname = \"OLD\"\ndescription = \"Retired\"\nstate = \"inactive\"\n";

struct Rig {
    tmp: tempfile::TempDir,
    db: Arc<Db>,
    store: Arc<MemoryStore>,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    Rig {
        store: Arc::new(MemoryStore::new(db.clone())),
        tmp,
        db,
    }
}

fn sot() -> Arc<SotState> {
    Arc::new(SotState::new(std::path::PathBuf::from("."), Vocabulary::parse(SOT).unwrap(), None, None))
}

impl Rig {
    fn compiler(&self, asker: Option<Arc<Asker>>) -> Compiler {
        Compiler::new(self.store.clone(), asker, Some(sot()))
    }

    async fn run(&self, c: &Compiler, models: &dyn Models) -> Result<CompileReport, CompileError> {
        c.run(models, None, "proj", self.tmp.path()).await
    }

    fn all(&self) -> Vec<Memory> {
        let mut all = self.store.list(&Filter { include_deleted: true, ..Default::default() }).unwrap();
        all.reverse();
        all
    }

    fn existing(&self, content: &str) -> Memory {
        let mut n = NewMemory::new(content, MemoryType::Convention);
        n.sources = vec!["old".into()];
        n.confidence = 0.5;
        self.store.insert(&n).unwrap()
    }
}

fn prompt_of(req: &ChatRequest) -> String {
    req.messages[0]
        .parts
        .iter()
        .filter_map(|p| if let Part::Text(t) = p { Some(t.as_str()) } else { None })
        .collect()
}

fn system_of(req: &ChatRequest) -> String {
    match &req.system[0] {
        Part::Text(t) => t.clone(),
        _ => unreachable!(),
    }
}

const ONE: &str = r#"[{"content": "Go files use tabs -> run gofmt", "type": "convention", "sot_tags": ["GO"], "confidence": 0.9}]"#;

#[tokio::test]
async fn inputs_are_grouped_by_first_tag_then_clustered_by_keyword_similarity() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs for indentation in go files", &["GO"], 1);
    decision(&r.db, "d2", "s1", 2, "tabs for indentation go files please", &["GO"], 2);
    decision(&r.db, "d3", "s1", 3, "database migrations need a rollback", &["GO"], 3);
    decision(&r.db, "d4", "s1", 4, "prefer short commit messages always", &[], 4);
    let (script, m) = models(&["[]", "[]", "[]"]);
    let report = r.run(&r.compiler(None), &m).await.unwrap();
    let prompts: Vec<String> = script.requests().iter().map(prompt_of).collect();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[0].contains("short commit messages") && !prompts[0].contains("tabs"), "{prompts:?}");
    assert!(prompts[1].contains("1. request: use tabs") && prompts[1].contains("2. request: tabs for indentation"), "{prompts:?}");
    assert!(prompts[1].contains("[GO]") && !prompts[1].contains("migrations"));
    assert!(prompts[2].contains("migrations"));
    assert_eq!(report.line(), "compiled 4 decisions, 0 failed turns: 0 new, 0 merged, 0 superseded");
    assert!(r.all().is_empty());
}

#[tokio::test]
async fn extraction_stores_a_memory_with_its_type_tags_confidence_and_sources() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &["GO"], 1);
    let (script, m) = models(&[ONE]);
    let report = r.run(&r.compiler(None), &m).await.unwrap();
    assert_eq!(report.line(), "compiled 1 decisions, 0 failed turns: 1 new, 0 merged, 0 superseded");
    let all = r.all();
    assert_eq!(all.len(), 1);
    let m = &all[0];
    assert_eq!(m.content, "Go files use tabs -> run gofmt");
    assert_eq!((m.kind, m.staleness), (MemoryType::Convention, Staleness::Fresh));
    assert_eq!((m.sot_tags.clone(), m.sources.clone()), (vec!["GO".to_string()], vec!["d1".to_string()]));
    assert!((m.confidence - 0.9).abs() < 1e-6 && m.compiled_at.is_some());
    let system = system_of(&script.requests()[0]);
    assert!(system.contains("GO: Go code") && !system.contains("OLD"), "{system}");
    assert!(system.contains("fact -> what to do"));
}

#[tokio::test]
async fn an_inactive_tag_is_rejected_and_regenerated_once_then_the_memory_is_untagged() {
    let bad = |tag: &str| ONE.replace("\"GO\"", &format!("\"{tag}\""));
    // Rejected, then a valid answer: the second one is stored.
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    let (script, m) = models(&[&bad("OLD"), ONE]);
    r.run(&r.compiler(None), &m).await.unwrap();
    assert_eq!(script.requests().len(), 2);
    let retry = prompt_of(&script.requests()[1]);
    assert!(retry.contains("rejected") && retry.contains("`OLD` is not an active keyword"), "{retry}");
    assert_eq!(r.all()[0].sot_tags, ["GO"]);
    // Still inactive (or unknown) after the regeneration: kept, untagged.
    for tag in ["OLD", "NOPE"] {
        let r = rig();
        decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
        let (script, m) = models(&[&bad(tag), &bad(tag)]);
        r.run(&r.compiler(None), &m).await.unwrap();
        assert_eq!(script.requests().len(), 2, "{tag}");
        let all = r.all();
        assert_eq!((all.len(), all[0].sot_tags.len()), (1, 0), "{tag}");
    }
}

#[tokio::test]
async fn the_same_fact_merges_into_the_old_memory() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    let old = r.existing("Go files use tabs");
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let a = asker(move |card, q| {
        log.lock().unwrap().push(card.to_string());
        match q {
            0 => yes(),
            1 => no(),
            _ => unknown(),
        }
    });
    let (_, m) = models(&[ONE]);
    let report = r.run(&r.compiler(Some(a)), &m).await.unwrap();
    assert_eq!((report.created, report.merged, report.superseded), (0, 1, 0));
    assert_eq!(r.all().len(), 1);
    let kept = r.store.get(&old.id).unwrap().unwrap();
    assert_eq!(kept.sources, ["old", "d1"]);
    assert!((kept.confidence - 0.9).abs() < 1e-6, "the larger confidence");
    assert_eq!(kept.content, "Go files use tabs");
    let cards = seen.lock().unwrap().clone();
    assert_eq!(cards[0], "A: Go files use tabs -> run gofmt\nB: Go files use tabs");
}

#[tokio::test]
async fn a_contradiction_supersedes_the_old_memory_with_links() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    let old = r.existing("Go files use spaces");
    let a = asker(|_, q| if q == 1 { yes() } else { no() });
    let (_, m) = models(&[ONE]);
    let report = r.run(&r.compiler(Some(a)), &m).await.unwrap();
    assert_eq!((report.created, report.merged, report.superseded), (1, 0, 1));
    let all = r.all();
    let new = all.iter().find(|m| m.id != old.id).unwrap();
    assert_eq!(new.supersedes.as_deref(), Some(old.id.as_str()));
    assert_eq!(new.staleness, Staleness::Fresh);
    assert_eq!(r.store.get(&old.id).unwrap().unwrap().staleness, Staleness::Stale);
    let kinds: Vec<LinkKind> = r.store.links(&new.id).unwrap().into_iter().filter(|l| l.source == new.id && l.target == old.id).map(|l| l.kind).collect();
    assert!(kinds.contains(&LinkKind::Supersedes) && kinds.contains(&LinkKind::Contradicts), "{kinds:?}");
    // The old one no longer comes back as a candidate.
    assert_eq!(r.store.candidates("Go files spaces", 5).unwrap().len(), 1);
}

#[tokio::test]
async fn unknown_answers_or_no_judge_keep_both_and_link_them_as_related() {
    for a in [Some(asker(|_, _| unknown())), None] {
        let r = rig();
        decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
        let old = r.existing("Go files use tabs sometimes");
        let (_, m) = models(&[ONE]);
        let report = r.run(&r.compiler(a), &m).await.unwrap();
        assert_eq!((report.created, report.merged, report.superseded), (1, 0, 0));
        let all = r.all();
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|m| m.staleness == Staleness::Fresh));
        let new = all.iter().find(|m| m.id != old.id).unwrap();
        assert_eq!(new.supersedes, None);
        let links = r.store.links(&new.id).unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!((links[0].kind, links[0].source.as_str(), links[0].target.as_str()), (LinkKind::Related, new.id.as_str(), old.id.as_str()));
    }
    // Definite "no" to both questions: unrelated, no link.
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    r.existing("Go files use tabs sometimes");
    let (_, m) = models(&[ONE]);
    r.run(&r.compiler(Some(asker(|_, q| if q == 2 { unknown() } else { no() }))), &m).await.unwrap();
    let new = r.all().pop().unwrap();
    assert!(r.store.links(&new.id).unwrap().is_empty());
}

#[tokio::test]
async fn judge_replaces_the_models_type_when_it_decodes_and_unknown_keeps_it() {
    for (answer, want) in [(choice(2), MemoryType::Preference), (unknown(), MemoryType::Convention)] {
        let r = rig();
        decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
        r.existing("Go files use tabs sometimes");
        let a = asker(move |_, q| if q == 2 { answer.clone() } else { no() });
        let (_, m) = models(&[ONE]);
        r.run(&r.compiler(Some(a)), &m).await.unwrap();
        let new = r.all().pop().unwrap();
        assert_eq!(new.content, "Go files use tabs -> run gofmt");
        assert_eq!(new.kind, want);
    }
}

#[tokio::test]
async fn failed_turns_are_clustered_and_a_subagents_go_to_its_roles_agent_memory() {
    let r = rig();
    session(&r.db, "sub", Some("checker"), "reviewer");
    summary(&r.db, "s1", 1, "FAILURE", "tests fail in the auth module", &["GO"], 10);
    summary(&r.db, "s1", 2, "PARTIAL", "migration half applied", &[], 11);
    summary(&r.db, "s1", 3, "SUCCESS", "everything worked", &[], 12);
    summary(&r.db, "sub", 1, "FAILURE", "lockfile is out of date", &[], 13);
    summary(&r.db, "sub", 2, "FAILURE", "lockfile is out of date", &[], 14);
    let (script, m) = models(&["[]", "[]"]);
    let report = r.run(&r.compiler(None), &m).await.unwrap();
    assert_eq!((report.failed_turns, report.agent), (4, 1));
    let prompts: String = script.requests().iter().map(prompt_of).collect::<Vec<_>>().join("\n");
    assert!(prompts.contains("failed turn: tests fail in the auth module") && prompts.contains("partial turn: migration half applied"));
    assert!(!prompts.contains("lockfile") && !prompts.contains("everything worked"));
    let mine = r.store.agent_memories(Role::Reviewer).unwrap();
    assert_eq!(mine.len(), 1, "deduplicated by exact content");
    assert_eq!((mine[0].content.as_str(), mine[0].sources.clone()), ("lockfile is out of date", vec!["sub:1".to_string()]));
    assert!(r.all().is_empty());
    assert!(r.store.agent_memories(Role::Worker).unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_turn_becomes_a_memory_with_its_summary_as_the_source() {
    let r = rig();
    summary(&r.db, "s1", 7, "FAILURE", "cargo test failed on the parser", &[], 10);
    let reply = r#"[{"content": "parser tests fail when the lockfile is stale -> run cargo update first", "type": "fact"}]"#;
    let (_, m) = models(&[reply]);
    r.run(&r.compiler(None), &m).await.unwrap();
    let all = r.all();
    assert_eq!(all[0].sources, ["s1:7"]);
    assert_eq!(all[0].confidence, 1.0, "confidence defaults to 1");
}

#[tokio::test]
async fn the_marks_advance_so_a_second_run_finds_nothing_new() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    summary(&r.db, "s1", 1, "FAILURE", "gofmt not run", &[], 10);
    let (script, m) = models(&[ONE, "[]"]);
    let c = r.compiler(None);
    let first = r.run(&c, &m).await.unwrap();
    assert_eq!((first.decisions, first.failed_turns), (1, 1));
    let requests = script.requests().len();
    let again = r.run(&c, &m).await.unwrap();
    assert_eq!(again.line(), "compiled 0 decisions, 0 failed turns: 0 new, 0 merged, 0 superseded");
    assert_eq!(script.requests().len(), requests, "no model call for nothing new");
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 2);
    assert_eq!(r.store.last_run().unwrap().through_decision.as_deref(), Some("d1"));
    // Only what came after is compiled next time.
    decision(&r.db, "d2", "s1", 2, "also name tests after the behaviour", &[], 20);
    summary(&r.db, "s1", 2, "FAILURE", "tests named badly", &[], 30);
    let (script, m) = models(&["[]", "[]"]);
    let third = r.run(&c, &m).await.unwrap();
    assert_eq!((third.decisions, third.failed_turns), (1, 1));
    let prompt: String = script.requests().iter().map(prompt_of).collect();
    assert!(prompt.contains("name tests after the behaviour") && !prompt.contains("use tabs"), "{prompt}");
}

#[tokio::test]
async fn without_a_utility_model_it_says_which_role_to_set_and_stops() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs", &[], 1);
    let err = r.run(&r.compiler(None), &NoModels).await.unwrap_err();
    assert!(matches!(err, CompileError::NoModel(_)));
    let text = err.to_string();
    assert!(text.contains("utility role") && text.contains("set the utility role"), "{text}");
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 0);
}

#[tokio::test]
async fn a_provider_failure_aborts_before_anything_is_written_or_marked() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    let (_, empty) = models(&[]);
    let err = r.run(&r.compiler(None), &empty).await.unwrap_err();
    assert!(matches!(err, CompileError::Model(_)), "{err}");
    assert!(r.all().is_empty());
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 0);
    let (_, m) = models(&[ONE]);
    assert_eq!(r.run(&r.compiler(None), &m).await.unwrap().created, 1);
}

#[tokio::test]
async fn a_group_whose_answers_never_validate_is_skipped_and_counted() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    let (script, m) = models(&["x", "y"]);
    let report = r.run(&r.compiler(None), &m).await.unwrap();
    assert_eq!((report.skipped, report.created), (1, 0));
    assert_eq!(script.requests().len(), 2);
    assert_eq!(r.store.last_run().unwrap().through_decision, None, "the skipped decision stays ahead of the mark");
}

#[tokio::test]
async fn a_skipped_cluster_is_retried_and_the_marks_stop_before_it() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    decision(&r.db, "d2", "s1", 2, "database migrations need a rollback", &[], 2);
    summary(&r.db, "s1", 1, "FAILURE", "gofmt was not run", &[], 10);
    summary(&r.db, "s1", 2, "FAILURE", "cargo update was missed", &[], 20);
    // Clusters run in order: d1 and d2 apart, then the two failed turns apart; only the second
    // decision and the second failed turn fail to validate.
    let (_, m) = models(&["[]", "x", "y", "[]", "x", "y"]);
    let report = r.run(&r.compiler(None), &m).await.unwrap();
    assert_eq!(report.skipped, 2);
    let mark = r.store.last_run().unwrap();
    assert_eq!((mark.through_decision.as_deref(), mark.through_summary_at), (Some("d1"), Some(10)));
    let (script, m) = models(&["[]", "[]"]);
    let again = r.run(&r.compiler(None), &m).await.unwrap();
    assert_eq!((again.decisions, again.failed_turns), (1, 1));
    let prompts: String = script.requests().iter().map(prompt_of).collect();
    assert!(prompts.contains("migrations") && prompts.contains("cargo update") && !prompts.contains("tabs"), "{prompts}");
}

#[tokio::test]
async fn subagent_memory_is_not_written_when_the_extraction_fails() {
    let r = rig();
    session(&r.db, "sub", Some("checker"), "reviewer");
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    summary(&r.db, "sub", 1, "FAILURE", "lockfile is out of date", &[], 13);
    let (_, empty) = models(&[]);
    let err = r.run(&r.compiler(None), &empty).await.unwrap_err();
    assert!(matches!(err, CompileError::Model(_)), "{err}");
    assert!(r.store.agent_memories(Role::Reviewer).unwrap().is_empty());
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 0);
}

#[tokio::test]
async fn a_summary_written_in_the_marks_millisecond_after_the_run_is_found_next_time() {
    let r = rig();
    // A mark at or after the run's own start, as when a turn ends while the run is going.
    let at = teff_store::now_ms() + 3_600_000;
    summary(&r.db, "s1", 1, "FAILURE", "gofmt was not run", &[], at);
    let (_, m) = models(&[r#"[{"content": "gofmt is not run -> run it first", "type": "fact"}]"#]);
    let c = r.compiler(None);
    assert_eq!(r.run(&c, &m).await.unwrap().failed_turns, 1);
    summary(&r.db, "s1", 2, "FAILURE", "cargo update was missed", &[], at);
    let (script, m) = models(&["[]"]);
    let again = r.run(&c, &m).await.unwrap();
    assert_eq!(again.failed_turns, 1, "only the new one; the first is in a memory's sources");
    let prompt = prompt_of(&script.requests()[0]);
    assert!(prompt.contains("cargo update") && !prompt.contains("gofmt"), "{prompt}");
}

#[tokio::test]
async fn a_non_json_first_answer_does_not_make_the_tag_check_strict_on_the_second() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    let (script, m) = models(&["not json", &ONE.replace("\"GO\"", "\"OLD\"")]);
    let report = r.run(&r.compiler(None), &m).await.unwrap();
    assert_eq!((report.skipped, report.created, script.requests().len()), (0, 1, 2));
    assert!(r.all()[0].sot_tags.is_empty(), "the inactive tag is dropped");
}

#[tokio::test]
async fn the_snapshot_lands_in_the_project_folder_as_jsonl_of_fresh_memories() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    let stale = r.existing("an old rule nobody follows");
    r.store.set_staleness(&stale.id, Staleness::Stale).unwrap();
    let (_, m) = models(&[ONE]);
    let report = r.run(&r.compiler(None), &m).await.unwrap();
    let path = r.tmp.path().join(".compile-memory-proj");
    assert_eq!(report.snapshot.as_deref(), Some(path.as_path()));
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<serde_json::Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 2, "the header and the one fresh memory");
    assert_eq!((lines[0]["teff_memory"].clone(), lines[0]["project"].clone()), (1.into(), "proj".into()));
    assert_eq!(lines[1]["content"], "Go files use tabs -> run gofmt");
    assert_eq!(lines[1]["type"], "convention");
}

#[tokio::test]
async fn usage_of_the_extraction_call_is_recorded_against_the_session() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    let (_, m) = models(&[ONE]);
    let sid = SessionId("s1".into());
    r.compiler(None).run(&m, Some(&sid), "proj", r.tmp.path()).await.unwrap();
    assert_eq!(count(&r.db, "SELECT count(*) FROM usage_log WHERE session_id = 's1'"), 1);
}

#[tokio::test]
async fn a_line_without_a_resolvable_citation_is_dropped_and_counted() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &["GO"], 1);
    let reply = r#"[
        {"content": "Go files use tabs -> run gofmt", "type": "convention", "cites": ["1"]},
        {"content": "Makefiles need hard tabs -> keep them", "type": "fact", "cites": ["9"]},
        {"content": "Releases are tagged by hand -> ask first", "type": "fact", "cites": ["commit:deadbeef00", "src/ghost.rs", "sym:Ghost", "adr:9999", "7", "0"]},
        {"content": "Commit subjects stay short -> keep them", "type": "preference"}
    ]"#;
    let (script, m) = models(&[reply]);
    let report = r.run(&r.compiler(None), &m).await.unwrap();
    assert_eq!((report.created, report.uncited), (2, 2));
    assert_eq!(
        report.line(),
        "compiled 1 decisions, 0 failed turns: 2 new, 0 merged, 0 superseded, 2 dropped without a citation"
    );
    let all = r.all();
    let kept: Vec<(&str, Vec<String>)> = all.iter().map(|m| (m.content.as_str(), m.sources.clone())).collect();
    assert_eq!(
        kept,
        [
            ("Go files use tabs -> run gofmt", vec!["d1".to_string()]),
            // No `cites` at all: the cluster the line came from is its citation.
            ("Commit subjects stay short -> keep them", vec!["d1".to_string()]),
        ]
    );
    assert!(system_of(&script.requests()[0]).contains("cites"));
}

#[tokio::test]
async fn resolvable_path_and_adr_citations_are_kept_and_a_cited_line_is_hashed() {
    let r = rig();
    let root = r.tmp.path().join("repo");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("docs/decisions")).unwrap();
    std::fs::write(root.join("src/a.rs"), "fn one() {}\nfn two() {}\n").unwrap();
    std::fs::write(root.join("docs/decisions/0033-memory.md"), "# 33\n").unwrap();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &["GO"], 1);
    let reply = r#"[
        {"content": "two is defined in a.rs -> read it first", "type": "fact", "cites": ["1", "src/a.rs:2", "src/a.rs:99", "src/nope.rs"]},
        {"content": "Memory recall follows the ADR -> read it", "type": "reference", "cites": ["adr:0033"]}
    ]"#;
    let (_, m) = models(&[reply]);
    let store = Arc::new(MemoryStore::new(r.db.clone()).with_root(root));
    let compiler = Compiler::new(store, None, Some(sot()));
    let report = r.run(&compiler, &m).await.unwrap();
    assert_eq!((report.created, report.uncited), (2, 0));
    let all = r.all();
    assert_eq!(
        all[0].sources,
        ["d1".to_string(), format!("src/a.rs:2#{}", teff_core::memory::verify::line_hash("fn two() {}"))]
    );
    assert_eq!(all[1].sources, ["adr:0033".to_string()]);
}

#[tokio::test]
async fn an_empty_cites_list_is_the_same_as_none_and_the_line_cites_its_cluster() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &["GO"], 1);
    let reply = r#"[{"content": "Go files use tabs -> run gofmt", "type": "convention", "sot_tags": [], "confidence": 1.0, "cites": []}]"#;
    let (script, m) = models(&[reply]);
    let report = r.run(&r.compiler(None), &m).await.unwrap();
    assert_eq!((report.created, report.uncited), (1, 0), "{}", report.line());
    let all = r.all();
    assert_eq!(all[0].sources, ["d1".to_string()]);
    // The template a model may copy shows a real citation, never an empty list.
    assert!(!system_of(&script.requests()[0]).contains("\"cites\": []"));
}

#[tokio::test]
async fn a_run_dropped_while_settling_leaves_every_memory_with_its_run_row() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "use tabs in Go files", &[], 1);
    decision(&r.db, "d2", "s1", 2, "database migrations need a rollback", &[], 2);
    let old = r.existing("Go files use tabs");
    // A slow judge: each comparison takes 400 ms, so the run is mid-settle at the deadline.
    let slow = asker(|_, q| {
        if q == 0 {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        unknown()
    });
    let (_, m) = models(&[
        r#"[{"content": "Go files use tabs -> run gofmt", "type": "convention"}]"#,
        r#"[{"content": "Go files end with a newline -> run gofmt", "type": "convention"}]"#,
    ]);
    let compiler = r.compiler(Some(slow));
    let dropped = tokio::time::timeout(std::time::Duration::from_millis(800), r.run(&compiler, &m)).await;
    assert!(dropped.is_err(), "the run is still settling at the deadline");
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while count(&r.db, "SELECT count(*) FROM compile_runs") == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the run row is written even though the caller gave up");
    let memories = r.all().len();
    assert_eq!(memories, 3, "the old memory and both new ones, with their run row");
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 1);
    let again = r.run(&r.compiler(None), &m).await.unwrap();
    assert_eq!((again.created, again.merged), (0, 0), "nothing is written twice");
    assert_eq!(r.all().len(), memories);
    assert!(r.store.get(&old.id).unwrap().is_some());
}
