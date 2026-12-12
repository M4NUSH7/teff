//! 49-01c: teff-core reads and writes the renamed answer table, routing column, stored tier word and usage role column.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/workflow_kit.rs"]
mod workflow_kit;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use loop_common::{Env, finish, run_turn, started};
use regex::Regex;
use teff_core::gate::DecisionSink;
use teff_core::protocol::SessionId;
use teff_core::session::Approvals;
use teff_core::stats::{self, Query, Scope, Source, Window};
use teff_core::testing::ScriptedProvider;
use teff_core::trace::collect::{EntryKind, JudgeSummary, JudgeTier, JudgeUse, PhaseTokens, collect};
use teff_gate::ask::{AnswerSink, Use};
use teff_gate::judge::{AnswerMeta, Tier};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_store::Db;
use workflow_kit::{Ask, choice, configure, done, noul, open, plan_call, score, task, unsure};

/// The files this unit owns, as the unit's pointers list them with their real paths, plus `judge_cache.rs` which holds judge SQL too.
const OWNED: [&str; 21] = [
    "src/gate/store.rs",
    "src/gate/view/data.rs",
    "src/gate/view/judge.rs",
    "src/plan_gate/depth.rs",
    "src/trace/collect.rs",
    "src/workflow/difficulty.rs",
    "src/workflow/mod.rs",
    "src/workflow/pipeline.rs",
    "src/workflow/store.rs",
    "src/workflow/waves/turn.rs",
    "src/judge_cache.rs",
    "tests/fixtures/trace/support.rs",
    "tests/suite/gate_bridge.rs",
    "tests/suite/gate_view.rs",
    "tests/suite/judge_cascade_store.rs",
    "tests/suite/judge_privacy.rs",
    "tests/suite/judge_store.rs",
    "tests/suite/judge_view.rs",
    "tests/suite/trace_collect.rs",
    "tests/suite/workflow_pipeline.rs",
    "tests/suite/workflow_route.rs",
];

/// Statements that build a database at an old version, before the migration: the one place the old table name belongs.
const OLD_SCHEMA_FIXTURES: [(&str, &str); 2] = [
    ("tests/suite/judge_store.rs", "INSERT INTO laya_answers"),
    ("tests/suite/judge_cascade_store.rs", "INSERT INTO laya_answers"),
];

type JudgedRow = (String, String, Option<String>, String);

fn question() -> Question {
    Question { kind: Kind::Noul, text: "in scope?".into(), options: vec![] }
}

fn answer(checkpoint: &str) -> Answer {
    Answer { probabilities: vec![0.9], decoded: Decoded::Noul(true), checkpoint: checkpoint.into(), cached: false }
}

