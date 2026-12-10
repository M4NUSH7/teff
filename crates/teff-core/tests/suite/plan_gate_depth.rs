//! Deterministic depth, bounded local advice, shared decisions and evidence.

use crate::loop_common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use loop_common::*;
use teff_core::context::{TurnInfo, TurnPart};
use teff_core::facts::{Fact, FactKind, Facts, TurnSummary};
use teff_core::plan_gate::*;
use teff_core::protocol::{FrontEnd, Role, SessionId};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with};

// engines started in parallel contend for the database and break the render timing bound (bug 55)
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[test]
fn plan_gate_rule_worked_examples_and_context_signals() {
    let weights = teff_core::config::Difficulty::default();
    let cx = RuleCx {
        weights: &weights,
        steps_at: 0.12,
        importers: &|_| 0,
        prior_failure: &|_| false,
    };
    let root = Path::new("/project");
    for (prompt, expected, depth) in [
        (
            "change the hero button from white to #e5e5e5 in Hero.tsx",
            0.042,
            Depth::Line,
        ),
        ("fix the typo in README.md", 0.033, Depth::Line),
        (
            "add the serde crate and derive Serialize on Config",
            0.165,
            Depth::Steps,
        ),
        (
            "update src/auth/session.rs to rotate tokens",
            0.133,
            Depth::Steps,
        ),
    ] {
        let score = rule_score(prompt, &named_paths(prompt, root), &cx);
        assert!(
            (score.score - expected).abs() < 0.00051,
            "{prompt}: {}",
            score.score
        );
        assert_eq!(rule_depth(&score, cx.steps_at), depth);
    }
    let count = AtomicUsize::new(0);
    let importers = |path: &str| {
        assert_eq!(path, "a.rs");
        count.fetch_add(1, Ordering::SeqCst);
        40
    };
    let prior_failure = |path: &str| path == "a.rs";
    let cx = RuleCx {
        importers: &importers,
        prior_failure: &prior_failure,
        ..cx
    };
    let score = rule_score("change a.rs", &["a.rs".into()], &cx);
    assert_eq!(score.importers, 1.0);
    assert_eq!(score.prior_failure, 1.0);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(rule_depth(&score, score.score), Depth::Steps);
    assert_eq!(rule_depth(&score, score.score + 0.001), Depth::Line);
}

#[test]
fn plan_gate_named_paths_and_shared_card_are_bounded() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let absolute = root.join("src/lib.rs");
    if cfg!(windows) {
        assert_eq!(
            named_paths(&absolute.to_string_lossy().to_uppercase(), &root),
            ["SRC/LIB.RS"]
        );
    }
    let prompt = format!(
        "read `{}` and [src/lib.rs], 'Hero.tsx' (README.md). https://example.test/a.rs 1.2.3 123 #fff #e5e5e5 #12345678 src\\other.rs src/../a.rs",
        absolute.display()
    );
    assert_eq!(
        named_paths(&prompt, &root),
        [
            "src/lib.rs",
            "Hero.tsx",
            "README.md",
            "src/other.rs",
            "a.rs"
        ]
    );
    let many = (0..15)
        .map(|n| format!("src/file{n}.rs"))
        .collect::<Vec<_>>();
    assert_eq!(named_paths(&many.join(" "), &root).len(), 10);
    assert_eq!(needs_plan_card("hello", &[]), "prompt: hello");
    assert_eq!(needs_plan_card(&"界".repeat(1601), &[]), "prompt: …");
    assert_eq!(NEEDS_PLAN_QUESTION, "What does this request ask for?");
    assert_eq!(
        NEEDS_PLAN_OPTIONS,
        [
            "question: asks for information or an explanation, no file changes",
            "small edit: one small change to one or two files",
            "feature: adds new behaviour across several steps or files",
            "fix: corrects a bug or a failing check",
        ]
    );
    let card = needs_plan_card(&"word ".repeat(400), &many);
    assert!(card.starts_with("prompt: word "));
    let (prompt, files) = card.split_once("\nfiles: ").unwrap();
    assert!(prompt.ends_with('…'));
    assert!(prompt.chars().count() <= "prompt: ".len() + 1601);
    assert!(!prompt.ends_with("wor…"));
    assert_eq!(files.split(", ").count(), 10);
    for (need, label, depth) in [
        (Need::Question, "question", Depth::Line),
        (Need::SmallEdit, "small edit", Depth::Line),
        (Need::Feature, "feature", Depth::Steps),
        (Need::Fix, "fix", Depth::Steps),
    ] {
        assert_eq!(need.label(), label);
        assert_eq!(need.depth(), depth);
    }
}

struct Oracle {
    need: Option<Need>,
    delay: Duration,
    calls: AtomicUsize,
    warms: AtomicUsize,
}
impl DepthOracle for Oracle {
    fn classify(&self, card: &str) -> DepthAnswer {
        assert!(card.starts_with("prompt: "));
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        DepthAnswer {
            need: self.need,
            p: Some(0.8),
            checkpoint: "fixture".into(),
            cached: true,
        }
    }
    fn warm(&self) {
        self.warms.fetch_add(1, Ordering::SeqCst);
    }
}

