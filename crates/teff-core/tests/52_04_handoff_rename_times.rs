//! A handoff and a compaction show their steps and can be stopped; a session has a name; every time is the user's own.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, FixedOffset, TimeZone, Utc};
use loop_common::{Env, finish, started};
use teff_core::engine::EngineBuilder;
use teff_core::jobs::{Jobs, NewJob};
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{Event, FrontEnd, JobOrigin, JobState, MenuRow, Op, Role, RowMark, SessionId};
use teff_core::session::{Approvals, SessionHandle, SessionOptions, open, prepare_in};
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, Step, engine_with, text_reply};
use teff_core::trouble;
use teff_core::when;
use teff_provider::fallback::ModelKey;
use teff_provider::{ProviderError, StreamEvent, Usage};
use teff_store::{TeffHome, rows};
use tokio::sync::mpsc;

fn pick(windows: &str, unix: &str) -> String {
    (if cfg!(windows) { windows } else { unix }).to_string()
}

fn session(env: &Env, script: ScriptedProvider) -> (FrontEnd, SessionHandle) {
    engine_with(&env.root, script, Approvals::Interactive, |_| {})
}

async fn slash(front: &mut FrontEnd, name: &str, args: &str) {
    front.ops.send(Op::SlashCommand { name: name.into(), args: args.into() }).await.unwrap();
}

/// Events up to and including the first one `stop` accepts; fails when none comes within `secs`.
async fn wait_for(front: &mut FrontEnd, secs: u64, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut out = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(secs), front.events.recv())
            .await
            .unwrap_or_else(|_| panic!("no wanted event within {secs} s; saw {out:?}"))
            .expect("the event channel closed");
        let done = stop(&event);
        out.push(event);
        if done {
            return out;
        }
    }
}

/// Everything that arrives until nothing has come for `millis`.
async fn quiet(front: &mut FrontEnd, millis: u64) -> Vec<Event> {
    let mut out = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(millis), front.events.recv()).await {
        out.push(event);
    }
    out
}

fn is_step(event: &Event, start: &str) -> bool {
    matches!(event, Event::Activity { phase, detail } if format!("{phase:?}") == "HandingOff" && detail.as_deref().is_some_and(|d| d.starts_with(start)))
}

fn is_phase(event: &Event, name: &str) -> bool {
    matches!(event, Event::Activity { phase, .. } if format!("{phase:?}") == name)
}

fn activities(events: &[Event]) -> Vec<(String, Option<String>)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Activity { phase, detail } => Some((format!("{phase:?}"), detail.clone())),
            _ => None,
        })
        .collect()
}

fn notes(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.clone()),
            Event::Error { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

/// The first answer to `/handoff`, whichever words it has.
fn is_result(event: &Event) -> bool {
    match event {
        Event::Text { text, .. } => {
            let lower = text.to_ascii_lowercase();
            lower.contains("handoff") || lower.contains("notes for the next session")
        }
        Event::Error { .. } => true,
        _ => false,
    }
}

/// The handoff files in a project state folder.
fn handoffs(state: &Path) -> Vec<PathBuf> {
    let Ok(files) = std::fs::read_dir(state.join("handoffs")) else { return Vec::new() };
    files.flatten().map(|f| f.path()).collect()
}

/// One answer, then a helper that never answers.
fn hang() -> ScriptedProvider {
    ScriptedProvider::steps(vec![Step::Respond(text_reply("Done.")), Step::Hang(Vec::new()), Step::Hang(Vec::new())])
}

/// A session with one answered message: `/handoff` writes nothing without one.
async fn one_answer(front: &mut FrontEnd) {
    loop_common::run_turn(front, "add tokens to the refresh path").await;
}

const WINDOW: u64 = 60_000;

/// A long answer whose usage puts the context well past the 5% a compaction needs.
fn long_reply() -> Vec<StreamEvent> {
    let mut events = text_reply(&"word ".repeat(2_000));
    for event in &mut events {
        if let StreamEvent::Usage(usage) = event {
            usage.input = 18_000;
        }
    }
    events
}

#[tokio::test]
async fn handoff_sends_three_steps() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("Done."), text_reply("Run the tests next."), text_reply("Run the tests next.")]);
    let (mut front, handle) = session(&env, script);
    started(&mut front).await;
    one_answer(&mut front).await;
    slash(&mut front, "handoff", "").await;
    let mut events = wait_for(&mut front, 20, is_result).await;
    events.extend(quiet(&mut front, 700).await);
    finish(front, handle).await;
    let all = activities(&events);
    let steps: Vec<Option<String>> = all.iter().filter(|(phase, _)| phase == "HandingOff").map(|(_, detail)| detail.clone()).collect();
    let want = ["1 of 3, reading this session", "2 of 3, writing the summary", "3 of 3, saving the file"];
    assert_eq!(steps, want.map(|s| Some(s.to_string())), "{events:?}");
    assert_eq!(all.last().map(|(phase, _)| phase.as_str()), Some("Idle"), "{all:?}");
}

