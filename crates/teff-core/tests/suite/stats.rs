//! `stats::report`, `calls` and `text` against seeded databases, every number computed by hand.
//!
//! Alpha (today, M = local midnight):
//!   u1 s1 orchestrator M+1h  in 100 out 20 cr 300 cw 50 rs 5  $0.25 (uncached $0.75) ttft 1000 call 5000
//!   u2 s1 orchestrator M+2h  in 200 out 30 cr 100 cw 0        $0.50 (uncached $0.60) ttft 3000 call 9000, 1 retry, miss expired
//!   u3 c1 worker       M+3h  in 1000 out 100                  $1.00 (uncached $1.00) ttft 500  call 2000, fell back, miss too_short
//!   u4 s1 orchestrator M+4h  failed (server), 2 retries, call 700
//!   u5 s1 utility      M+5h  in 50 out 5                      $0.01 (uncached $0.01) ttft 200  call 400, miss too_short
//! and u6 s2 implementor three days earlier ($2.00). c1 is a subagent session of s1.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::lifecycle::budget::{self, SpendScope};
use teff_core::protocol::SessionId;
use teff_core::stats::{self, CallFilter, Query, Scope, Source, Tone, Window};
use teff_store::Db;

const H: i64 = 3_600_000;
const DAY: i64 = 24 * H;

pub fn settings(limit: f64) -> Settings {
    let mut workflow = Workflow::default();
    workflow.budget.session_usd = limit;
    Settings {
        config: Config::default(),
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

/// Local midnight of today in Unix milliseconds, computed without the code under test.
fn midnight() -> i64 {
    chrono::Local::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .earliest()
        .unwrap()
        .timestamp_millis()
}

/// Noon today.
fn now(m: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis((m + 12 * H) as u64)
}

type Row = (&'static str, &'static str, i64, Option<&'static str>, [i64; 5], Option<f64>, Option<f64>, Option<i64>, Option<i64>, &'static str, Option<&'static str>, i64, bool, Option<&'static str>, &'static str);

fn insert_usage(tx: &rusqlite::Transaction, row: &Row) -> teff_store::Result<()> {
    let (id, session, at, agent, t, cost, unc, ttft, lat, outcome, err, retries, fallback, miss, model) = *row;
    tx.execute(
        "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, output, cache_read,
           cache_write, reasoning, cost_usd, cost_uncached_usd, ttft_ms, latency_ms, outcome, error_kind,
           retries, fallback, cache_miss, agent_type, created_at)
         VALUES (?1, ?2, 1, 'p', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
        rusqlite::params![id, session, model, t[0], t[1], t[2], t[3], t[4], cost, unc, ttft, lat, outcome, err, retries, fallback, miss, agent, at],
    )?;
    Ok(())
}

fn session(tx: &rusqlite::Transaction, id: &str, parent: Option<&str>, role: &str, at: i64) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO sessions (id, parent_id, role, mode, output_style, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'manual', 'efficient', ?4, ?4)",
        rusqlite::params![id, parent, role, at],
    )?;
    Ok(())
}

fn tool(tx: &rusqlite::Transaction, id: &str, sid: &str, status: &str, at: i64) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO tool_calls (id, session_id, turn, tool, input, status, created_at) VALUES (?1, ?2, 1, 'read', '{}', ?3, ?4)",
        rusqlite::params![id, sid, status, at],
    )?;
    Ok(())
}

struct FactRow<'a> {
    n: i64,
    sid: &'a str,
    kind: &'a str,
    compression: Option<&'a str>,
    before: Option<i64>,
    after: Option<i64>,
    detail: Option<&'a str>,
    at: i64,
}

fn fact(tx: &rusqlite::Transaction, row: FactRow) -> teff_store::Result<()> {
    let FactRow { n, sid, kind, compression, before, after, detail, at } = row;
    tx.execute(
        "INSERT INTO turn_facts (id, session_id, turn, seq, kind, compression, bytes_before, bytes_after, detail, created_at)
         VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![format!("f{n}"), sid, n, kind, compression, before, after, detail, at],
    )?;
    Ok(())
}

