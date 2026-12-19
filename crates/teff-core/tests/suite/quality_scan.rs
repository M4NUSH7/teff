use crate::loop_common;
use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::gate::{DecisionSink, GateBridge};
use teff_core::index::{CodeIndex, symbols_in_source, open_code};
use teff_core::quality::{QualityReport, scan_changed};
use teff_core::session::{Approvals, SessionOptions, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_gate::ask::Asker;
use teff_gate::evidence::QualityFinding;
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::protocol::{Answer, Decoded};
use teff_gate::{Attempt, GateResult};
use teff_store::StorePaths;

struct Project {
    dir: tempfile::TempDir,
    index: CodeIndex,
}

fn project(files: &[(&str, &str)]) -> Project {
    let dir = tempfile::tempdir().unwrap();
    for (path, src) in files {
        let p = dir.path().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, src).unwrap();
    }
    let db = open_code(&StorePaths::at(dir.path())).unwrap().db;
    let index = CodeIndex::open(db, dir.path().to_path_buf()).unwrap();
    Project { dir, index }
}

fn scan(p: &Project, heads: &[(&str, &str)], changed: &[&str], with_index: bool) -> QualityReport {
    let heads: HashMap<String, String> = heads.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
    let changed: Vec<String> = changed.iter().map(|c| (*c).to_owned()).collect();
    scan_changed(p.dir.path(), &changed, with_index.then_some(&p.index), &|rel| heads.get(rel).cloned())
}

fn rule<'a>(r: &'a QualityReport, name: &str) -> Vec<&'a QualityFinding> {
    r.findings.iter().filter(|f| f.rule == name).collect()
}

fn lines(n: usize) -> String {
    "// filler\n".repeat(n)
}

const OLD_HELPER: &str = "/// why\npub fn helper() {}\n";

#[test]
fn a_new_export_that_another_file_exports_is_reported() {
    let p = project(&[("src/old.rs", OLD_HELPER), ("src/new.rs", "/// why\npub fn helper() {}\n/// why\npub fn unique_thing() {}\n")]);
    let r = scan(&p, &[], &["src/new.rs"], true);
    let found = rule(&r, "generic_name");
    assert_eq!(found.len(), 1, "{r:?}");
    assert_eq!(found[0].path, "src/new.rs");
    assert_eq!(found[0].line, 2);
    assert_eq!(found[0].message, "exported name helper already exists in src/old.rs");
    assert!(r.notes.is_empty());
}

#[test]
fn the_message_counts_the_other_files() {
    let p = project(&[("src/a.rs", OLD_HELPER), ("src/b.rs", OLD_HELPER), ("src/c.rs", OLD_HELPER), ("src/new.rs", OLD_HELPER)]);
    let r = scan(&p, &[], &["src/new.rs"], true);
    let found = rule(&r, "generic_name");
    assert!(found[0].message.starts_with("exported name helper already exists in src/"), "{found:?}");
    assert!(found[0].message.ends_with(" (and 2 more)"), "{found:?}");
}

#[test]
fn an_export_head_already_had_is_not_reported() {
    let p = project(&[("src/old.rs", OLD_HELPER), ("src/new.rs", "/// why\npub fn helper() {}\n// edit\n")]);
    let r = scan(&p, &[("src/new.rs", OLD_HELPER)], &["src/new.rs"], true);
    assert!(rule(&r, "generic_name").is_empty(), "{r:?}");
}

#[test]
fn idiom_names_tests_and_declarations_are_skipped() {
    let ts = "export function render() {}\nexport default function index() {}\n";
    let p = project(&[
        ("web/a.ts", ts),
        ("web/b.ts", ts),
        ("web/tests/c.ts", "export function other() {}\nlet a: any = 1;\n"),
        ("web/other.ts", "export function other() {}\n"),
        ("web/d.test.ts", "export function other() {}\n"),
        ("web/e.spec.ts", "export function other() {}\n"),
        ("web/f.d.ts", "export function other(): void;\n"),
        ("web/g_test.go", "package g\nfunc Other() {}\n"),
    ]);
    let all = ["web/b.ts", "web/tests/c.ts", "web/d.test.ts", "web/e.spec.ts", "web/f.d.ts", "web/g_test.go"];
    let r = scan(&p, &[], &all, true);
    assert!(rule(&r, "generic_name").is_empty(), "{r:?}");
    assert!(r.findings.iter().all(|f| f.path == "web/b.ts"), "skipped paths report nothing: {r:?}");
}