#[tokio::test]
async fn handoff_can_be_stopped() {
    let env = Env::new();
    let (mut front, handle) = session(&env, hang());
    started(&mut front).await;
    one_answer(&mut front).await;
    slash(&mut front, "handoff", "").await;
    wait_for(&mut front, 5, |e| is_step(e, "2 of 3")).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    let mut events = wait_for(&mut front, 10, |e| notes(std::slice::from_ref(e)).iter().any(|n| n.starts_with("Handoff stopped"))).await;
    events.extend(quiet(&mut front, 700).await);
    finish(front, handle).await;
    let stopped: Vec<String> = notes(&events).into_iter().filter(|n| n.contains("Handoff stopped")).collect();
    assert_eq!(stopped, ["Handoff stopped: nothing was written; next: /handoff to try again"]);
    assert!(handoffs(env.paths().state()).is_empty(), "no file stays behind");
    assert_eq!(activities(&events).last().map(|(phase, _)| phase.as_str()), Some("Idle"));
}

#[tokio::test]
async fn the_loop_reads_while_it_runs() {
    let env = Env::new();
    let (mut front, handle) = session(&env, hang());
    started(&mut front).await;
    one_answer(&mut front).await;
    slash(&mut front, "handoff", "").await;
    wait_for(&mut front, 5, |e| is_step(e, "2 of 3")).await;
    slash(&mut front, "help", "keys").await;
    wait_for(&mut front, 5, |e| notes(std::slice::from_ref(e)).iter().any(|n| n.contains("ctrl+d"))).await;
    slash(&mut front, "handoff", "").await;
    wait_for(&mut front, 5, |e| notes(std::slice::from_ref(e)).iter().any(|n| n.to_ascii_lowercase().contains("running"))).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    wait_for(&mut front, 10, |e| is_phase(e, "Idle")).await;
    finish(front, handle).await;
}

#[tokio::test(start_paused = true)]
async fn slow_helper_still_writes_the_file() {
    let env = Env::new();
    let (mut front, handle) = session(&env, hang());
    started(&mut front).await;
    one_answer(&mut front).await;
    let begun = tokio::time::Instant::now();
    slash(&mut front, "handoff", "").await;
    let events = wait_for(&mut front, 600, is_result).await;
    let waited = begun.elapsed();
    let result = notes(&events).pop().expect("a result");
    finish(front, handle).await;
    assert!(waited >= Duration::from_secs(60) && waited < Duration::from_secs(100), "the helper gets 60 s: {waited:?}");
    assert_eq!(trouble::split(&result).what, "The notes for the next session are written", "{result}");
    let lower = result.to_ascii_lowercase();
    assert!(lower.contains("without") || lower.contains("paragraph"), "the result says the paragraph is missing: {result}");
    assert_eq!(handoffs(env.paths().state()).len(), 1);
}

#[tokio::test]
async fn a_file_that_cannot_be_written() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![text_reply("Done."), text_reply("Next."), text_reply("Next.")]));
    started(&mut front).await;
    one_answer(&mut front).await;
    let folder = env.db_path().parent().expect("the project folder").to_path_buf();
    let target = folder.join("handoffs");
    if target.is_dir() {
        std::fs::remove_dir_all(&target).unwrap();
    }
    std::fs::write(&target, "in the way").unwrap();
    slash(&mut front, "handoff", "").await;
    let events = wait_for(&mut front, 20, is_result).await;
    finish(front, handle).await;
    let message = match events.last() {
        Some(Event::Error { message }) => message.clone(),
        other => panic!("expected an error, got {other:?}"),
    };
    let parts = trouble::split(&message);
    assert_eq!(parts.what, "The handoff was not written", "{message}");
    assert!(parts.why.is_some_and(|w| !w.is_empty()), "{message}");
    assert_eq!(parts.next.as_deref(), Some("/handoff to try again"));
}

