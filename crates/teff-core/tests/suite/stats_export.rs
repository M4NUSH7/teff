//! `stats::export` and `stats::json`: the two files, their names, the JSON shape and the CSV
//! (one header, RFC 4180 quoting) over a seeded database.

use crate::commands_common;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use commands_common::*;
use serde_json::Value;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::protocol::{ControlKind, Event, Op, SessionId, StatsTone, StatsView};
use teff_core::testing::{ScriptedProvider, engine_pair, text_reply};
use teff_core::stats::{self, CallFilter, Query, Scope, Source, Window};
use teff_store::Db;

const H: i64 = 3_600_000;

fn settings() -> Settings {
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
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

fn query(scope: Scope, window: Window, m: i64) -> Query {
    Query { scope, window, now: SystemTime::UNIX_EPOCH + Duration::from_millis((m + 12 * H) as u64) }
}

/// A model with a comma, a quote and a line break in its name, two agents, one failed call.
fn seeded(m: i64) -> (tempfile::TempDir, Vec<Source>) {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("teff.db")).unwrap();
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at)
             VALUES ('s123456', 'orchestrator', 'manual', 'efficient', ?1, ?1)",
            [m + H],
        )?;
        for (id, at, agent, model, cost, outcome, err) in [
            ("u1", m + H, "orchestrator", "plain", Some(0.25), "ok", None),
            ("u2", m + 2 * H, "implementor", "odd,\"name\"\nline", Some(0.5), "ok", None),
            ("u3", m + 3 * H, "orchestrator", "plain", None, "failed", Some("server")),
        ] {
            tx.execute(
                "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, output, cache_read,
                   cost_usd, cost_uncached_usd, ttft_ms, latency_ms, outcome, error_kind, role, created_at)
                 VALUES (?1, 's123456', 1, 'prov', ?2, 100, 10, 40, ?3, ?3, 500, 2000, ?4, ?5, ?6, ?7)",
                rusqlite::params![id, model, cost, outcome, err, agent, at],
            )?;
        }
        Ok(())
    })
    .unwrap();
    (tmp, vec![Source { project: "shop-api".into(), db: Arc::new(db), settings: None }])
}

/// RFC 4180: quoted fields hold commas, doubled quotes and line breaks; records end in CRLF.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut field) = (Vec::new(), Vec::new(), String::new());
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            (true, '"') => quoted = false,
            (true, c) => field.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') if chars.peek() == Some(&'\n') => {
                chars.next();
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (false, c) => field.push(c),
        }
    }
    assert!(!quoted, "an unterminated quote");
    rows
}

#[test]
fn export_writes_a_csv_and_a_json_named_for_scope_window_and_date() {
    let m = midnight();
    let (_tmp, src) = seeded(m);
    let out = tempfile::tempdir().unwrap();
    let dir = out.path().join("exports");
    let now_date = chrono::DateTime::<chrono::Local>::from(query(Scope::Project, Window::All, m).now).format("%Y-%m-%d").to_string();

    let [csv, json] = stats::export(&src, &query(Scope::Project, Window::Days7, m), &settings(), &dir).unwrap();
    assert_eq!(csv.file_name().unwrap().to_str().unwrap(), format!("stats-shop-api-7d-{now_date}.csv"));
    assert_eq!(json.file_name().unwrap().to_str().unwrap(), format!("stats-shop-api-7d-{now_date}.json"));
    assert!(csv.is_file() && json.is_file());

    let names = |scope, window| {
        let [csv, _] = stats::export(&src, &query(scope, window, m), &settings(), &dir).unwrap();
        csv.file_name().unwrap().to_str().unwrap().to_owned()
    };
    assert_eq!(names(Scope::All, Window::Today), format!("stats-all-today-{now_date}.csv"));
    assert_eq!(names(Scope::Project, Window::Days30), format!("stats-shop-api-30d-{now_date}.csv"));
    assert_eq!(names(Scope::Project, Window::All), format!("stats-shop-api-all-{now_date}.csv"));
    assert_eq!(names(Scope::Session(SessionId::from("s123456")), Window::All), format!("stats-session-s123-today-{now_date}.csv"));
}