#[test]
fn the_idiom_lists_cover_each_language() {
    let p = project(&[
        ("a/x.rs", "pub fn main() {}\npub fn default() {}\n"),
        ("a/y.rs", "pub fn main() {}\npub fn default() {}\n"),
        ("a/x.py", "def __init__():\n    pass\n"),
        ("a/y.py", "def __init__():\n    pass\n"),
        ("a/x.go", "package a\nfunc Init() {}\nfunc main() {}\n"),
        ("a/y.go", "package a\nfunc main() {}\n"),
    ]);
    let r = scan(&p, &[], &["a/y.rs", "a/y.py", "a/y.go"], true);
    assert!(rule(&r, "generic_name").is_empty(), "{r:?}");
}

#[test]
fn no_index_adds_a_note_and_skips_only_the_name_rule() {
    let p = project(&[("src/old.rs", OLD_HELPER), ("src/new.rs", "pub fn helper() {}\n")]);
    let r = scan(&p, &[], &["src/new.rs"], false);
    assert!(rule(&r, "generic_name").is_empty());
    assert_eq!(rule(&r, "no_why").len(), 1, "other rules still run: {r:?}");
    assert_eq!(r.notes, vec!["quality: the code index is off; name checks skipped".to_owned()]);
}

#[test]
fn a_file_growing_past_a_thousand_lines_is_reported() {
    let p = project(&[("a.ts", &lines(1200)), ("b.ts", &lines(1200)), ("c.ts", &lines(900)), ("d.ts", &lines(1200)), ("e.ts", &lines(1200))]);
    let (was_a, was_b, was_c, was_d) = (lines(1190), lines(1300), lines(500), lines(1200));
    let heads = [("a.ts", was_a.as_str()), ("b.ts", was_b.as_str()), ("c.ts", was_c.as_str()), ("d.ts", was_d.as_str())];
    let r = scan(&p, &heads, &["a.ts", "b.ts", "c.ts", "d.ts", "e.ts"], true);
    let found = rule(&r, "file_growth");
    let paths: Vec<_> = found.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["a.ts", "e.ts"], "grew, and a new file counts 0; shrunk, small and equal do not: {found:?}");
    assert_eq!(found[0].line, 1);
    assert_eq!(found[0].message, "file is 1200 lines (was 1190); split it before it grows further");
    assert_eq!(found[1].message, "file is 1200 lines (was 0); split it before it grows further");
}

#[test]
fn a_new_definition_needs_a_comment_above_it() {
    let head = "pub fn old() {}\n";
    let now = "pub fn old() {}\n\nfn bare() {}\n\n/// why\nfn documented() {}\n\n/// why\n#[derive(Debug)]\nstruct Decorated;\n\n#[test]\nfn a_test() {}\n\nimpl Decorated {\n    fn method(&self) {}\n}\n\nenum Loose {\n    A,\n}\n";
    let p = project(&[("src/a.rs", now)]);
    let r = scan(&p, &[("src/a.rs", head)], &["src/a.rs"], true);
    let found = rule(&r, "no_why");
    let named: Vec<_> = found.iter().map(|f| f.message.as_str()).collect();
    assert_eq!(
        named,
        ["new function bare has no one-line comment saying why it exists", "new enum Loose has no one-line comment saying why it exists"],
        "{found:?}"
    );
    assert_eq!(found[0].line, 3);
}

#[test]
fn python_and_go_comments_count_as_a_why() {
    let py = "def documented():\n    \"\"\"why\"\"\"\n    return 1\n\n\ndef bare():\n    return 1\n\n\n# why\ndef commented():\n    return 1\n\n\n@decorator\ndef decorated():\n    return 1\n";
    let go = "package a\n\n// A says why.\nfunc A() {}\n\nfunc B() {}\n";
    let p = project(&[("a/x.py", py), ("a/x.go", go)]);
    let r = scan(&p, &[], &["a/x.py", "a/x.go"], false);
    let named: Vec<_> = rule(&r, "no_why").iter().map(|f| f.message.clone()).collect();
    assert_eq!(
        named,
        [
            "new function bare has no one-line comment saying why it exists",
            "new function decorated has no one-line comment saying why it exists",
            "new function B has no one-line comment saying why it exists"
        ],
        "{r:?}"
    );
}

#[test]
fn a_decorator_between_the_comment_and_the_definition_is_skipped() {
    let ts = "// why\n@sealed\nexport class Box {}\n";
    let p = project(&[("a.ts", ts)]);
    let r = scan(&p, &[], &["a.ts"], false);
    assert!(rule(&r, "no_why").is_empty(), "{r:?}");
}

