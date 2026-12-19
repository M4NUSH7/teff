//! The memory eval tiers over a generated C2 store: channels, packet, abstention, answers, gates and the loss table (47-17).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;

use support::*;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::c2::{C2Store, generate_c2};
use teff_core::memory::c2_questions::{c2_questions, to_toml};
use teff_core::memory::eval::{Category, EvalSet, Phrasing, wilson};
use teff_core::memory::ledger::Writer;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory};
use teff_core::memory::eval_tiers::{
    AnsweredQuestion, EvalCtx, GATES, Rate, Stage, Tier, TierReport, run, run_against, score_t3,
};
use teff_core::memory::tiers::LostAt;
use teff_gate::ask::Asker;
use teff_gate::protocol::{Card, Kind, Question};
use teff_store::Db;

const SIZE: usize = 1000;
const BUDGET: u32 = 1500;
const SIEVE_Q: &str = "Does this record help answer the question";
const NONSENSE: &str = "quuxblarg zzyzx";

fn settings(budget: u32) -> Settings {
    let mut config = Config::default();
    config.context.memory_budget = budget;
    Settings { config, workflow: Workflow::default(), instructions: Instructions::default(), trust: TrustState::NotNeeded, warnings: Vec::new() }
}

struct Setup {
    _tmp: tempfile::TempDir,
    store: C2Store,
    set: EvalSet,
    ctx: EvalCtx,
}