#[test]
fn the_json_holds_sections_agents_models_and_every_call() {
    let m = midnight();
    let (_tmp, src) = seeded(m);
    let out = tempfile::tempdir().unwrap();
    let q = query(Scope::Project, Window::Today, m);
    let [_, json] = stats::export(&src, &q, &settings(), out.path()).unwrap();
    let v: Value = serde_json::from_str(&std::fs::read_to_string(json).unwrap()).unwrap();

    assert_eq!(v["scope"], "project");
    assert_eq!(v["window"], "today");
    assert!(v["generated_at"].as_str().unwrap().contains('T'));
    let names: Vec<&str> = v["sections"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(names, ["spend", "cache", "calls", "speed", "tokens", "savings", "by agent"]);
    assert_eq!(v["sections"]["spend"]["total"], "$0.75");
    assert_eq!(v["sections"]["calls"]["failed"], "1 (33.3%)");
    assert_eq!(v["sections"]["by agent"]["implementor"], "$0.50 · cache 29% · fails 0.0%");
    let agents: Vec<&str> = v["by_agent"].as_array().unwrap().iter().map(|a| a["agent"].as_str().unwrap()).collect();
    assert_eq!(agents, ["orchestrator", "implementor"]);
    assert_eq!(v["by_agent"][0]["failed"], 1);
    let models: Vec<&str> = v["by_model"].as_array().unwrap().iter().map(|a| a["model"].as_str().unwrap()).collect();
    assert_eq!(models, ["odd,\"name\"\nline", "plain"]);
    let calls = v["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 3, "every call of the scope and window");
    assert_eq!(calls[0]["outcome"], "failed");
    assert_eq!(calls[0]["error_kind"], "server");
    assert_eq!(calls[2]["cost_usd"], 0.25);
    assert_eq!(calls[2]["project"], "shop-api");
    for key in ["at_ms", "session", "agent", "provider", "model", "input", "output", "cache_read", "cache_write", "reasoning", "cost_usd", "cost_uncached_usd", "ttft_ms", "latency_ms", "outcome", "error_kind", "retries", "fallback", "cache_miss"] {
        assert!(calls[0].get(key).is_some(), "a call has {key}");
    }
    // the same value the headless command prints
    let all = stats::calls(&src, &q, &CallFilter::All, usize::MAX).unwrap();
    let report = stats::report(&src, &q, &settings()).unwrap();
    assert_eq!(stats::json(&report, &all)["calls"], v["calls"]);
    assert_eq!(stats::json(&report, &all)["sections"], v["sections"]);
}

#[test]
fn the_csv_has_one_header_and_quotes_as_rfc_4180() {
    let m = midnight();
    let (_tmp, src) = seeded(m);
    let out = tempfile::tempdir().unwrap();
    let [csv, _] = stats::export(&src, &query(Scope::Project, Window::Today, m), &settings(), out.path()).unwrap();
    let text = std::fs::read_to_string(csv).unwrap();
    assert!(text.contains("\"odd,\"\"name\"\"\nline\""), "{text}");
    assert!(text.ends_with("\r\n"));

    let rows = parse_csv(&text);
    let header = &rows[0];
    assert_eq!(&header[..4], ["record", "section", "name", "value"]);
    assert_eq!(header.len(), 24);
    assert_eq!(header.iter().filter(|h| *h == "record").count(), 1, "one header");
    assert!(rows.iter().all(|r| r.len() == header.len()), "every record has every column");
    let records = |name: &str| rows.iter().filter(|r| r[0] == name).collect::<Vec<_>>();

    let summary = records("summary");
    let total = summary.iter().find(|r| r[1] == "spend" && r[2] == "total").unwrap();
    assert_eq!(total[3], "$0.75");
    assert!(summary.iter().any(|r| r[1] == "by agent" && r[2] == "orchestrator"));

    let agents = records("agent");
    assert_eq!(agents.iter().map(|r| r[2].as_str()).collect::<Vec<_>>(), ["orchestrator", "implementor"]);
    let col = |name: &str| header.iter().position(|h| h == name).unwrap();
    assert_eq!(agents[0][col("input")], "200", "two orchestrator calls of 100");
    assert_eq!(agents[0][col("agent")], "orchestrator");

    let models = records("model");
    assert_eq!(models[0][2], "prov/odd,\"name\"\nline");
    assert_eq!(models[0][col("model")], "odd,\"name\"\nline");

    let calls = records("call");
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0][col("outcome")], "failed");
    assert_eq!(calls[0][col("error_kind")], "server");
    assert_eq!(calls[0][col("cost_usd")], "");
    assert_eq!(calls[1][col("model")], "odd,\"name\"\nline");
    assert_eq!(calls[2][col("cost_usd")], "0.25");
    assert_eq!(calls[2][col("fallback")], "0");
}