fn alpha(m: i64) -> (tempfile::TempDir, Source) {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("teff.db")).unwrap();
    db.write(move |tx| {
        session(tx, "s1", None, "orchestrator", m + H)?;
        session(tx, "c1", Some("s1"), "worker", m + 2 * H)?;
        session(tx, "s2", None, "orchestrator", m - 3 * DAY)?;
        let rows: [Row; 6] = [
            ("u1", "s1", m + H, Some("orchestrator"), [100, 20, 300, 50, 5], Some(0.25), Some(0.75), Some(1000), Some(5000), "ok", None, 0, false, None, "m1"),
            ("u2", "s1", m + 2 * H, Some("orchestrator"), [200, 30, 100, 0, 0], Some(0.5), Some(0.6), Some(3000), Some(9000), "ok", None, 1, false, Some("expired"), "m1"),
            ("u3", "c1", m + 3 * H, Some("worker"), [1000, 100, 0, 0, 0], Some(1.0), Some(1.0), Some(500), Some(2000), "ok", None, 0, true, Some("too_short"), "m2"),
            ("u4", "s1", m + 4 * H, Some("orchestrator"), [0, 0, 0, 0, 0], None, None, None, Some(700), "failed", Some("server"), 2, false, None, "m1"),
            ("u5", "s1", m + 5 * H, Some("utility"), [50, 5, 0, 0, 0], Some(0.01), Some(0.01), Some(200), Some(400), "ok", None, 0, false, Some("too_short"), "m1"),
            ("u6", "s2", m - 3 * DAY, Some("implementor"), [400, 40, 0, 0, 0], Some(2.0), Some(2.0), Some(800), Some(3000), "ok", None, 0, false, None, "m3"),
        ];
        for row in &rows {
            insert_usage(tx, row)?;
        }
        for (i, status) in ["ok", "ok", "failed", "denied"].iter().enumerate() {
            tool(tx, &format!("t{i}"), "s1", status, m + H)?;
        }
        tool(tx, "told", "s2", "failed", m - 3 * DAY)?;
        fact(tx, FactRow { n: 1, sid: "s1", kind: "tool", compression: Some("truncated"), before: Some(1000), after: Some(300), detail: None, at: m + H })?;
        fact(tx, FactRow { n: 2, sid: "s1", kind: "tool", compression: Some("pointer"), before: Some(500), after: Some(20), detail: None, at: m + H })?;
        fact(tx, FactRow { n: 3, sid: "s1", kind: "tool", compression: None, before: Some(200), after: Some(200), detail: None, at: m + H })?;
        fact(tx, FactRow { n: 4, sid: "s1", kind: "turn", compression: None, before: None, after: None, detail: Some(r#"{"narration_chars":30,"finding_chars":70,"duplicate_reads":1,"failed_edits":2}"#), at: m + H })?;
        Ok(())
    })
    .unwrap();
    (tmp, Source { project: "alpha".into(), db: Arc::new(db), settings: None })
}

fn beta(m: i64) -> (tempfile::TempDir, Source) {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("teff.db")).unwrap();
    db.write(move |tx| {
        session(tx, "b1", None, "orchestrator", m + 6 * H)?;
        insert_usage(tx, &("u7", "b1", m + 6 * H, Some("implementor"), [10, 1, 0, 0, 0], Some(0.5), Some(0.5), Some(900), Some(3000), "ok", None, 0, false, None, "m4"))?;
        Ok(())
    })
    .unwrap();
    (tmp, Source { project: "beta".into(), db: Arc::new(db), settings: None })
}

fn q(scope: Scope, window: Window, m: i64) -> Query {
    Query { scope, window, now: now(m) }
}

fn value(r: &stats::Report, key: &str) -> String {
    r.line(key).unwrap_or_else(|| panic!("no line {key}")).value_text()
}

fn tones(r: &stats::Report, key: &str) -> Vec<Tone> {
    r.line(key).unwrap().value.iter().map(|(_, t)| *t).collect()
}

#[test]
fn a_project_today_matches_the_hand_computed_numbers_line_by_line() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let r = stats::report(&[alpha], &q(Scope::Project, Window::Today, m), &settings(10.0)).unwrap();
    assert_eq!(r.title, "project alpha · today");
    let names: Vec<&str> = r.sections.iter().map(|s| s.name).collect();
    assert_eq!(names, ["spend", "cache", "calls", "speed", "tokens", "savings", "by agent"]);
    // spend: .25 + .5 + 1.0 + .01; five calls; one top-level session started today
    assert_eq!(value(&r, "spend.total"), "$1.76");
    assert_eq!(value(&r, "spend.sessions"), "1");
    assert_eq!(value(&r, "spend.budget_today"), "$1.76 of $10.00 (alpha)");
    assert_eq!(value(&r, "spend.per_call"), "$0.35");
    // cache: read 400 over 1350 + 400 + 50; saved .5 + .1 + 0 + 0 over the four priced calls
    assert_eq!(value(&r, "cache.hit_rate"), "22%");
    assert_eq!(value(&r, "cache.saved"), "$0.60 after write costs");
    assert_eq!(tones(&r, "cache.saved"), [Tone::Ok, Tone::Dim]);
    assert_eq!(value(&r, "cache.misses"), "too short 2 · expired 1");
    // calls: one of five failed (20%, past 2.5%); retries 1 + 2; one fallback; tools 4 today
    assert_eq!(value(&r, "calls.model_calls"), "5");
    assert_eq!(value(&r, "calls.failed"), "1 (20.0%)");
    assert_eq!(tones(&r, "calls.failed"), [Tone::Warn]);
    assert_eq!(value(&r, "calls.retried"), "3");
    assert_eq!(value(&r, "calls.fell_back"), "1");
    assert_eq!(value(&r, "calls.tool_calls"), "4 · 1 failed · 1 denied");
    // speed over ok calls, nearest rank: ttft [200 500 1000 3000], call [400 2000 5000 9000]
    assert_eq!(value(&r, "speed.first_token"), "0.5s median · 3.0s p95");
    assert_eq!(value(&r, "speed.whole_call"), "2.0s median · 9.0s p95");
    assert_eq!(value(&r, "tokens.in"), "1k");
    assert_eq!(value(&r, "tokens.out"), "155");
    assert_eq!(value(&r, "tokens.cached"), "400");
    assert_eq!(value(&r, "tokens.reasoning"), "5");
    // savings: 30 / (30 + 70); (1700 - 520) / 1700
    assert_eq!(value(&r, "savings.narration"), "30.0%");
    assert_eq!(value(&r, "savings.truncated"), "1 results · bytes 1000 → 300");
    assert_eq!(value(&r, "savings.pointer"), "1 results · bytes 500 → 20");
    assert_eq!(value(&r, "savings.session_saving"), "69.4% (1180 of 1700 tool-result bytes)");
    assert_eq!(value(&r, "savings.wasted"), "duplicate reads 1 · failed edits 2");
    // by agent: orchestrator read 400 of 300 + 400 + 50 and failed 1 of 3; utility's cache is off
    assert_eq!(value(&r, "by_agent.orchestrator"), "$0.75 · cache 53% · fails 33.3%");
    assert_eq!(tones(&r, "by_agent.orchestrator"), [Tone::Plain, Tone::Dim, Tone::Plain, Tone::Dim, Tone::Warn]);
    assert_eq!(value(&r, "by_agent.worker"), "$1.00 · cache 0% · fails 0.0%");
    assert_eq!(tones(&r, "by_agent.worker").last(), Some(&Tone::Plain));
    assert_eq!(value(&r, "by_agent.utility"), "$0.01 · cache off · fails 0.0%");
    assert!(r.line("by_agent.implementor").is_none(), "no implementor call today");
    assert_eq!(r.by_agent.iter().map(|a| a.agent.as_str()).collect::<Vec<_>>(), ["orchestrator", "worker", "utility"]);
    assert!(r.by_agent[2].cache_off && !r.by_agent[0].cache_off);
    // by model, most spend first
    assert_eq!(r.by_model.iter().map(|m| (m.model.as_str(), m.calls)).collect::<Vec<_>>(), [("m2", 1), ("m1", 4)]);
}