struct GateSession {
    gate: Arc<PlanGate>,
    front: FrontEnd,
    handle: SessionHandle,
    facts: Arc<Facts>,
    db: Arc<teff_store::Db>,
}

fn open_gate(env: &Env, config: &str, oracle: Option<Arc<Oracle>>) -> GateSession {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), config).unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    let (front, handle) = engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        move |b| {
            let gate = b.get::<PlanGate>().unwrap();
            if let Some(oracle) = oracle {
                gate.set_depth_oracle(oracle);
            }
            send.send((gate, b.facts().unwrap().clone(), b.db().unwrap().clone()))
                .unwrap();
        },
    );
    let (gate, facts, db) = recv.recv_timeout(Duration::from_secs(15)).unwrap();
    GateSession {
        gate,
        front,
        handle,
        facts,
        db,
    }
}

fn info(session: &SessionId, turn: u32, prompt: &str) -> TurnInfo {
    TurnInfo {
        session: session.clone(),
        turn,
        role: Role::Orchestrator,
        prompt: prompt.into(),
        context_used: 0.0,
        write_set: false,
    }
}

#[tokio::test]
async fn plan_gate_oracle_timeout_unsure_and_zero_wait() {
    let _serial = SERIAL.lock().await;
    for (need, delay, wait, expected, source) in [
        (
            Some(Need::Feature),
            1000,
            50,
            Depth::Line,
            DepthSource::Rule,
        ),
        (None, 0, 250, Depth::Line, DepthSource::Rule),
        (Some(Need::Feature), 0, 250, Depth::Steps, DepthSource::Laya),
        (
            Some(Need::SmallEdit),
            0,
            250,
            Depth::Line,
            DepthSource::Laya,
        ),
        (Some(Need::Feature), 0, 0, Depth::Line, DepthSource::Rule),
    ] {
        let env = Env::new();
        let oracle = Arc::new(Oracle {
            need,
            delay: Duration::from_millis(delay),
            calls: AtomicUsize::new(0),
            warms: AtomicUsize::new(0),
        });
        let GateSession {
            gate,
            mut front,
            handle,
            facts,
            ..
        } = open_gate(
            &env,
            &format!("[plan]\njudge_wait_ms={wait}\n"),
            Some(oracle.clone()),
        );
        let (session, _) = started(&mut front).await;
        assert_eq!(oracle.warms.load(Ordering::SeqCst), 1);
        let t = info(&session, 1, "change a.rs");
        let started = Instant::now();
        let line = gate.render(&t).await.unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(wait + 600),
            "oracle blocked render"
        );
        let d = gate.decision(&session, 1).unwrap();
        assert_eq!((d.depth, d.source), (expected, source));
        assert_eq!(
            d.laya.as_ref().and_then(|a| a.need),
            if delay > wait || wait == 0 {
                None
            } else {
                need
            }
        );
        if expected == Depth::Steps {
            assert_eq!(
                line,
                "plan: before your first change in this turn (write, edit, a shell command that is not read-only, spawn), call plan with a one-line summary and 2 to 12 numbered steps."
            );
        }
        if wait == 0 {
            assert_eq!(oracle.calls.load(Ordering::SeqCst), 0);
        }
        gate.render(&t).await;
        let facts = facts.for_turn(&session, 1).unwrap();
        let decisions: Vec<_> = facts
            .iter()
            .filter_map(|f| {
                f.fact
                    .detail
                    .as_ref()
                    .filter(|v| v.get("plan_depth").is_some())
            })
            .collect();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].as_object().unwrap().len(), 6);
        assert!(decisions[0].get("waited_ms").unwrap().is_u64());
        let mut other = t.clone();
        other.role = Role::Worker;
        gate.render(&other).await;
        assert_eq!(gate.decision(&session, 1).unwrap().waited_ms, d.waited_ms);
        finish(front, handle).await;
    }
}

#[tokio::test]
async fn plan_gate_unknown_advice_leaves_the_rule_depth() {
    let _serial = SERIAL.lock().await;
    let env = Env::new();
    let oracle = Arc::new(Oracle {
        need: None,
        delay: Duration::ZERO,
        calls: AtomicUsize::new(0),
        warms: AtomicUsize::new(0),
    });
    let GateSession {
        gate,
        mut front,
        handle,
        ..
    } = open_gate(&env, "[plan]\njudge_wait_ms=250\n", Some(oracle.clone()));
    let (session, _) = started(&mut front).await;
    let line = gate
        .render(&info(&session, 1, "fix the typo in README.md"))
        .await
        .unwrap();
    let decision = gate.decision(&session, 1).unwrap();
    assert_eq!(rule_depth(&decision.rule, 0.12), Depth::Line);
    assert_eq!(
        (decision.depth, decision.source),
        (Depth::Line, DepthSource::Rule)
    );
    assert!(decision.laya.unwrap().need.is_none());
    assert!(line.contains("a one-line summary: what changes and where."));
    assert_eq!(oracle.calls.load(Ordering::SeqCst), 1);
    finish(front, handle).await;
}