// ---- /stats through the engine ----

fn view(events: &[Event]) -> &StatsView {
    events
        .iter()
        .find_map(|e| match e {
            Event::StatsView { view } => Some(view),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no StatsView in {events:?}"))
}

fn text_of(v: &StatsView, key: &str) -> String {
    let line = v.lines.iter().find(|l| l.key == key).unwrap_or_else(|| panic!("no line {key}"));
    line.value.iter().map(|s| s.text.as_str()).collect()
}

async fn ask(front: &mut teff_core::protocol::FrontEnd, text: &str) {
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: text.into() }).await.unwrap();
    until(front, |e| matches!(e, Event::TurnEnded { .. })).await;
}

#[tokio::test]
async fn stats_walks_scope_window_calls_export_and_close() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("one"), text_reply("two")]);
    let (mut front, handle) = engine_pair(&env.root, script);
    start(&mut front).await;
    ask(&mut front, "first").await;
    ask(&mut front, "second").await;

    // the full screen: it opens on this session, today's window, with the sections in order
    front.ops.send(Op::Screens { on: true }).await.unwrap();
    let opened = command(&mut front, "stats", "").await;
    let v = view(&opened);
    assert_eq!(v.menu, "stats");
    assert!(v.title.starts_with("this session · since "), "{}", v.title);
    let sections: Vec<&str> = v.lines.iter().filter(|l| l.section).map(|l| l.label.as_str()).collect();
    assert_eq!(sections, ["context", "spend", "cache", "calls", "speed", "tokens", "savings", "by agent"]);
    assert_eq!(v.keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(), ["x"], "the scope is tabs and the window a slider");
    assert_eq!(text_of(v, "calls.model_calls"), "2");
    assert_eq!(text_of(v, "spend.budget_today"), "$0.00 of $5.00");
    assert!(v.footer.contains("x export") && v.footer.contains("enter on a line for its calls"), "{}", v.footer);
    assert!(!v.footer.contains("s scope") && !v.footer.contains("w window"), "{}", v.footer);
    assert!(v.lines.iter().all(|l| l.section || !l.label.is_empty()));

    // the scope is three tabs, each running its own command line
    let tabs = |v: &StatsView| v.tabs.iter().map(|t| (t.label.clone(), t.run.trim_start_matches('/').to_string())).collect::<Vec<_>>();
    let want: Vec<(String, String)> = [("Session", "context session"), ("Project", "context project"), ("Everything", "context everything")]
        .iter()
        .map(|(label, run)| ((*label).to_string(), (*run).to_string()))
        .collect();
    assert_eq!(tabs(v), want);
    assert_eq!(v.tab, 0);
    // the period is a slider whose save key is `period`; today is the first stop
    let period = v.period.as_ref().expect("the period slider");
    assert_eq!((period.kind, period.key.as_str(), period.current), (ControlKind::Slider, "period", Some(0)));
    assert!((3..=4).contains(&period.stops.len()), "{:?}", period.stops);
    let windows = ["today", "last 7 days", "last 30 days", "all time"];
    let stop = |i: usize| period.stops[i].value.clone();

    // the tabs open the scopes: the project, then every project, then this session again
    let project = command(&mut front, "stats", "project").await;
    let title = &view(&project).title;
    assert!(title.starts_with("project ") && title.ends_with(" · today"), "{title}");
    assert_eq!(view(&project).tab, 1);
    let all = command(&mut front, "stats", "everything").await;
    assert_eq!(view(&all).title, "all projects · today");
    assert_eq!(view(&all).tab, 2);
    let back = command(&mut front, "stats", "session").await;
    assert!(view(&back).title.starts_with("this session"), "{}", view(&back).title);
    assert_eq!(view(&back).tab, 0);
    // a period save moves the window of a project, through every stop
    command(&mut front, "stats", "project").await;
    let mut titles = Vec::new();
    for i in 0..period.stops.len() {
        let e = menu_action(&mut front, "stats", Some("calls.model_calls"), "period", Some(&stop(i))).await;
        let shown = view(&e);
        assert_eq!(shown.period.as_ref().and_then(|p| p.current), Some(i), "the slider follows the save");
        titles.push(shown.title.clone());
    }
    for (i, title) in titles.iter().enumerate() {
        assert!(title.starts_with("project ") && title.ends_with(windows[i]), "{titles:?}");
    }
    let session_again = command(&mut front, "stats", "session").await;
    assert!(view(&session_again).title.starts_with("this session"), "{}", view(&session_again).title);

    // Enter on model calls lists the two calls; Esc returns to the numbers on that line
    let calls = menu_action(&mut front, "stats", Some("calls.model_calls"), "enter", None).await;
    let Some(Event::Menu { columns, footer, .. }) = menu_event(&calls, "stats.calls") else { panic!("{calls:?}") };
    assert_eq!(*columns, ["time", "agent", "model", "in", "out", "cached", "cost", "first", "call", "outcome"]);
    assert_eq!(footer.as_deref(), Some("2 of 2 calls"));
    let rows = menu_rows(menu_event(&calls, "stats.calls").unwrap());
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].1[1].as_str(), rows[0].1[9].as_str()), ("orchestrator", "ok"));
    let returned = menu_action(&mut front, "stats.calls", None, "esc", None).await;
    assert_eq!(view(&returned).selected.as_deref(), Some("calls.model_calls"));
    assert_eq!(text_of(view(&returned), "calls.model_calls"), "2");

    // x: the export screen with two paths, files on disk
    let exported = menu_action(&mut front, "stats", Some("calls.model_calls"), "x", None).await;
    let screen = view(&exported);
    assert_eq!(screen.keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(), ["esc"]);
    assert!(screen.lines[0].value[0].text.starts_with("Export everything"));
    assert!(screen.lines[1].value[0].text.contains("each of the 2 calls"), "{:?}", screen.lines[1]);
    let paths: Vec<&str> = screen.lines.iter().filter(|l| l.key.starts_with("export.file")).map(|l| l.value[2].text.as_str()).collect();
    assert_eq!(paths.len(), 2);
    for (line, ext) in screen.lines.iter().filter(|l| l.key.starts_with("export.file")).zip(["csv", "json"]) {
        assert_eq!((line.value[0].text.as_str(), line.value[0].tone), ("✓", StatsTone::Ok));
        assert_eq!(line.value[2].tone, StatsTone::Path);
        assert!(line.value[2].text.ends_with(ext));
    }
    assert!(paths.iter().all(|p| p.contains("exports") && std::path::Path::new(p).is_file()), "{paths:?}");
    let json: Value = serde_json::from_str(&std::fs::read_to_string(paths[1]).unwrap()).unwrap();
    assert_eq!(json["calls"].as_array().unwrap().len(), 2);
    assert_eq!(screen.footer, "esc back · teff stats --json does the same without the TUI");
    // other keys do nothing on the export screen; Esc returns to the numbers
    let ignored = menu_action(&mut front, "stats", None, "period", Some(&stop(1))).await;
    assert!(ignored.iter().all(|e| !matches!(e, Event::StatsView { .. })), "{ignored:?}");
    let numbers = menu_action(&mut front, "stats", None, "esc", None).await;
    assert_eq!(text_of(view(&numbers), "calls.model_calls"), "2");
    // Esc on the numbers closes the view
    let closed = menu_action(&mut front, "stats", None, "esc", None).await;
    assert!(closed.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == "stats")), "{closed:?}");
    // and nothing owns the menu any more
    let late = menu_action(&mut front, "stats", None, "period", Some(&stop(1))).await;
    assert!(late.iter().all(|e| !matches!(e, Event::StatsView { .. })), "{late:?}");
    finish(front, handle).await;
}