#[tokio::test]
async fn handoff_result_names_the_path_once() {
    let env = Env::new();
    let inside = env.root.join("teff-home");
    let prepared = prepare_in(TeffHome::at(&inside), &env.root).unwrap();
    let state = prepared.folder.clone();
    let script = ScriptedProvider::new(vec![text_reply("Done."), text_reply("Run the tests next."), text_reply("Run the tests next.")]);
    let options = SessionOptions {
        approvals: Approvals::Interactive,
        builder: Some(Box::new(move |b: &mut EngineBuilder| {
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.tools(Arc::new(EchoTools));
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    started(&mut front).await;
    one_answer(&mut front).await;
    slash(&mut front, "handoff", "").await;
    let mut events = wait_for(&mut front, 20, is_result).await;
    events.extend(quiet(&mut front, 700).await);
    finish(front, handle).await;
    let files = handoffs(&state);
    assert_eq!(files.len(), 1, "{events:?}");
    let name = files[0].file_name().unwrap().to_string_lossy().to_string();
    let said = notes(&events);
    assert_eq!(said.iter().filter(|n| n.contains(&name)).count(), 1, "the path is named once: {said:?}");
    let result = said.iter().find(|n| n.contains(&name)).unwrap();
    let parts = trouble::split(result);
    assert_eq!(parts.what, "The notes for the next session are written", "{result}");
    assert_eq!(parts.next.as_deref(), Some("/new, then ask teff to read this file"));
    let path = parts.why.expect("the path");
    assert!(!path.contains('\n') && !Path::new(&path).is_absolute() && !path.starts_with('~'), "relative to the project: {path}");
    assert!(env.root.join(&path).is_file(), "{path}");
}

/// A session with one long answered message, on a model with this window.
async fn long_session(env: &Env, window: u64) -> (FrontEnd, SessionHandle) {
    let script = ScriptedProvider::new(vec![long_reply()]);
    let models = script.clone();
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.models(Arc::new(StaticModels::new(Arc::new(models)).with_window(window)));
    });
    started(&mut front).await;
    loop_common::run_turn(&mut front, &"a first question ".repeat(1_000)).await;
    (front, handle)
}

async fn compaction(window: u64) -> Vec<Event> {
    let env = Env::new();
    let (mut front, handle) = long_session(&env, window).await;
    front.ops.send(Op::Compact).await.unwrap();
    let mut events = wait_for(&mut front, 10, |e| matches!(e, Event::Status { verb, .. } if verb == "compacted")).await;
    events.extend(quiet(&mut front, 500).await);
    finish(front, handle).await;
    events
}

#[tokio::test]
async fn compaction_has_a_start_and_an_end() {
    let known = compaction(WINDOW).await;
    let done = known.iter().position(|e| matches!(e, Event::Status { verb, .. } if verb == "compacted")).unwrap();
    let (start, end) = (known.iter().position(|e| is_phase(e, "Compacting")).expect("a start"), known.iter().rposition(|e| is_phase(e, "Idle")).expect("an end"));
    assert!(start < done && done < end, "{known:?}");

    let unknown = compaction(0).await;
    let target = unknown
        .iter()
        .find_map(|e| match e {
            Event::Status { verb, target, .. } if verb == "compacted" => Some(target.clone()),
            _ => None,
        })
        .unwrap();
    assert!(target.ends_with(" tokens") && target.contains(" -> ") && !target.contains('%'), "{target}");

    let env = Env::new();
    let (mut front, handle) = long_session(&env, WINDOW).await;
    front.ops.send(Op::Compact).await.unwrap();
    wait_for(&mut front, 5, |e| is_phase(e, "Compacting")).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    wait_for(&mut front, 10, |e| is_phase(e, "Idle")).await;
    finish(front, handle).await;
}

// ---------------------------------------------------------------------------------------
// The name of a session.

fn name_note(text: &'static str) -> impl Fn(&Event) -> bool {
    move |e| matches!(e, Event::StatusNote { key, text: got } if key == "session.name" && got == text)
}

fn stored_title(env: &Env, session: &SessionId) -> Option<String> {
    env.db().read(|c| rows::session(c, &session.0)).unwrap().and_then(|s| s.title)
}

#[tokio::test]
async fn rename_writes_and_tells() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(Vec::new()));
    let (id, _) = started(&mut front).await;
    slash(&mut front, "rename", "My first name").await;
    wait_for(&mut front, 5, name_note("My first name")).await;
    slash(&mut front, "name", "Other").await;
    wait_for(&mut front, 5, name_note("Other")).await;
    slash(&mut front, "title", "Third").await;
    wait_for(&mut front, 5, name_note("Third")).await;
    finish(front, handle).await;
    assert_eq!(stored_title(&env, &id).as_deref(), Some("Third"));
}