#[test]
fn every_line_has_the_filter_its_enter_opens() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let r = stats::report(&[alpha], &q(Scope::Project, Window::All, m), &settings(10.0)).unwrap();
    let filter = |key: &str| r.line(key).unwrap().filter.clone().unwrap();
    assert_eq!(filter("calls.failed"), CallFilter::Failed);
    assert_eq!(filter("calls.retried"), CallFilter::Retried);
    assert_eq!(filter("calls.fell_back"), CallFilter::FellBack);
    assert_eq!(filter("cache.misses"), CallFilter::Missed(None));
    assert_eq!(filter("speed.first_token"), CallFilter::SlowFirstToken);
    assert_eq!(filter("speed.whole_call"), CallFilter::SlowCall);
    assert_eq!(filter("by_agent.worker"), CallFilter::Agent("worker".into()));
    assert_eq!(filter("cache.hit_rate"), CallFilter::CacheRead);
    assert_eq!(filter("cache.saved"), CallFilter::CacheRead);
    assert_eq!(filter("spend.total"), CallFilter::All);
    assert_eq!(filter("calls.model_calls"), CallFilter::All);
    assert!(r.sections.iter().flat_map(|s| &s.lines).all(|l| l.filter.is_some()));
}

#[test]
fn windows_count_from_local_midnight_and_back_seven_and_thirty_days() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let src = [alpha];
    let calls = |w: Window| stats::report(&src, &q(Scope::Project, w, m), &settings(10.0)).unwrap();
    assert_eq!(value(&calls(Window::Today), "calls.model_calls"), "5");
    // noon today minus 7 days reaches back past M - 3 days
    assert_eq!(value(&calls(Window::Days7), "calls.model_calls"), "6");
    assert_eq!(value(&calls(Window::Days7), "spend.total"), "$3.76");
    assert_eq!(value(&calls(Window::Days30), "calls.model_calls"), "6");
    assert_eq!(value(&calls(Window::All), "calls.model_calls"), "6");
    assert_eq!(calls(Window::Days30).title, "project alpha · last 30 days");
    assert_eq!(calls(Window::All).title, "project alpha · all time");
    // the second top-level session is three days old
    assert_eq!(value(&calls(Window::Days7), "spend.sessions"), "2");
    assert_eq!(value(&calls(Window::Today), "spend.sessions"), "1");
}