#[test]
fn answer_row_round_trips_under_new_names() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    let sink = DecisionSink::new(db.clone());
    let meta = AnswerMeta {
        tier: Tier::Remote,
        provider: Some("prov".into()),
        model: Some("remote-model".into()),
        context_sha: Some("abc".into()),
        latency_ms: Some(42),
        cascade: None,
    };
    sink.record(Use::Scope, &Card { text: "c-scripted".into() }, &question(), &answer("model-x"));
    sink.record(Use::Scope, &Card { text: "c-fallback".into() }, &question(), &answer("none"));
    sink.record_judged(Use::Scope, &Card { text: "c-remote".into() }, &question(), &answer("remote-model"), &meta);
    db.flush().unwrap();
    let rows: Vec<JudgedRow> = db
        .read(|c| {
            let mut s = c.prepare("SELECT card, judge, judge_model, checkpoint FROM judge_answers ORDER BY card")?;
            Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(
        rows,
        vec![
            ("c-fallback".into(), "fallback".into(), None, "none".into()),
            ("c-remote".into(), "remote".into(), Some("remote-model".into()), "remote-model".into()),
            ("c-scripted".into(), "scripted".into(), None, "model-x".into()),
        ]
    );
}

#[tokio::test]
async fn routing_row_uses_judge_difficulty() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let ask: Ask = Arc::new(move |use_, _, _| match use_ {
        Use::NeedsPlan => choice(2),
        Use::Difficulty => {
            counter.fetch_add(1, Ordering::SeqCst);
            score(4)
        }
        Use::Coverage | Use::Scope | Use::Requirement => noul(0.9, true),
        _ => unsure(),
    });
    let script = vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), done("task done")];
    let provider = ScriptedProvider::new(script);
    let o = open(&env.home(), &env.root, provider, ask, vec![], Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    assert!(asked.load(Ordering::SeqCst) > 0, "the judge was never asked for a difficulty");
    let db = env.db();
    let columns: Vec<String> = db
        .read(|c| {
            let mut s = c.prepare("SELECT name FROM pragma_table_info('routing_outcomes') WHERE name IN ('laya_difficulty', 'judge_difficulty')")?;
            Ok(s.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(columns, ["judge_difficulty"], "the routing column keeps the old name");
    let stored: Vec<f64> = db
        .read(|c| {
            let mut s = c.prepare("SELECT judge_difficulty FROM routing_outcomes")?;
            Ok(s.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert!((stored[0] - 1.0).abs() < 1e-3, "{stored:?}");
}

#[test]
fn trace_collect_reads_new_tables() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id,parent_id,role,model,mode,output_style,created_at,updated_at) VALUES ('root-session',NULL,'worker','m','manual','efficient',1000,1000)", [])?;
        tx.execute("INSERT INTO messages (id,session_id,turn,seq,role,content,created_at) VALUES ('m1','root-session',1,0,'user','Inspect sources',1000)", [])?;
        tx.execute("INSERT INTO usage_log (id,session_id,turn,provider,model_requested,role,input,output,cache_read,cache_write,reasoning,cost_usd,created_at) VALUES ('u1','root-session',1,'p','m','worker',100,20,30,5,7,0.25,1100)", [])?;
        tx.execute("INSERT INTO usage_log (id,session_id,turn,provider,model_requested,role,input,output,cache_read,cache_write,reasoning,cost_usd,created_at) VALUES ('u2','root-session',1,'p','m',NULL,50,10,10,0,2,0.125,1200)", [])?;
        tx.execute("INSERT INTO judge_answers (id,session_id,use_no,card_sha,card,question,kind,options,probabilities,decoded,checkpoint,cached,judge,judge_model,context_sha,latency_ms,created_at) VALUES ('j1','root-session',1,'hash','card','question','boolean','[]','[]','\"unknown\"','none',0,'scripted',NULL,NULL,9,1600)", [])?;
        tx.execute("INSERT INTO judge_answers (id,session_id,use_no,card_sha,card,question,kind,options,probabilities,decoded,checkpoint,cached,judge,judge_model,context_sha,latency_ms,created_at) VALUES ('j2','root-session',20,'hash','card','question','boolean','[]','[]','\"yes\"','none',0,'remote','r','1234567890123456',3,1601)", [])?;
        Ok(())
    })
    .unwrap();
    let t = collect(&db, &SessionId("root-session".into()), Path::new("/trace/project")).unwrap();
    assert!(t.notes.is_empty(), "a table was read under its old name: {:?}", t.notes);
    assert_eq!(
        t.summary.tokens,
        vec![
            PhaseTokens { phase: "unknown".into(), calls: 1, input: 50, output: 10, cache_read: 10, cache_write: 0, reasoning: 2, cost_usd: 0.125 },
            PhaseTokens { phase: "worker".into(), calls: 1, input: 100, output: 20, cache_read: 30, cache_write: 5, reasoning: 7, cost_usd: 0.25 },
        ]
    );
    assert_eq!(
        t.summary.judge,
        JudgeSummary {
            total: 2,
            unknown: 1,
            by_use: vec![
                JudgeUse { name: "Deviation".into(), total: 1, unknown: 0 },
                JudgeUse { name: "NeedsPlan".into(), total: 1, unknown: 1 },
            ],
            by_tier: vec![
                JudgeTier { tier: "remote".into(), total: 1, unknown: 0 },
                JudgeTier { tier: "scripted".into(), total: 1, unknown: 1 },
            ],
        }
    );
    assert!(t.timeline.iter().any(|e| e.kind == EntryKind::Prompt && e.text == "Inspect sources"));
    assert!(t.timeline.iter().any(|e| e.kind == EntryKind::Judge && e.text.contains("tier=scripted")));
}

fn settings() -> teff_core::config::Settings {
    use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

#[test]
fn stats_by_role_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'manual', 'efficient', 1, 1)", [])?;
        for (id, role, input, output, cost) in [
            ("u1", Some("orchestrator"), 100, 20, 0.25),
            ("u2", Some("orchestrator"), 200, 30, 0.5),
            ("u3", Some("worker"), 1000, 100, 1.0),
            ("u4", None, 50, 5, 0.01),
        ] {
            tx.execute(
                "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, role, input, output, cost_usd, created_at) VALUES (?1, 's1', 1, 'p', 'm', ?2, ?3, ?4, ?5, 10)",
                rusqlite::params![id, role, input, output, cost],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let src = [Source { project: "alpha".into(), db: Arc::new(db), settings: None }];
    let q = Query { scope: Scope::Project, window: Window::All, now: SystemTime::now() };
    let r = stats::report(&src, &q, &settings()).unwrap();
    let by_agent: Vec<_> = r.by_agent.iter().map(|a| (a.agent.as_str(), a.calls, a.input, a.output, a.cost_usd)).collect();
    assert_eq!(by_agent, [("orchestrator", 2, 300, 50, 0.75), ("worker", 1, 1000, 100, 1.0)]);
    assert_eq!(r.line("calls.model_calls").unwrap().value_text(), "4");
    assert_eq!(r.line("spend.total").unwrap().value_text(), "$1.76");
}

/// The string literals of Rust source as `(line, text)`; comments and char literals are skipped.
fn literals(src: &str) -> Vec<(usize, String)> {
    let c: Vec<char> = src.chars().collect();
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
    let (mut i, mut line, mut out) = (0, 1, Vec::new());
    while i < c.len() {
        match c[i] {
            '\n' => {
                line += 1;
                i += 1;
            }
            '/' if c.get(i + 1) == Some(&'/') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '/' if c.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < c.len() && (c[i], c[i + 1]) != ('*', '/') {
                    line += usize::from(c[i] == '\n');
                    i += 1;
                }
                i += 2;
            }
            'r' if (i == 0 || !ident(c[i - 1])) && matches!(c.get(i + 1), Some('"' | '#')) => {
                let mut j = i + 1;
                while c.get(j) == Some(&'#') {
                    j += 1;
                }
                if c.get(j) != Some(&'"') {
                    i += 1;
                    continue;
                }
                let close: Vec<char> = format!("\"{}", "#".repeat(j - i - 1)).chars().collect();
                let (start, mut body) = (line, String::new());
                j += 1;
                while j < c.len() && !c[j..].starts_with(&close) {
                    line += usize::from(c[j] == '\n');
                    body.push(c[j]);
                    j += 1;
                }
                out.push((start, body));
                i = j + close.len();
            }
            '"' => {
                let (start, mut body) = (line, String::new());
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && i + 1 < c.len() {
                        i += 1;
                    }
                    line += usize::from(c[i] == '\n');
                    body.push(c[i]);
                    i += 1;
                }
                out.push((start, body));
                i += 1;
            }
            '\'' if c.get(i + 1) == Some(&'\\') => {
                i += 3;
                while i < c.len() && c[i] != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '\'' if c.get(i + 2) == Some(&'\'') => i += 3,
            _ => i += 1,
        }
    }
    out
}

#[test]
fn owned_files_have_no_old_sql_names() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let old = Regex::new(r"(?i:laya)|agent_type|\b(?:FROM|INTO|UPDATE|JOIN|TABLE|EXISTS|ON|REFERENCES)\s+decisions\b|decisions_fts|recall_decisions").unwrap();
    let mut hits = Vec::new();
    for rel in OWNED {
        let text = std::fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
        for (line, lit) in literals(&text) {
            let exempt = OLD_SCHEMA_FIXTURES.iter().any(|(file, start)| *file == rel && lit.trim_start().starts_with(start));
            if old.is_match(&lit) && !exempt {
                hits.push(format!("{rel}:{line}: {}", lit.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(90).collect::<String>()));
            }
        }
    }
    assert!(hits.is_empty(), "{} old names in string literals, first:\n{}", hits.len(), hits[..hits.len().min(12)].join("\n"));
}
