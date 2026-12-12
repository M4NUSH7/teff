//! Scribe write quality over generated sessions: capture, support and tag accuracy against the planted labels (47-19).

#[path = "suite/memory_support.rs"]
mod support;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use support::*;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::eval_scribe::{Label, ScribeCase, ScribeEvalReport, generate_cases, run, score};
use teff_core::memory::eval_tiers::EvalCtx;
use teff_core::memory::scribe::{ScribeSpan, SpanPrompt};
use teff_core::protocol::SessionId;

const ARGON: &str = "we decided to use argon2 for password hashing because bcrypt truncates long input";
const SQLITE: &str = "we chose sqlite journal mode wal since concurrent readers must not block writers";
const CACHE: &str = "we decided to cache invoices for one hour because exports are slow and we decided to retire the v1 endpoint because nobody calls it";

fn settings() -> Settings {
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

/// The eval context over an empty database and an empty scratch directory, and that directory.
fn ctx(seed: u64) -> (tempfile::TempDir, EvalCtx, PathBuf) {
    let (tmp, db) = open_db();
    let root = tmp.path().join("work");
    std::fs::create_dir_all(&root).unwrap();
    let ctx = EvalCtx {
        db,
        root: root.clone(),
        settings: Arc::new(settings()),
        seed,
        size: 1000,
        set: None,
        source: "generated".into(),
        padded: false,
        asker: None,
    };
    (tmp, ctx, root)
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn span(prompt: &str) -> ScribeSpan {
    ScribeSpan {
        session: SessionId::from("s1"),
        turns: vec![1],
        prompts: vec![SpanPrompt { decision_id: "d1".into(), turn: 1, text: prompt.into() }],
        facts: Vec::new(),
        diff: Vec::new(),
        paths: Vec::new(),
        last_decision: Some("d1".into()),
    }
}

fn label(keywords: &[&str], why: &[&str], tags: &[&str]) -> Label {
    Label { keywords: strings(keywords), why_keywords: strings(why), tags: strings(tags) }
}

/// A scribe reply of decision rows, each a content and a why.
fn reply(rows: &[(&str, &str)]) -> String {
    let rows: Vec<_> = rows.iter().map(|(c, w)| json!({"type": "decision", "content": c, "why": w, "supersedes": null})).collect();
    json!({ "rows": rows }).to_string()
}

fn argon(content_why: (&str, &str), tags: &[&str]) -> ScribeCase {
    ScribeCase {
        span: span(ARGON),
        reply: reply(&[content_why]),
        labels: vec![label(&["argon2", "password", "hashing"], &["bcrypt", "truncates", "long", "input"], tags)],
    }
}

fn complete_argon() -> ScribeCase {
    argon(("use argon2 for password hashing", "bcrypt truncates long input"), &[])
}

fn complete_sqlite() -> ScribeCase {
    ScribeCase {
        span: span(SQLITE),
        reply: reply(&[("set sqlite journal mode to wal", "concurrent readers must not block writers")]),
        labels: vec![label(&["sqlite", "journal", "mode", "wal"], &["concurrent", "readers", "block", "writers"], &[])],
    }
}

/// Two planted decisions of which the reply keeps only the first.
fn omitting_cache() -> ScribeCase {
    ScribeCase {
        span: span(CACHE),
        reply: reply(&[("cache invoices for one hour", "exports are slow")]),
        labels: vec![
            label(&["cache", "invoices", "hour"], &["exports", "slow"], &[]),
            label(&["retire", "endpoint", "calls"], &["nobody", "calls"], &[]),
        ],
    }
}

fn scored(cases: &[ScribeCase]) -> ScribeEvalReport {
    let (_tmp, ctx, _) = ctx(47);
    score(&ctx, cases).unwrap()
}

#[test]
fn cases_are_deterministic_and_labelled() {
    let cases = generate_cases(47, 20);
    assert_eq!(cases.len(), 20);
    assert_eq!(cases, generate_cases(47, 20), "the same seed gives the same cases");
    assert_ne!(cases, generate_cases(48, 20), "another seed gives other cases");
    for (n, case) in cases.iter().enumerate() {
        assert!((1..=4).contains(&case.labels.len()), "case {n} has {} labels", case.labels.len());
        assert!((3..=8).contains(&case.span.prompts.len()), "case {n} has {} prompts", case.span.prompts.len());
        assert!(!case.reply.is_empty());
        assert!(case.labels.iter().all(|l| !l.keywords.is_empty() && !l.why_keywords.is_empty()), "case {n}");
    }
}

#[test]
fn a_complete_reply_gives_full_capture_and_support() {
    let report = scored(&[complete_argon(), complete_sqlite()]);
    assert_eq!((report.cases, report.labels, report.captured, report.rows, report.supported, report.tag_ok), (2, 2, 2, 2, 2, 2));
    assert!((report.capture() - 1.0).abs() < 1e-9, "{report:?}");
    assert!((report.support() - 1.0).abs() < 1e-9, "{report:?}");
    assert!((report.tags() - 1.0).abs() < 1e-9, "{report:?}");
}

#[test]
fn an_omitted_decision_lowers_capture() {
    let report = scored(&[omitting_cache()]);
    assert_eq!((report.labels, report.captured, report.rows), (2, 1, 1), "the reply keeps one of two decisions");
    assert!((report.capture() - 0.5).abs() < 1e-9, "{report:?}");
    assert!((report.support() - 1.0).abs() < 1e-9, "the row it kept is supported: {report:?}");
}

#[test]
fn an_unsupported_why_lowers_support() {
    let report = scored(&[argon(("use argon2 for password hashing", "the vendor contract requires it"), &[])]);
    assert_eq!((report.rows, report.supported), (1, 0), "the why words are not in the span");
    assert!(report.support() < 1.0, "{report:?}");
    assert!((report.capture() - 1.0).abs() < 1e-9, "the decision itself is captured: {report:?}");
}

#[test]
fn tags_are_compared_with_the_label() {
    let report = scored(&[argon(("use argon2 for password hashing", "bcrypt truncates long input"), &["AUTH"])]);
    assert_eq!(report.rows, 1);
    assert_eq!(report.tag_ok, 0, "the stored row has no tags and the label has AUTH");
    assert!(report.tags() < 1.0, "{report:?}");
}

#[test]
fn fifty_sessions_meet_the_gate_for_the_generated_replies() {
    let (_tmp, ctx47, _) = ctx(47);
    let report = run(&ctx47).unwrap();
    assert_eq!(report.cases, 50);
    assert_eq!(report.labels - report.captured, 5, "five planted decisions are left out of their replies: {report:?}");
    assert!(report.capture() >= 0.95, "{report:?}");
    assert!(report.support() >= 0.98, "{report:?}");
    assert!(report.gates_passed(), "{report:?}");
}

#[test]
fn temp_stores_are_removed() {
    let (_tmp, ctx47, root) = ctx(47);
    score(&ctx47, &[complete_argon(), omitting_cache()]).unwrap();
    let left: Vec<_> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(left.is_empty(), "scratch stores under the root are removed after the run: {left:?}");
}

#[test]
fn render_lists_uncaptured_labels() {
    let report = scored(&[complete_argon(), omitting_cache()]);
    assert_eq!((report.labels, report.captured), (3, 2));
    let text = report.render();
    assert!(text.lines().any(|l| l.contains("case 2") && l.contains("retire")), "the uncaptured label is listed with its case number: {text}");
    assert!(!text.lines().any(|l| l.contains("case 1")), "the first case lost nothing: {text}");
}