#[test]
fn the_today_boundary_is_local_midnight_inclusive() {
    let m = midnight();
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("teff.db")).unwrap();
    db.write(move |tx| {
        session(tx, "s1", None, "orchestrator", m - H)?;
        insert_usage(tx, &("before", "s1", m - 1, Some("orchestrator"), [1, 1, 0, 0, 0], Some(0.1), None, None, Some(1), "ok", None, 0, false, None, "m"))?;
        insert_usage(tx, &("at", "s1", m, Some("orchestrator"), [1, 1, 0, 0, 0], Some(0.2), None, None, Some(1), "ok", None, 0, false, None, "m"))?;
        Ok(())
    })
    .unwrap();
    let src = [Source { project: "p".into(), db: Arc::new(db), settings: None }];
    let today = stats::report(&src, &q(Scope::Project, Window::Today, m), &settings(10.0)).unwrap();
    assert_eq!(value(&today, "calls.model_calls"), "1");
    assert_eq!(value(&today, "spend.total"), "$0.20");
    let week = stats::report(&src, &q(Scope::Project, Window::Days7, m), &settings(10.0)).unwrap();
    assert_eq!(value(&week, "calls.model_calls"), "2");
}

#[test]
fn a_session_scope_counts_its_subagent_sessions_and_ignores_the_window() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let src = [alpha];
    // the session's own window argument changes nothing
    for w in [Window::Today, Window::All] {
        let r = stats::report(&src, &q(Scope::Session(SessionId::from("s1")), w, m), &settings(10.0)).unwrap();
        let started = chrono::DateTime::<chrono::Local>::from(SystemTime::UNIX_EPOCH + Duration::from_millis((m + H) as u64));
        assert_eq!(r.title, format!("this session · since {}", started.format("%H:%M")));
        assert_eq!(value(&r, "calls.model_calls"), "5");
        assert_eq!(value(&r, "spend.total"), "$1.76");
        assert!(r.line("spend.sessions").is_none(), "no sessions line in session scope");
        assert_eq!(value(&r, "spend.budget_today"), "$1.76 of $10.00");
        assert_eq!(value(&r, "calls.tool_calls"), "4 · 1 failed · 1 denied");
    }
    // the old session has one call and its own tool failure
    let old = stats::report(&src, &q(Scope::Session(SessionId::from("s2")), Window::Today, m), &settings(10.0)).unwrap();
    assert_eq!(value(&old, "calls.model_calls"), "1");
    assert_eq!(value(&old, "spend.total"), "$2.00");
    assert_eq!(value(&old, "calls.tool_calls"), "1 · 1 failed · 0 denied");
}

