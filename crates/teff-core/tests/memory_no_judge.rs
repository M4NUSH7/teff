//! Memory retrieval and compile fallbacks with no model tier or unknown relevance answers.

#[path = "memory_support.rs"]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::recall::{Filters, Query, RecallIndex};
use teff_core::memory::{
    CompileReport, Compiler, Filter, LinkKind, Memory, MemoryStore, MemoryType, NewMemory,
    Retrieval, Trust,
};
use teff_gate::ask::Asker;
use teff_gate::judge::JudgeMode;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(10);

fn put(store: &MemoryStore, content: &str, kind: MemoryType) -> Memory {
    let mut new = NewMemory::new(content, kind);
    new.sources = vec!["old".into()];
    new.confidence = 0.5;
    store.insert(&new).unwrap()
}

fn off() -> (Arc<Asker>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let a = asker(move |_, _| {
        seen.fetch_add(1, Ordering::SeqCst);
        yes()
    });
    a.set_mode(JudgeMode::Off);
    (a, calls)
}

fn seeded() -> (tempfile::TempDir, Arc<MemoryStore>) {
    let (tmp, db) = open_db();
    let store = Arc::new(MemoryStore::new(db));
    for i in 0..24 {
        put(
            &store,
            &format!("quartz archive keeps records number {i}"),
            MemoryType::Fact,
        );
    }
    (tmp, store)
}