#[tokio::test]
async fn plan_gate_rule_cannot_be_lowered_and_off_never_asks_oracle() {
    let _serial = SERIAL.lock().await;
    for off in [false, true] {
        let env = Env::new();
        let oracle = Arc::new(Oracle {
            need: Some(Need::Question),
            delay: Duration::ZERO,
            calls: AtomicUsize::new(0),
            warms: AtomicUsize::new(0),
        });
        let config = if off { "[plan]\njudge_wait_ms=0\n" } else { "[local]\n" };
        let GateSession {
            gate,
            mut front,
            handle,
            ..
        } = open_gate(&env, config, Some(oracle.clone()));
        let (session, _) = started(&mut front).await;
        gate.render(&info(
            &session,
            1,
            "add the serde crate and derive Serialize on Config",
        ))
        .await;
        let d = gate.decision(&session, 1).unwrap();
        // A confident request-type answer picks the depth either way (review fix 2, ADR 0024).
        let want = if off { (Depth::Steps, DepthSource::Rule) } else { (Depth::Line, DepthSource::Laya) };
        assert_eq!((d.depth, d.source), want);
        assert_eq!(oracle.calls.load(Ordering::SeqCst), usize::from(!off));
        assert!(gate.enforced(Role::Implementor) && gate.enforced(Role::Worker));
        assert!(!gate.enforced(Role::Reviewer) && !gate.enforced(Role::Utility));
        finish(front, handle).await;
    }
}

#[tokio::test]
async fn plan_gate_failure_history_is_read_from_existing_tables() {
    let _serial = SERIAL.lock().await;
    let env = Env::new();
    let GateSession {
        gate,
        mut front,
        handle,
        facts,
        db,
    } = open_gate(&env, "", None);
    let (session, _) = started(&mut front).await;
    let mut fact = Fact::new(FactKind::Tool);
    fact.paths = vec!["a.rs".into()];
    facts.record(&session, 1, fact);
    facts
        .put_summary(&TurnSummary {
            session: session.clone(),
            turn: 1,
            status: "FAILURE".into(),
            summary: "fixture failure".into(),
            sot_tags: vec![],
            model: None,
        })
        .unwrap();
    db.flush().unwrap();
    gate.render(&info(&session, 2, "change a.rs")).await;
    assert_eq!(gate.decision(&session, 2).unwrap().rule.prior_failure, 1.0);
    gate.render(&info(&session, 3, "change b.rs")).await;
    assert_eq!(gate.decision(&session, 3).unwrap().rule.prior_failure, 0.0);
    finish(front, handle).await;
}

#[tokio::test]
async fn plan_gate_concurrent_agents_share_one_decision_and_fact() {
    let _serial = SERIAL.lock().await;
    let env = Env::new();
    let oracle = Arc::new(Oracle {
        need: Some(Need::Feature),
        delay: Duration::from_millis(20),
        calls: AtomicUsize::new(0),
        warms: AtomicUsize::new(0),
    });
    let GateSession {
        gate,
        mut front,
        handle,
        facts,
        ..
    } = open_gate(&env, "", Some(oracle.clone()));
    let (session, _) = started(&mut front).await;
    let a = info(&session, 1, "change a.rs");
    let mut b = a.clone();
    b.role = Role::Worker;
    let (line_a, line_b) = tokio::join!(gate.render(&a), gate.render(&b));
    assert_eq!(line_a, line_b);
    assert_eq!(oracle.calls.load(Ordering::SeqCst), 1);
    let facts = facts.for_turn(&session, 1).unwrap();
    assert_eq!(
        facts
            .iter()
            .filter(|f| f
                .fact
                .detail
                .as_ref()
                .is_some_and(|d| d.get("plan_depth").is_some()))
            .count(),
        1
    );
    finish(front, handle).await;
}

#[test]
fn plan_gate_fix_round_risk_ignores_outside_and_empty_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let named = vec![
        "C:/Temp/notes.txt".into(),
        "/etc/passwd".into(),
        "../x.rs".into(),
        root.to_string_lossy().replace('\\', "/"),
        String::new(),
    ];
    let weights = teff_core::config::Difficulty::default();
    let cx = RuleCx {
        weights: &weights,
        steps_at: 0.12,
        importers: &|_| 0,
        prior_failure: &|_| false,
    };
    assert_eq!(rule_score("look at notes", &named, &cx).risk_path, 0.0);
    assert!(named_paths(&root.to_string_lossy(), root).is_empty());
}

#[tokio::test]
async fn plan_gate_fix_round_outside_path_render_does_not_panic() {
    let _serial = SERIAL.lock().await;
    let env = Env::new();
    let GateSession {
        gate,
        mut front,
        handle,
        ..
    } = open_gate(&env, "", None);
    let (session, _) = started(&mut front).await;
    let line = gate
        .render(&info(&session, 1, "look at C:/Temp/notes.txt"))
        .await;
    assert_eq!(
        line.as_deref(),
        Some(
            "plan: before your first change in this turn (write, edit, a shell command that is not read-only, spawn), call plan with a one-line summary: what changes and where."
        )
    );
    finish(front, handle).await;
}