#[test]
fn total_spend_matches_the_budget_guard_on_the_same_database() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let session = SessionId::from("s1");
    let state = budget::state(&alpha.db, &session, &settings(10.0)).unwrap();
    assert_eq!(state.spent_usd, budget::spent_usd(&alpha.db, SpendScope::Session(&session)).unwrap());
    let r = stats::report(&[alpha], &q(Scope::Session(session), Window::Today, m), &settings(10.0)).unwrap();
    assert_eq!(value(&r, "spend.total"), format!("${:.2}", state.spent_usd));
    assert_eq!(value(&r, "spend.budget_today"), format!("${:.2} of $10.00", state.spent_usd));
}

#[test]
fn a_subagent_session_total_covers_the_same_sessions_as_its_rows() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let r = stats::report(&[alpha], &q(Scope::Session(SessionId::from("c1")), Window::Today, m), &settings(10.0)).unwrap();
    assert_eq!(value(&r, "calls.model_calls"), "1");
    assert_eq!(value(&r, "spend.total"), "$1.00", "not the parent's $0.76 as well");
}

#[test]
fn all_projects_sum_the_sources_and_name_each_budget() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let (_b, beta) = beta(m);
    let r = stats::report(&[alpha, beta], &q(Scope::All, Window::Today, m), &settings(10.0)).unwrap();
    assert_eq!(r.title, "all projects · today");
    assert_eq!(value(&r, "spend.total"), "$2.26");
    assert_eq!(value(&r, "spend.sessions"), "2");
    assert_eq!(value(&r, "spend.budget_today"), "$1.76 of $10.00 (alpha), $0.50 of $10.00 (beta)");
    assert_eq!(value(&r, "calls.model_calls"), "6");
    assert_eq!(value(&r, "by_agent.implementor"), "$0.50 · cache 0% · fails 0.0%");
    // 22.6% of nothing is not shown: 6 calls, $2.26
    assert_eq!(value(&r, "spend.per_call"), "$0.38");
}