#[tokio::test]
async fn rename_cleans_the_name() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(Vec::new()));
    let (id, _) = started(&mut front).await;
    slash(&mut front, "rename", "  first\nsecond  ").await;
    wait_for(&mut front, 5, name_note("first second")).await;
    let long = "x".repeat(200);
    slash(&mut front, "rename", &long).await;
    wait_for(&mut front, 5, |e| matches!(e, Event::StatusNote { key, text } if key == "session.name" && *text == "x".repeat(60))).await;
    slash(&mut front, "rename", "").await;
    let menu = wait_for(&mut front, 5, |e| matches!(e, Event::Menu { .. })).await;
    let Some(Event::Menu { menu, rows, .. }) = menu.last().cloned() else { unreachable!() };
    let act = Op::MenuAction { menu, row: Some(rows[0].key.clone()), key: "enter".into(), input: Some(String::new()) };
    front.ops.send(act).await.unwrap();
    wait_for(&mut front, 5, name_note("")).await;
    finish(front, handle).await;
    assert!(stored_title(&env, &id).unwrap_or_default().is_empty());
}

async fn style_rows(front: &mut FrontEnd) -> Vec<MenuRow> {
    slash(front, "output-style", "").await;
    let events = wait_for(front, 5, |e| matches!(e, Event::Menu { .. })).await;
    let Some(Event::Menu { rows, .. }) = events.last() else { unreachable!() };
    rows.clone()
}

#[tokio::test]
async fn output_style_rows_have_a_mark_and_a_sentence() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(Vec::new()));
    started(&mut front).await;
    let before = style_rows(&mut front).await;
    slash(&mut front, "output-style-descriptive", "").await;
    let after = style_rows(&mut front).await;
    finish(front, handle).await;
    let row = |rows: &[MenuRow], key: &str| rows.iter().find(|r| r.key == key).cloned().expect("a row per style");
    let (efficient, descriptive) = (row(&before, "efficient"), row(&before, "descriptive"));
    assert!(efficient.hint.as_deref().is_some_and(|h| h.contains("findings")), "the sentence is the hint: {efficient:?}");
    assert!(descriptive.hint.as_deref().is_some_and(|h| h.contains("reasoning")), "{descriptive:?}");
    assert_eq!((efficient.mark, descriptive.mark), (RowMark::On, RowMark::None), "the style in use is marked");
    assert!(before.iter().all(|r| !r.cells.iter().any(|c| c.trim() == "*")), "no star cell: {before:?}");
    assert_eq!((row(&after, "efficient").mark, row(&after, "descriptive").mark), (RowMark::None, RowMark::On));
}

#[tokio::test]
async fn rename_menu_opens_its_editor() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(Vec::new()));
    started(&mut front).await;
    slash(&mut front, "rename", "Alpha").await;
    wait_for(&mut front, 5, name_note("Alpha")).await;
    slash(&mut front, "rename", "").await;
    let events = wait_for(&mut front, 5, |e| matches!(e, Event::Menu { .. })).await;
    finish(front, handle).await;
    let Some(Event::Menu { rows, .. }) = events.last() else { unreachable!() };
    assert_eq!(rows.len(), 1, "one row");
    assert!(rows[0].cells.iter().any(|c| c == "Name") && rows[0].cells.iter().any(|c| c == "Alpha"), "{:?}", rows[0].cells);
    let prompt = rows[0].prompt.as_ref().expect("the editor is open on the row");
    assert_eq!(prompt.initial, "Alpha");
}

#[tokio::test]
async fn names_show_in_lists() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![text_reply("Understood.")]));
    let (id, _) = started(&mut front).await;
    loop_common::run_turn(&mut front, "plan the parser rewrite").await;
    slash(&mut front, "rename", "Alpha").await;
    wait_for(&mut front, 5, name_note("Alpha")).await;
    finish(front, handle).await;

    let (mut front, handle) = session(&env, ScriptedProvider::new(Vec::new()));
    started(&mut front).await;
    slash(&mut front, "resume", "").await;
    let events = wait_for(&mut front, 5, |e| matches!(e, Event::Menu { menu, .. } if menu == "resume")).await;
    let Some(Event::Menu { rows, .. }) = events.last() else { unreachable!() };
    let row = rows.iter().find(|r| r.key == id.0).expect("the earlier session is listed");
    assert!(row.cells.iter().any(|c| c == "Alpha"), "the name, not the first message: {:?}", row.cells);

    let act = Op::MenuAction { menu: "resume".into(), row: Some(id.0.clone()), key: "enter".into(), input: None };
    front.ops.send(act).await.unwrap();
    wait_for(&mut front, 10, name_note("Alpha")).await;
    finish(front, handle).await;
}