/// The lines the recall index ranks for `quartz`, as the section prints them.
fn expected(store: &MemoryStore, max: usize) -> String {
    let index = RecallIndex::new(store.db().clone(), RecallWeights::default());
    let filters = Filters { kind: Some("memory".into()), status: Some("fresh".into()), exclude_trust: Some(Trust::Imported), ..Filters::default() };
    let query = Query { words: vec!["quartz".into()], filters, limit: max, deep: false, content_only: true };
    let mut text = "memories (unfiltered):".to_string();
    for hit in index.query(&query).unwrap() {
        text.push_str(&format!("
- [{}] {}", hit.id.strip_prefix("mem:").unwrap(), hit.line));
    }
    text
}

async fn build(retrieval: &Retrieval) -> Option<String> {
    timeout(WAIT, retrieval.build("quartz"))
        .await
        .expect("retrieval timed out")
}

#[tokio::test]
async fn absent_and_off_tiers_inject_default_five_and_configured_bm25_limits() {
    let (_tmp, store) = seeded();
    let (disabled, calls) = off();
    for a in [None, Some(disabled)] {
        assert_eq!(
            build(&Retrieval::new(store.clone(), a.clone(), 5000))
                .await
                .unwrap(),
            expected(&store, 5)
        );
        for max in [0, 2, 20] {
            let retrieval = Retrieval::new(store.clone(), a.clone(), 5000).with_unfiltered_max(max);
            let got = build(&retrieval).await;
            if max == 0 {
                assert_eq!(got, None);
            } else {
                assert_eq!(got.unwrap(), expected(&store, max));
            }
        }
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "off skips relevance questions"
    );
}

#[tokio::test]
async fn all_unknown_relevance_answers_use_the_same_unfiltered_list() {
    let (_tmp, store) = seeded();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let a = asker(move |_, _| {
        seen.fetch_add(1, Ordering::SeqCst);
        unknown()
    });
    for max in [0, 5, 20] {
        let retrieval =
            Retrieval::new(store.clone(), Some(a.clone()), 5000).with_unfiltered_max(max);
        let got = build(&retrieval).await;
        assert_eq!(got, (max != 0).then(|| expected(&store, max)));
    }
    assert!(
        calls.load(Ordering::SeqCst) > 0,
        "the tier was asked before falling back"
    );
}

#[tokio::test]
async fn unfiltered_memories_fit_the_budget_including_the_header() {
    let (_tmp, store) = seeded();
    let first = expected(&store, 1);
    let budget = teff_core::tokens::count(&first);
    for a in [None, Some(asker(|_, _| unknown()))] {
        let got = build(&Retrieval::new(store.clone(), a.clone(), budget))
            .await
            .unwrap();
        assert_eq!(got, first);
        assert!(teff_core::tokens::count(&got) <= budget);
        for budget in [0, 1] {
            assert_eq!(
                build(&Retrieval::new(store.clone(), a.clone(), budget)).await,
                None
            );
        }
    }
}

#[tokio::test]
async fn definite_relevance_answers_keep_the_judged_path() {
    let (_tmp, store) = seeded();
    for a in [
        asker(|_, _| no()),
        asker(|card, _| {
            if card.contains("number 0") {
                unknown()
            } else {
                no()
            }
        }),
    ] {
        assert_eq!(
            build(&Retrieval::new(store.clone(), Some(a), 5000)).await,
            None
        );
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let a = asker(move |_, _| {
        seen.fetch_add(1, Ordering::SeqCst);
        yes()
    });
    let got = build(&Retrieval::new(store, Some(a), 5000).with_unfiltered_max(20))
        .await
        .unwrap();
    assert!(got.starts_with("memories:\n"));
    assert_eq!(got.lines().count(), 11, "judged candidate limit stays ten");
    assert_eq!(calls.load(Ordering::SeqCst), 10);
}

async fn compile(
    store: Arc<MemoryStore>,
    a: Option<Arc<Asker>>,
    folder: &std::path::Path,
    content: &str,
    kind: &str,
) -> CompileReport {
    session(store.db(), "s1", None, "orchestrator");
    decision(store.db(), "d1", "s1", 1, "quartz archive records", &[], 1);
    let reply =
        serde_json::json!([{"content": content, "type": kind, "confidence": 0.9}]).to_string();
    let (_, models) = models(&[&reply]);
    timeout(
        WAIT,
        Compiler::new(store, a, None).run(&models, None, "proj", folder),
    )
    .await
    .expect("compile timed out")
    .unwrap()
}

#[tokio::test]
async fn absent_and_off_tiers_merge_normalized_exact_duplicates_and_absorb_sources() {
    let (disabled, calls) = off();
    for a in [None, Some(disabled)] {
        let (tmp, db) = open_db();
        let store = Arc::new(MemoryStore::new(db));
        let old = put(
            &store,
            "QUARTZ   archive, keeps THE records!",
            MemoryType::Fact,
        );
        let report = compile(
            store.clone(),
            a,
            tmp.path(),
            "quartz archive keeps the records",
            "fact",
        )
        .await;
        assert_eq!(
            (report.created, report.merged, report.superseded),
            (0, 1, 0)
        );
        assert_eq!(
            (report.merged_judge, report.merged_exact, report.merged_near),
            (0, 1, 0)
        );
        assert_eq!(
            report.line(),
            "compiled 1 decisions, 0 failed turns: 0 new, 1 merged, 0 superseded (judge: 0, exact: 1, near: 0)"
        );
        let kept = store.get(&old.id).unwrap().unwrap();
        assert_eq!(kept.content, old.content);
        assert_eq!(kept.sources, ["old", "d1"]);
        assert!((kept.confidence - 0.9).abs() < 1e-6);
        assert_eq!(store.list(&Filter::default()).unwrap().len(), 1);
        assert_eq!(count(store.db(), "SELECT merged FROM compile_runs"), 1);
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "off skips compile questions"
    );
}

#[tokio::test]
async fn same_type_word_jaccard_at_point_eight_merges_as_near() {
    for content in [
        "quartz archive keeps records safely",
        "records keeps archive quartz",
    ] {
        let (tmp, db) = open_db();
        let store = Arc::new(MemoryStore::new(db));
        let old = put(&store, "quartz archive keeps records", MemoryType::Fact);
        let report = compile(store.clone(), None, tmp.path(), content, "fact").await;
        assert_eq!(
            (
                report.created,
                report.merged,
                report.merged_judge,
                report.merged_exact,
                report.merged_near
            ),
            (0, 1, 0, 0, 1)
        );
        assert!(report.line().ends_with("(judge: 0, exact: 0, near: 1)"));
        assert_eq!(store.get(&old.id).unwrap().unwrap().sources, ["old", "d1"]);
        assert_eq!(store.list(&Filter::default()).unwrap().len(), 1);
    }
}

#[tokio::test]
async fn below_threshold_or_different_types_stay_related_without_merging() {
    for (content, kind) in [
        ("quartz archive retains records safely", "fact"),
        ("quartz archive keeps records", "convention"),
        ("quartz archive keeps records safely", "convention"),
    ] {
        let (tmp, db) = open_db();
        let store = Arc::new(MemoryStore::new(db));
        let old = put(&store, "quartz archive keeps records", MemoryType::Fact);
        let report = compile(store.clone(), None, tmp.path(), content, kind).await;
        assert_eq!(
            (
                report.created,
                report.merged,
                report.merged_judge,
                report.merged_exact,
                report.merged_near
            ),
            (1, 0, 0, 0, 0)
        );
        assert_eq!(store.list(&Filter::default()).unwrap().len(), 2);
        let links = store.links(&old.id).unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].kind, LinkKind::Related);
    }
}

#[tokio::test]
async fn available_judge_controls_compile_and_preserves_the_legacy_report_line() {
    for (same, want_merged) in [(yes(), 1), (no(), 0), (unknown(), 0)] {
        let (tmp, db) = open_db();
        let store = Arc::new(MemoryStore::new(db));
        put(&store, "quartz archive keeps records", MemoryType::Fact);
        let a = asker(move |_, q| if q == 0 { same.clone() } else { no() });
        let report = compile(
            store,
            Some(a),
            tmp.path(),
            "quartz archive keeps records",
            "fact",
        )
        .await;
        assert_eq!(
            (
                report.merged,
                report.merged_judge,
                report.merged_exact,
                report.merged_near
            ),
            (want_merged, want_merged, 0, 0)
        );
        assert_eq!(
            report.line(),
            format!(
                "compiled 1 decisions, 0 failed turns: {} new, {want_merged} merged, 0 superseded",
                1 - want_merged
            )
        );
    }
}