#[test]
fn all_scope_applies_each_projects_own_budget() {
    let m = midnight();
    let (_a, mut alpha) = alpha(m);
    let (_b, mut beta) = beta(m);
    alpha.settings = Some(Arc::new(settings(5.0)));
    beta.settings = Some(Arc::new(settings(0.0)));
    let r = stats::report(&[alpha, beta], &q(Scope::All, Window::Today, m), &settings(10.0)).unwrap();
    assert_eq!(value(&r, "spend.budget_today"), "$1.76 of $5.00 (alpha), no limit elsewhere");
}

#[test]
fn no_limit_anywhere_reads_no_limit() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let src = [alpha];
    let r = stats::report(&src, &q(Scope::Project, Window::Today, m), &settings(0.0)).unwrap();
    assert_eq!(value(&r, "spend.budget_today"), "no limit");
    let s = stats::report(&src, &q(Scope::Session(SessionId::from("s1")), Window::Today, m), &settings(0.0)).unwrap();
    assert_eq!(value(&s, "spend.budget_today"), "no limit");
}

#[test]
fn the_failed_line_is_plain_at_or_below_two_and_a_half_percent() {
    let m = midnight();
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("teff.db")).unwrap();
    db.write(move |tx| {
        session(tx, "s1", None, "orchestrator", m)?;
        // 1 failure in 40 calls: exactly 2.5%
        for i in 0..40 {
            let (outcome, err) = if i == 0 { ("failed", Some("server")) } else { ("ok", None) };
            insert_usage(tx, &(Box::leak(format!("u{i}").into_boxed_str()), "s1", m + i, Some("orchestrator"), [1, 1, 0, 0, 0], None, None, None, Some(1), outcome, err, 0, false, None, "m"))?;
        }
        Ok(())
    })
    .unwrap();
    let src = [Source { project: "p".into(), db: Arc::new(db), settings: None }];
    let r = stats::report(&src, &q(Scope::Project, Window::Today, m), &settings(10.0)).unwrap();
    assert_eq!(value(&r, "calls.failed"), "1 (2.5%)");
    assert_eq!(tones(&r, "calls.failed"), [Tone::Plain]);
    assert_eq!(tones(&r, "by_agent.orchestrator").last(), Some(&Tone::Plain));
}

#[test]
fn an_empty_database_shows_dashes_and_zeros() {
    let m = midnight();
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("teff.db")).unwrap();
    let src = [Source { project: "p".into(), db: Arc::new(db), settings: None }];
    let r = stats::report(&src, &q(Scope::Project, Window::All, m), &settings(10.0)).unwrap();
    assert_eq!(value(&r, "spend.total"), "$0.00");
    assert_eq!(value(&r, "spend.per_call"), "-");
    assert_eq!(value(&r, "spend.budget_today"), "-");
    assert_eq!(value(&r, "cache.hit_rate"), "-");
    assert_eq!(value(&r, "cache.saved"), "-");
    assert_eq!(value(&r, "cache.misses"), "none");
    assert_eq!(value(&r, "calls.model_calls"), "0");
    assert_eq!(value(&r, "calls.failed"), "-");
    assert_eq!(value(&r, "speed.first_token"), "-");
    assert_eq!(value(&r, "speed.whole_call"), "-");
    assert_eq!(value(&r, "tokens.in"), "0");
    assert_eq!(value(&r, "savings.session_saving"), "0.0% (0 of 0 tool-result bytes)");
    assert!(r.sections.iter().all(|s| s.name != "by agent"));
}

#[test]
fn text_prints_bare_titles_and_label_value_lines() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let r = stats::report(&[alpha], &q(Scope::Project, Window::Today, m), &settings(10.0)).unwrap();
    let lines = stats::text(&r);
    assert_eq!(&lines[..6], ["spend", "total  $1.76", "sessions  1", "budget today  $1.76 of $10.00 (alpha)", "per call  $0.35", "cache"]);
    assert!(lines.contains(&"misses  too short 2 · expired 1".to_string()));
    assert!(lines.contains(&"by agent".to_string()));
    assert!(lines.contains(&"utility  $0.01 · cache off · fails 0.0%".to_string()));
}