/// The C2 store of seed 47, the set `build` makes written to a file, and the context over both under the label `scripted`.
fn setup(
    build: impl FnOnce(&C2Store) -> EvalSet,
    judge: impl FnOnce(&EvalSet) -> Option<Arc<Asker>>,
    budget: u32,
) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let mut store = generate_c2(&tmp.path().join("store"), 47, SIZE).unwrap_or_else(|e| panic!("generate_c2 failed: {e}"));
    store.db.flush().unwrap();
    let memories = MemoryStore::new(store.db.clone()).with_root(store.dir.clone());
    let decisions = store
        .db
        .read(|c| {
            let mut stmt = c.prepare("SELECT id, input, understanding, created_at FROM prompts")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    for (id, input, understanding, at) in decisions {
        let content = match understanding {
            Some(text) if !text.is_empty() => format!("{text} {input}"),
            _ => input,
        };
        let mut memory = NewMemory::new(&content, MemoryType::Fact).by(Writer::Tool);
        memory.id = Some(id);
        memory.created_at = Some(at);
        memories.insert(&memory).unwrap();
    }
    for event in &mut store.plan.events {
        for gold in &mut event.gold {
            if let Some(id) = gold.strip_prefix("dec:") {
                *gold = format!("mem:{id}");
            }
        }
    }
    store.db.flush().unwrap();
    let set = build(&store);
    let path = tmp.path().join("set.toml");
    std::fs::write(&path, to_toml(&set)).unwrap();
    let ctx = EvalCtx {
        db: store.db.clone(),
        root: store.dir.clone(),
        settings: Arc::new(settings(budget)),
        seed: 47,
        size: SIZE,
        set: Some(path),
        source: "scripted".into(),
        padded: false,
        asker: judge(&set),
    };
    Setup { _tmp: tmp, store, set, ctx }
}

/// `per` questions of each category, in category order.
fn pick(store: &C2Store, per: usize) -> EvalSet {
    let all = c2_questions(store, 800);
    let questions =
        Category::ALL.iter().flat_map(|c| all.questions.iter().filter(move |q| q.category == *c).take(per).cloned()).collect();
    EvalSet { questions }
}

fn gold_count(set: &EvalSet) -> u32 {
    set.questions.iter().filter(|q| q.category != Category::Abstention).count() as u32
}

/// An asker that routes every question as open and in scope, answers the sieve with `sieve(question text, card text)` and passes every passage.
fn decider(sieve: impl Fn(&str, &str) -> bool + Send + Sync + 'static) -> Arc<Asker> {
    Arc::new(Asker::scripted(Arc::new(move |_use, card: &Card, qs: &[Question]| {
        qs.iter()
            .map(|q| {
                if q.kind == Kind::Choice {
                    choice(4)
                } else if q.text.starts_with(SIEVE_Q) {
                    if sieve(&q.text, &card.text) { yes() } else { no() }
                } else {
                    yes()
                }
            })
            .collect()
    })))
}

/// Whether the card in `card` is one of `gold` (a card line starts with its id and ` | `).
fn is_gold(card: &str, gold: &[String]) -> bool {
    gold.iter().any(|g| card.contains(&format!("{g} | ")))
}

/// An asker that passes exactly the gold cards of the question it is asked.
fn gold_asker(set: &EvalSet) -> Arc<Asker> {
    let table: Vec<(String, Vec<String>)> = set.questions.iter().map(|q| (q.text.clone(), q.gold.clone())).collect();
    decider(move |asked, card| table.iter().any(|(text, gold)| asked.contains(text.as_str()) && is_gold(card, gold)))
}

fn none(_: &EvalSet) -> Option<Arc<Asker>> {
    None
}

fn row_line(db: &Db, id: &str) -> String {
    db.flush().unwrap();
    let id = id.to_string();
    db.read(move |c| Ok(c.query_row("SELECT line FROM recall_rows WHERE id = ?1", [&id], |r| r.get::<_, String>(0))?)).unwrap()
}

#[test]
fn t1_over_channels_scores_a_seeded_store() {
    let s = setup(|st| pick(st, 10), none, BUDGET);
    let report = run(&s.ctx, Tier::T1, None).unwrap_or_else(|e| panic!("run failed: {e}"));
    let gold = gold_count(&s.set);
    assert_eq!(report.tier, Tier::T1);
    assert_eq!(report.score, Rate { hits: gold, n: gold }, "every planted gold id is a candidate");
    assert!(report.lost.is_empty(), "{:?}", report.lost);
    let text = report.render();
    for category in Category::ALL.into_iter().filter(|c| *c != Category::Abstention) {
        let row = report.categories.iter().find(|c| c.category == category).unwrap_or_else(|| panic!("no row for {category:?}"));
        assert_eq!(row.rate, Rate { hits: 10, n: 10 }, "{category:?}");
        assert!(text.contains(category.as_str()), "the category table names {category:?}: {text}");
    }
    assert_eq!((report.size, report.seed, report.source.as_str()), (1000, 47, "scripted"));
    assert_eq!(report.store_id.len(), 16, "the store id of the earlier check");
    assert!(text.contains(&report.store_id), "{text}");
}

#[test]
fn second_phrased_gap_is_computed() {
    let s = setup(
        |st| {
            let mut set = pick(st, 10);
            for q in set.questions.iter_mut().filter(|q| q.phrased_by == Phrasing::Second) {
                q.text = NONSENSE.into();
            }
            set
        },
        none,
        BUDGET,
    );
    let report = run(&s.ctx, Tier::T1, None).unwrap_or_else(|e| panic!("run failed: {e}"));
    let (author, second) = (report.author, report.second);
    assert!(author.n > 0 && second.n > 0, "both phrasings are in the set");
    assert_eq!(author.n + second.n, report.score.n, "the phrasings split the scored questions");
    assert_eq!(author.hits, author.n, "author-phrased questions all hit");
    assert_eq!(second.hits, 0, "second-phrased questions all miss");
    let gap = 100.0 * (f64::from(author.hits) / f64::from(author.n) - f64::from(second.hits) / f64::from(second.n));
    assert!((gap - 100.0).abs() < 1e-9, "the gap is {gap} points");
    let text = report.render();
    assert!(text.contains("author") && text.contains("second"), "the report shows both phrasings: {text}");
    let gated = run(&s.ctx, Tier::T1, Some(Stage::S2)).unwrap_or_else(|e| panic!("run failed: {e}"));
    assert!(!gated.gates_passed(), "a gap of 100 points fails the S2 gate");
}

#[test]
fn t2_hits_when_the_gold_id_is_in_the_packet() {
    let s = setup(|st| pick(st, 3), |set| Some(gold_asker(set)), BUDGET);
    let report = run(&s.ctx, Tier::T2, None).unwrap_or_else(|e| panic!("run failed: {e}"));
    let gold = gold_count(&s.set);
    assert_eq!(report.tier, Tier::T2);
    assert_eq!(report.score, Rate { hits: gold, n: gold }, "abstention questions are not scored here: {}", report.render());
    assert!(report.lost.is_empty(), "{:?}", report.lost);
    assert_eq!(report.source, "scripted");
}

#[test]
fn every_miss_has_a_lost_at_stage() {
    // A tiny budget cuts the packet of the first question; the asker rejects the second's gold; the third's gold is not written.
    let s = setup(
        |st| {
            let all = c2_questions(st, 800);
            let mut wheres = all.questions.iter().filter(|q| q.category == Category::Where).cloned();
            let (cut, rejected) = (wheres.next().unwrap(), wheres.next().unwrap());
            let mut missing = all.questions.iter().find(|q| q.category == Category::When).cloned().unwrap();
            missing.gold = vec!["mem:c2m999999".into()];
            EvalSet { questions: vec![cut, rejected, missing] }
        },
        |set| {
            let first = set.questions[0].clone();
            Some(decider(move |asked, card| asked.contains(first.text.as_str()) && is_gold(card, &first.gold)))
        },
        1,
    );
    let report = run(&s.ctx, Tier::T2, None).unwrap_or_else(|e| panic!("run failed: {e}"));
    let lost_at = |id: &str| report.lost.iter().find(|l| l.question == id).map(|l| l.lost_at.clone());
    let ids: Vec<&str> = s.set.questions.iter().map(|q| q.id.as_str()).collect();
    assert_eq!(lost_at(ids[0]).as_deref(), Some(LostAt::PacketCut.as_str()), "{:?}", report.lost);
    assert_eq!(lost_at(ids[1]).as_deref(), Some(LostAt::Sieve.as_str()), "{:?}", report.lost);
    assert_eq!(lost_at(ids[2]).as_deref(), Some(LostAt::NotWritten.as_str()), "{:?}", report.lost);
    assert_eq!(report.lost.len(), 3, "one loss each");
    assert_eq!(report.score, Rate { hits: 0, n: 3 });
}

#[test]
fn loss_table_counts_by_stage_and_category() {
    let s = setup(
        |st| {
            let mut set = pick(st, 2);
            for category in [Category::Who, Category::Why, Category::Where, Category::Failed] {
                set.questions.iter_mut().find(|q| q.category == category).unwrap().text = NONSENSE.into();
            }
            set.questions.iter_mut().find(|q| q.category == Category::When).unwrap().gold = vec!["mem:c2m999999".into()];
            set
        },
        none,
        BUDGET,
    );
    let report = run(&s.ctx, Tier::T1, None).unwrap_or_else(|e| panic!("run failed: {e}"));
    let mut got: Vec<(String, Category, u32)> = report.loss_table.iter().map(|r| (r.lost_at.clone(), r.category, r.count)).collect();
    got.sort();
    let (candidate, written) = (LostAt::NotACandidate.as_str(), LostAt::NotWritten.as_str());
    let mut want: Vec<(String, Category, u32)> = [
        (candidate, Category::Who),
        (candidate, Category::Why),
        (candidate, Category::Where),
        (candidate, Category::Failed),
        (written, Category::When),
    ]
    .into_iter()
    .map(|(stage, category)| (stage.to_string(), category, 1))
    .collect();
    want.sort();
    assert_eq!(got, want, "the table is the misses by stage and category");
    assert_eq!(report.lost.len(), 5);
    assert_eq!(report.loss_table.iter().map(|r| r.count).sum::<u32>() as usize, report.lost.len(), "the table equals the misses");
    let text = report.render();
    assert!(text.contains(candidate) && text.contains(written), "the table names the stages: {text}");
    for loss in &report.lost {
        assert!(text.contains(&loss.question), "the first misses are listed: {text}");
    }
}

/// Three abstention questions and three questions with gold.
fn ta_set(store: &C2Store) -> EvalSet {
    let all = c2_questions(store, 800);
    let mut questions: Vec<_> = all.questions.iter().filter(|q| q.category == Category::Abstention).take(3).cloned().collect();
    questions.extend(all.questions.iter().filter(|q| q.category == Category::Where).take(3).cloned());
    EvalSet { questions }
}

#[test]
fn ta_counts_abstention_and_false_memory() {
    let passes_all = setup(ta_set, |_| Some(decider(|_, _| true)), BUDGET);
    let report = run(&passes_all.ctx, Tier::Ta, None).unwrap_or_else(|e| panic!("run failed: {e}"));
    assert_eq!(report.false_memory, Rate { hits: 3, n: 3 }, "every abstention question got records");
    assert_eq!(report.abstention, Rate { hits: 0, n: 3 });
    assert_eq!(report.false_abstention, Rate { hits: 0, n: 3 }, "no gold question was withheld");
    let passes_none = setup(ta_set, |_| Some(decider(|_, _| false)), BUDGET);
    let report = run(&passes_none.ctx, Tier::Ta, None).unwrap_or_else(|e| panic!("run failed: {e}"));
    assert_eq!(report.false_memory, Rate { hits: 0, n: 3 });
    assert_eq!(report.abstention, Rate { hits: 3, n: 3 }, "every abstention question got no record");
    assert_eq!(report.false_abstention, Rate { hits: 3, n: 3 }, "every gold question was withheld");
}

#[test]
fn t3_scores_correctness_and_citation() {
    let s = setup(|st| pick(st, 3), none, BUDGET);
    let wheres: Vec<_> = s.set.questions.iter().filter(|q| q.category == Category::Where).collect();
    let golds: Vec<String> = wheres.iter().map(|q| q.gold[0].clone()).collect();
    let answered = |at: usize, answer: String| AnsweredQuestion {
        question_id: wheres[at].id.clone(),
        answer,
        packet_ids: vec![golds[at].clone()],
    };
    let items = vec![
        answered(0, format!("{} [{}]", row_line(&s.store.db, &golds[0]), golds[0])),
        answered(1, row_line(&s.store.db, &golds[1])),
        answered(2, "I do not know".into()),
    ];
    let score = score_t3(&s.store.db, &s.set, &items).unwrap_or_else(|e| panic!("score_t3 failed: {e}"));
    let flags: Vec<(bool, bool)> = score.rows.iter().map(|r| (r.correct, r.cited)).collect();
    assert_eq!(flags, [(true, true), (true, false), (false, false)], "correct and cited, correct and uncited, wrong");
    assert_eq!(score.correct, Rate { hits: 2, n: 3 });
}

#[test]
fn gates_are_data_and_stage_filtered() {
    assert!(!GATES.is_empty(), "the gate table has rows");
    for stage in [Stage::S0, Stage::S1, Stage::S2, Stage::S3, Stage::S4] {
        assert!(GATES.iter().any(|g| g.stage == stage), "no gate for {stage:?}");
    }
    for (stage, tier) in [
        (Stage::S0, Tier::T0),
        (Stage::S1, Tier::T1),
        (Stage::S2, Tier::T1),
        (Stage::S3, Tier::T2),
        (Stage::S3, Tier::Ta),
        (Stage::S4, Tier::T3),
    ] {
        assert!(GATES.iter().any(|g| g.stage == stage && g.tier == tier), "no {tier:?} gate for {stage:?}");
    }
    assert!(GATES.iter().all(|g| !g.name.is_empty() && !g.metric.is_empty()), "every row is named");
    let mut names: Vec<&str> = GATES.iter().map(|g| g.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), GATES.len(), "the names are unique");
    let weak = |stage| TierReport { tier: Tier::T1, stage, score: Rate { hits: 500, n: 1000 }, ..TierReport::default() };
    assert!(!weak(Some(Stage::S1)).gates_passed(), "half is below the S1 gate");
    assert!(weak(Some(Stage::S3)).gates_passed(), "S3 has no T1 row to fail");
}