#[test]
fn any_is_counted_against_head_and_the_latest_lines_are_reported() {
    let head = "let a: any = 1;\n";
    let now = "let a: any = 1;\nlet b = c as any;\n// d: any in a comment\nlet e: any[] = [];\nlet f: Array<any> = [];\nlet g: company[] = [];\nlet h: anything = 1;\n";
    let p = project(&[("a.ts", now)]);
    let r = scan(&p, &[("a.ts", head)], &["a.ts"], false);
    let found = rule(&r, "ts_any");
    let at: Vec<_> = found.iter().map(|f| f.line).collect();
    assert_eq!(at, [2, 4, 5], "four uses now, one in head: the latest three: {found:?}");
    assert_eq!(found[0].message, "new use of any; give it a real type");
}

#[test]
fn string_ids_are_counted_against_head() {
    let head = "type A = { userId: string };\n";
    let now = "type A = { userId: string };\ntype B = { id?: string; name: string; ids: string[]; orderID: string; count: number };\nfunction f(sessionId: string, label: string) {}\n";
    let p = project(&[("a.tsx", now)]);
    let r = scan(&p, &[("a.tsx", head)], &["a.tsx"], false);
    let found = rule(&r, "ts_string_id");
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found.iter().all(|f| f.message == "id typed as plain string; use a named id type"));
    assert_eq!(found.iter().map(|f| f.line).collect::<Vec<_>>(), [2, 2, 3]);
}

#[test]
fn typescript_rules_do_not_run_on_other_languages() {
    let p = project(&[("a.py", "def f(user_id: str, x: any):\n    \"\"\"why\"\"\"\n")]);
    let r = scan(&p, &[], &["a.py"], false);
    assert!(rule(&r, "ts_any").is_empty() && rule(&r, "ts_string_id").is_empty(), "{r:?}");
}

#[test]
fn a_new_file_reports_every_finding() {
    let src = "export function helper(userId: string): any { return 1 }\n".to_owned() + &lines(1100);
    let p = project(&[("src/old.ts", "// why\nexport function helper() {}\n"), ("src/new.ts", &src)]);
    let r = scan(&p, &[], &["src/new.ts"], true);
    let mut rules: Vec<_> = r.findings.iter().map(|f| f.rule.as_str()).collect();
    rules.sort();
    assert_eq!(rules, ["file_growth", "generic_name", "no_why", "ts_any", "ts_string_id"], "{r:?}");
}

#[test]
fn an_unchanged_file_with_old_faults_reports_nothing() {
    let src = "export function helper(userId: string): any { return 1 }\n".to_owned() + &lines(1100);
    let p = project(&[("src/old.ts", "// why\nexport function helper() {}\n"), ("src/new.ts", &src)]);
    let r = scan(&p, &[("src/new.ts", &src)], &["src/new.ts"], true);
    assert!(r.findings.is_empty(), "{r:?}");
}

#[test]
fn each_rule_is_capped_with_one_note() {
    let src: String = (0..12).map(|i| format!("let a{i}: any = {i};\n")).collect();
    let p = project(&[("a.ts", &src)]);
    let r = scan(&p, &[], &["a.ts"], false);
    assert_eq!(rule(&r, "ts_any").len(), 10);
    assert_eq!(rule(&r, "ts_any")[0].line, 1);
    assert!(r.notes.contains(&"quality: 2 more ts_any findings".to_owned()), "{:?}", r.notes);
}

#[test]
fn a_changed_file_that_is_gone_or_has_no_language_is_ignored() {
    let p = project(&[("notes.md", "# x\n")]);
    let r = scan(&p, &[], &["notes.md", "missing.rs"], true);
    assert_eq!(r, QualityReport::default());
}

#[test]
fn symbols_in_source_agree_with_the_index() {
    let src = "mod m {\n    pub fn inner() {}\n}\npub struct S;\nimpl S {\n    pub fn run(&self) {}\n}\nfn hidden() {}\npub trait T {}\n";
    let p = project(&[("src/lib.rs", src)]);
    p.index.rebuild().unwrap();
    let from_index: Vec<_> = p
        .index
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .map(|s| (s.name, s.kind, s.exported, s.start_line))
        .collect();
    let from_source: Vec<_> = symbols_in_source(src, "src/lib.rs").into_iter().map(|s| (s.name, s.kind, s.exported, s.start_line)).collect();
    assert!(from_index.len() >= 4, "{from_index:?}");
    assert_eq!(from_source, from_index);
    assert!(symbols_in_source(src, "notes.md").is_empty());
}

// The review path: a committed file is edited to gain a duplicate export and past 1,000 lines.
fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(root)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn task() -> TaskPlan {
    TaskPlan {
        id: "T1".into(),
        title: "component".into(),
        steps: vec!["write a.py".into()],
        write_set: vec!["a.py".into()],
        files: vec!["a.py".into()],
        est_lines: 20,
        ..Default::default()
    }
}