// ---- calls ----

#[test]
fn calls_per_filter_return_the_right_rows_in_order_and_at_most_the_limit() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let src = [alpha];
    let all_time = q(Scope::Project, Window::All, m);
    let at = |rows: Vec<stats::CallRow>| rows.iter().map(|r| (r.at_ms - m) / H).collect::<Vec<_>>();
    let get = |f: CallFilter, limit: usize| stats::calls(&src, &all_time, &f, limit).unwrap();

    // newest first
    assert_eq!(at(get(CallFilter::All, 100)), [5, 4, 3, 2, 1, -72]);
    assert_eq!(at(get(CallFilter::All, 2)), [5, 4]);
    assert_eq!(at(get(CallFilter::Failed, 100)), [4]);
    assert_eq!(get(CallFilter::Failed, 100)[0].error_kind.as_deref(), Some("server"));
    assert_eq!(at(get(CallFilter::Retried, 100)), [4, 2]);
    assert_eq!(at(get(CallFilter::FellBack, 100)), [3]);
    assert_eq!(at(get(CallFilter::Missed(None), 100)), [5, 3, 2]);
    assert_eq!(at(get(CallFilter::Missed(Some("too_short".into())), 100)), [5, 3]);
    assert_eq!(at(get(CallFilter::Missed(Some("expired".into())), 100)), [2]);
    assert_eq!(at(get(CallFilter::Agent("orchestrator".into()), 100)), [4, 2, 1]);
    assert_eq!(at(get(CallFilter::Agent("nobody".into()), 100)), Vec::<i64>::new());
    assert_eq!(at(get(CallFilter::CacheRead, 100)), [2, 1]);
    // slowest first: ttft 3000 (u2) 1000 (u1) 800 (u6) 500 (u3) 200 (u5); the failed call has none
    assert_eq!(at(get(CallFilter::SlowFirstToken, 100)), [2, 1, -72, 3, 5]);
    // call 9000 (u2) 5000 (u1) 3000 (u6) 2000 (u3) 400 (u5); failed calls are not listed
    assert_eq!(at(get(CallFilter::SlowCall, 100)), [2, 1, -72, 3, 5]);
    assert_eq!(at(get(CallFilter::SlowCall, 3)), [2, 1, -72]);
    // the window applies
    let today = q(Scope::Project, Window::Today, m);
    assert_eq!(stats::calls(&src, &today, &CallFilter::All, 100).unwrap().len(), 5);
}

#[test]
fn a_call_row_carries_every_column() {
    let m = midnight();
    let (_a, alpha) = alpha(m);
    let rows = stats::calls(&[alpha], &q(Scope::Project, Window::Today, m), &CallFilter::Agent("worker".into()), 10).unwrap();
    assert_eq!(rows.len(), 1);
    let c = &rows[0];
    assert_eq!((c.project.as_str(), c.session.as_str(), c.agent.as_deref()), ("alpha", "c1", Some("worker")));
    assert_eq!((c.provider.as_str(), c.model.as_str()), ("p", "m2"));
    assert_eq!((c.input, c.output, c.cache_read, c.cache_write, c.reasoning), (1000, 100, 0, 0, 0));
    assert_eq!((c.cost_usd, c.cost_uncached_usd, c.ttft_ms, c.latency_ms), (Some(1.0), Some(1.0), Some(500), Some(2000)));
    assert_eq!((c.outcome.as_str(), c.error_kind.clone(), c.retries, c.fallback), ("ok", None, 0, true));
    assert_eq!(c.cache_miss.as_deref(), Some("too_short"));
}

#[test]
fn the_report_reads_no_other_spend_than_the_ledger_functions() {
    let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/stats.rs")).unwrap();
    let sum = ["SUM(", "cost_usd", ")"].concat();
    assert!(!source.contains(&sum), "spend comes from lifecycle::budget");
    assert!(source.contains("budget::spent_usd") && source.contains("budget::state"));
}