#[test]
fn wilson_gate_uses_the_existing_function() {
    assert!(wilson(990, 1000).0 >= 0.98, "990 of 1,000 has a lower bound of at least 98%");
    let t2 = |hits| TierReport { tier: Tier::T2, stage: Some(Stage::S3), score: Rate { hits, n: 1000 }, ..TierReport::default() };
    assert!(t2(990).gates_passed(), "990 of 1,000 passes");
    assert!(!t2(989).gates_passed(), "989 of 1,000 fails");
}

#[test]
fn a_different_store_id_is_refused() {
    let s = setup(|st| pick(st, 2), none, BUDGET);
    let first = run(&s.ctx, Tier::T1, None).unwrap_or_else(|e| panic!("run failed: {e}"));
    run_against(&s.ctx, Tier::T1, None, &first.store_id).unwrap_or_else(|e| panic!("the same store is accepted: {e}"));
    let err = run_against(&s.ctx, Tier::T1, None, "0123456789abcdef").unwrap_err();
    assert!(err.contains("store mismatch") && err.contains(&first.store_id), "{err}");
}

#[test]
fn report_json_round_trips() {
    let s = setup(|st| pick(st, 2), none, BUDGET);
    let report = run(&s.ctx, Tier::T1, Some(Stage::S1)).unwrap_or_else(|e| panic!("run failed: {e}"));
    let json = serde_json::to_string(&report).unwrap();
    let back: TierReport = serde_json::from_str(&json).unwrap();
    assert_eq!(back, report);
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["tier"], "t1");
    assert_eq!(value["store_id"], report.store_id.as_str());
}