struct ReviewRun {
    results: Arc<Mutex<Vec<GateResult>>>,
}

impl Pipeline for ReviewRun {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let gate = t.get::<GateBridge>().unwrap();
            let task = task();
            let plan = Plan { decisions: Vec::new(), understanding: "write a.py".into(), tasks: vec![task.clone()] };
            gate.plan(t, &prompt, &plan, Attempt::default()).await;
            {
                let (agent, io) = t.split();
                agent.run(prompt.clone(), io).await?;
            }
            let result = gate.review(t, &task, Attempt::default()).await;
            self.results.lock().unwrap().push(result);
            Ok(())
        })
    }
}

#[tokio::test]
async fn the_review_stores_the_quality_findings_in_the_decision_evidence() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[plan]\nenforce=false\n[permissions]\nmode='auto'\nask=[]\n").unwrap();
    let shared = "def shared():\n    \"\"\"why\"\"\"\n    return 1\n";
    std::fs::write(env.root.join("a.py"), "def keep():\n    \"\"\"why\"\"\"\n    return 1\n").unwrap();
    std::fs::write(env.root.join("b.py"), shared).unwrap();
    std::fs::write(env.root.join(".gitignore"), "target/\n").unwrap();
    git(&env.root, &["init", "-q", "-b", "main"]);
    git(&env.root, &["add", "-A"]);
    git(&env.root, &["commit", "-q", "-m", "base"]);
    let edited = format!("def keep():\n    \"\"\"why\"\"\"\n    return 1\n\n\n{shared}{}", "# filler\n".repeat(1100));

    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let (settings, root, folder) = (Arc::new(prepared.settings.clone()), prepared.project.root.clone(), prepared.folder.clone());
    let code = open_code(&prepared.paths).unwrap().db;
    let script = ScriptedProvider::new(vec![
        tool_reply("I will write the file.", &[("w", "write", json!({"path": "a.py", "content": edited}))]),
        text_reply("done"),
    ]);
    let results = Arc::new(Mutex::new(vec![]));
    let got = results.clone();
    let options = SessionOptions {
        approvals: Approvals::Interactive,
        builder: Some(Box::new(move |b| {
            let db = b.db().unwrap().clone();
            let sink = Arc::new(DecisionSink::new(db.clone()));
            let asker = Asker::scripted(Arc::new(|_, _, qs| {
                qs.iter().map(|_| Answer { probabilities: vec![0.9], decoded: Decoded::Noul(true), checkpoint: "fixture".into(), cached: false }).collect()
            }));
            let index = Arc::new(CodeIndex::open(code, root.clone()).unwrap());
            let gate = Arc::new(GateBridge::new(
                Arc::new(asker.with_sink(sink.clone())),
                db,
                Some(index),
                b.get(),
                settings,
                root,
                folder,
                sink,
                b.facts().unwrap().clone(),
            ));
            b.put(gate.clone());
            b.hook(gate.clone());
            b.turn_part(gate);
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.pipeline(Arc::new(ReviewRun { results: got }));
        })),
        ..Default::default()
    };
    let (mut front, handle) = teff_core::session::open(prepared, options).unwrap();
    started(&mut front).await;
    run_turn(&mut front, "write a.py").await;
    finish(front, handle).await;
    let result = results.lock().unwrap().last().cloned().expect("review ran");
    let db = env.db();
    db.flush().unwrap();
    let evidence: String = db.read(|c| Ok(c.query_row("SELECT evidence FROM gate_decisions WHERE phase='review'", [], |r| r.get(0))?)).unwrap();
    let evidence: Value = serde_json::from_str(&evidence).unwrap();

    let rules: Vec<_> = evidence["quality"].as_array().unwrap().iter().map(|f| f["rule"].as_str().unwrap().to_owned()).collect();
    assert!(rules.contains(&"file_growth".to_owned()) && rules.contains(&"generic_name".to_owned()), "{evidence}");
    let dup = evidence["quality"].as_array().unwrap().iter().find(|f| f["rule"] == "generic_name").unwrap();
    assert_eq!(dup["path"], "a.py");
    assert_eq!(dup["message"], "exported name shared already exists in b.py");
    assert_eq!(evidence["quality_notes"], json!([]));
    let checks: Vec<_> = result.missing.iter().map(|m| m.check.as_str()).collect();
    assert!(checks.contains(&"quality: file_growth") && checks.contains(&"quality: generic_name"), "{checks:?}");
    assert_eq!(result.verdict, teff_gate::GateVerdict::Yes, "findings are advice");
}