// ---------------------------------------------------------------------------------------
// Times.

fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap().timestamp_millis()
}

#[test]
fn times_are_local() {
    let offset = FixedOffset::east_opt(2 * 3600).unwrap();
    let now = at(2026, 12, 17, 12, 30);
    assert_eq!(when::local(at(2026, 12, 17, 12, 32), now, offset), "today 14:32");
    assert_eq!(when::local(at(2026, 12, 16, 23, 30), now, offset), "today 01:30", "the zone moves the day");
    assert_eq!(when::local(at(2026, 12, 16, 10, 0), now, offset), "yesterday");
    assert_eq!(when::local(at(2026, 12, 12, 9, 0), now, offset), "12 Dec");
    assert_eq!(when::local(at(2025, 12, 12, 9, 0), now, offset), "12 Dec 2025");
    assert_eq!(when::clock(at(2026, 12, 17, 12, 32), offset), "14:32");
}

struct Limited {
    inner: StaticModels,
    until: Mutex<Option<SystemTime>>,
}

impl Models for Limited {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        let until = *self.until.lock().unwrap();
        match until {
            Some(until) if SystemTime::now() < until => Err(PickError::Exhausted { until }),
            _ => self.inner.pick(role),
        }
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }
}

#[tokio::test]
async fn pause_has_the_local_offset() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("Back again.")]);
    let models = Arc::new(Limited { inner: StaticModels::new(Arc::new(script.clone())), until: Mutex::new(None) });
    let shared = models.clone();
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.models(shared);
    });
    started(&mut front).await;
    let until = SystemTime::now() + Duration::from_millis(1500);
    *models.until.lock().unwrap() = Some(until);
    let events = loop_common::run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let sent = events
        .iter()
        .find_map(|e| match e {
            Event::Paused { until: Some(text), .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no pause with a time: {events:?}"));
    let ms = i64::try_from(until.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap();
    let parsed = DateTime::parse_from_rfc3339(&sent).unwrap_or_else(|e| panic!("{sent}: {e}"));
    assert!((parsed.timestamp_millis() - ms).abs() <= 1000, "{sent}");
    assert!(!sent.ends_with('Z'), "the offset of the user's clock, not Z: {sent}");
    assert_eq!(parsed.offset().local_minus_utc(), when::offset_at(ms).local_minus_utc(), "{sent}");
}

#[tokio::test]
async fn help_lists_the_screen_keys() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(Vec::new()));
    started(&mut front).await;
    slash(&mut front, "help", "keys").await;
    let events = quiet(&mut front, 700).await;
    finish(front, handle).await;
    let shown = format!("{events:?}");
    for key in ["Screen", "ctrl+p", "ctrl+t", "ctrl+f", "ctrl+y", "pageup pagedown", "ctrl+d"] {
        assert!(shown.contains(key), "`{key}` is listed: {shown}");
    }
}

#[tokio::test]
async fn an_ended_job_stays_ended() {
    let (tx, mut rx) = mpsc::channel(1);
    let jobs = Jobs::new(tx);
    jobs.events().try_send(Event::Resumed).unwrap();
    let job = jobs.start(NewJob { origin: JobOrigin::User, command: "make".into(), masked: false, background: false });
    let id = job.id();
    assert!(matches!(rx.try_recv(), Ok(Event::Resumed)));
    job.finish(JobState::Done { exit: 0 });
    let mut states = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
        if let Event::Job { job } = event
            && job.id == id
        {
            states.push(job.state);
        }
    }
    assert_eq!(states.last(), Some(&JobState::Done { exit: 0 }), "no late `running` after the end: {states:?}");
}

#[tokio::test]
async fn a_command_shows_when_it_starts() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(Vec::new()));
    started(&mut front).await;
    let command = pick("Start-Sleep -Seconds 4", "sleep 4");
    slash(&mut front, "shell", &command).await;
    let events = wait_for(&mut front, 30, |e| matches!(e, Event::Text { text, .. } if text.contains(&command))).await;
    finish(front, handle).await;
    let ended = events.iter().any(|e| matches!(e, Event::Job { job } if job.state != JobState::Running));
    assert!(!ended, "the command is on the screen before it ends: {events:?}");
    let listed = events.iter().any(|e| matches!(e, Event::Job { job } if job.command == command && job.origin == JobOrigin::User));
    assert!(listed, "{events:?}");
}
