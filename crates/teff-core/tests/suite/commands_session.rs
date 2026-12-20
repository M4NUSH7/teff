//! Each command of the table, driven through the engine with the scripted provider: the
//! lines it prints or the state it leaves behind.

use crate::commands_common;

use std::path::PathBuf;
use std::sync::Arc;

use commands_common::*;
use futures_util::future::BoxFuture;
use serde_json::json;
use teff_core::commands::{Handoff, HandoffSlot, stored_style};
use teff_core::engine::CommandCx;
use teff_core::protocol::{ApprovalDecision, Event, FrontEnd, Op, OutputStyle, PermissionMode, TextKind};
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::testing::{
    ScriptedProvider, StaticModels, engine_with, text_reply, tool_reply,
};
use teff_provider::StreamEvent;

fn mode_changes(events: &[Event]) -> Vec<PermissionMode> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::ModeChanged { mode } => Some(*mode),
            _ => None,
        })
        .collect()
}

fn one_turn() -> ScriptedProvider {
    ScriptedProvider::new(vec![
        tool_reply("", &[("a", "echo", json!({"text": "src/lib.rs"}))]),
        text_reply("All done."),
    ])
}

// ---- /mode ----

#[tokio::test]
async fn mode_shows_the_row_and_sets_the_mode() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    let shown = findings(&command(&mut front, "mode", "").await);
    assert!(shown[0].starts_with("mode  manual  asks before anything"), "{shown:?}");

    let set = command(&mut front, "mode", "auto").await;
    assert!(errors(&set).is_empty(), "{set:?}");
    assert_eq!(mode_changes(&set), vec![PermissionMode::Auto], "{set:?}");
    let same = command(&mut front, "mode", "auto").await;
    assert!(mode_changes(&same).is_empty(), "no change, no event: {same:?}");
    let shown = findings(&command(&mut front, "mode", "").await);
    assert!(shown[0].starts_with("mode  auto  runs edits and routine commands"), "{shown:?}");

    let bad = errors(&command(&mut front, "mode", "reckless").await);
    assert_eq!(bad, ["/mode does not take \"reckless\". It takes: manual, auto, yolo."], "{bad:?}");

    // yolo is confirmed first; a denied question changes nothing
    let yolo = command(&mut front, "mode", "yolo").await;
    let ask = yolo.iter().find_map(|e| match e {
        Event::ApprovalRequested { request, action, .. } => Some((request.clone(), action.clone())),
        _ => None,
    });
    let (request, action) = ask.expect("the switch asks first");
    assert_eq!(action, "switch to yolo mode");
    assert!(mode_changes(&yolo).is_empty(), "{yolo:?}");
    front
        .ops
        .send(Op::Approval { request, decision: ApprovalDecision::Deny })
        .await
        .unwrap();
    let denied = fence(&mut front).await;
    assert!(mode_changes(&denied).is_empty(), "{denied:?}");
    finish(front, handle).await;
}

// ---- /output-style ----

#[tokio::test]
async fn output_style_commands_switch_and_store_the_style_per_project() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    let said = findings(&command(&mut front, "output-style-descriptive", "").await);
    assert_eq!(said, ["output style  descriptive"]);
    let library = env.library();
    let project = env.project();
    assert_eq!(stored_style(&library, &project.id), Some(OutputStyle::Descriptive));

    let said = findings(&command(&mut front, "output-style-efficient", "").await);
    assert_eq!(said, ["output style  efficient"]);
    assert_eq!(stored_style(&library, &project.id), Some(OutputStyle::Efficient));
    finish(front, handle).await;
}

#[tokio::test]
async fn the_output_style_menu_lists_both_styles_and_enter_chooses() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    let opened = command(&mut front, "output-style", "").await;
    let menu = menu_event(&opened, "output-style").expect("a menu");
    let rows = menu_rows(menu);
    assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["efficient", "descriptive"]);
    let Event::Menu { rows: listed, .. } = menu else { panic!("a menu") };
    assert_eq!(listed[0].mark, teff_core::protocol::RowMark::On, "the current style is marked");

    let chosen = menu_action(&mut front, "output-style", Some("descriptive"), "enter", None).await;
    assert!(chosen.iter().any(|e| matches!(e, Event::MenuClosed { .. })));
    assert_eq!(
        stored_style(&env.library(), &env.project().id),
        Some(OutputStyle::Descriptive)
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn the_stored_style_is_the_one_the_next_start_uses() {
    let env = Env::new();
    {
        let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
        start(&mut front).await;
        command(&mut front, "output-style-descriptive", "").await;
        finish(front, handle).await;
    }
    // what `launch.rs` does: the stored style, else the configured one, as `SessionOptions::style`
    let prepared = prepare_in(env.teff_home(), &env.root).unwrap();
    let style = stored_style(&prepared.library, &prepared.project.id).expect("stored");
    let options = SessionOptions {
        style: Some(style),
        builder: Some(Box::new(|b| {
            b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    let (_, events) = start(&mut front).await;
    assert!(events.iter().any(|e| matches!(
        e,
        Event::SessionStarted { output_style: OutputStyle::Descriptive, .. }
    )));
    finish(front, handle).await;
}

#[test]
fn settings_round_trip() {
    let env = Env::new();
    let library = env.library();
    let old = env.project();
    library.touch(&old).unwrap();
    library.set_setting(&old.id, "output_style", "descriptive").unwrap();
    assert_eq!(library.setting(&old.id, "output_style").unwrap().as_deref(), Some("descriptive"));
    library.set_setting(&old.id, "output_style", "efficient").unwrap();
    assert_eq!(library.setting(&old.id, "output_style").unwrap().as_deref(), Some("efficient"));
    assert_eq!(library.setting(&old.id, "nothing").unwrap(), None);
}

// ---- /stats ----

#[tokio::test]
async fn stats_opens_the_session_view_and_the_project_word_opens_the_project() {
    let env = Env::new();
    let (mut front, handle) = session(&env, one_turn());
    start(&mut front).await;
    turn(&mut front, "go").await;

    let opened = command(&mut front, "stats", "").await;
    let view = |events: &[Event]| match events.iter().find(|e| matches!(e, Event::StatsView { .. })) {
        Some(Event::StatsView { view }) => view.clone(),
        _ => panic!("no StatsView: {events:?}"),
    };
    let text = |v: &teff_core::protocol::StatsView, key: &str| -> String {
        v.lines.iter().find(|l| l.key == key).unwrap_or_else(|| panic!("no {key}")).value.iter().map(|s| s.text.as_str()).collect()
    };
    let this = view(&opened);
    assert!(this.title.starts_with("this session"), "{}", this.title);
    // two model calls of the scripted usage: in 100, out 10, cache read 50, write 5, reasoning 2
    assert_eq!(text(&this, "tokens.in"), "200");
    assert_eq!(text(&this, "tokens.out"), "20");
    assert_eq!(text(&this, "tokens.cached"), "100");
    assert_eq!(text(&this, "tokens.reasoning"), "4");
    // 100 / (200 + 100 + 10)
    assert_eq!(text(&this, "cache.hit_rate"), "32%");
    assert_eq!(text(&this, "calls.model_calls"), "2");
    assert_eq!(text(&this, "calls.tool_calls"), "1 · 0 failed · 0 denied");
    assert!(this.lines.iter().any(|l| l.key == "savings.narration"));
    assert!(this.lines.iter().any(|l| l.key == "savings.session_saving"));
    assert!(this.lines.iter().all(|l| l.key != "spend.sessions"), "no sessions line in session scope");

    let project = view(&command(&mut front, "stats", "project").await);
    assert!(project.title.starts_with("project "), "{}", project.title);
    assert_eq!(text(&project, "spend.sessions"), "1");
    assert_eq!(text(&project, "calls.model_calls"), "2");
    finish(front, handle).await;
}

// ---- /compact, /handoff ----

const WRITTEN: &str = "The notes for the next session are written: ";
const NEXT_STEP: &str = "; next: /new, then ask teff to read this file";

/// The finding `/handoff` ends with: among the events of the command, else the next one to come.
async fn handoff_result(front: &mut FrontEnd, events: Vec<Event>) -> Vec<String> {
    let seen = findings(&events);
    if !seen.is_empty() {
        return seen;
    }
    findings(&until(front, |e| matches!(e, Event::Text { kind: TextKind::Finding, done: true, .. })).await)
}

#[tokio::test]
async fn compact_asks_for_a_compaction_and_handoff_waits_for_its_slot() {
    let env = Env::new();
    // one long answered message first: an empty or nearly empty session is not compacted or handed over
    let mut first = text_reply(&"word ".repeat(2_000));
    for event in &mut first {
        if let StreamEvent::Usage(usage) = event {
            usage.input = 18_000;
        }
    }
    let next = || text_reply("Continue the work.");
    let script = ScriptedProvider::new(vec![first, next(), next(), next()]);
    let models = script.clone();
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.models(Arc::new(StaticModels::new(Arc::new(models)).with_window(60_000)));
    });
    start(&mut front).await;
    turn(&mut front, &"a first question ".repeat(1_000)).await;

    let compact = command(&mut front, "compact", "").await;
    assert!(errors(&compact).is_empty(), "{compact:?}");
    assert!(compact.iter().any(|event| matches!(event,
        Event::Status { verb, target, .. }
            if verb == "compacted" && target.contains(" -> ") && target.ends_with('%')
    )), "{compact:?}");

    let handoff = command(&mut front, "handoff", "").await;
    assert!(errors(&handoff).is_empty(), "{handoff:?}");
    let lines = handoff_result(&mut front, handoff).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    let dir = env.paths().handoffs();
    let written: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(written.len(), 1, "{written:?}");
    let path = written[0].clone();
    assert_eq!(path.extension().unwrap(), "md");
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    assert!(lines[0].starts_with(WRITTEN) && lines[0].ends_with(NEXT_STEP) && lines[0].contains(&name), "{lines:?}");
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.starts_with("# Handoff "), "{text}");
    assert!(text.contains("\n## Next\nContinue the work."), "{text}");
    finish(front, handle).await;
}

struct StubHandoff(PathBuf);

impl Handoff for StubHandoff {
    fn write<'a>(&'a self, _cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, Result<PathBuf, String>> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

#[tokio::test]
async fn handoff_prints_the_path_the_slot_wrote() {
    let env = Env::new();
    let path = env.root.join("handoff.md");
    let slot = Arc::new(HandoffSlot(Arc::new(StubHandoff(path.clone()))));
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.put(slot);
    });
    start(&mut front).await;
    let events = command(&mut front, "handoff", "").await;
    let lines = handoff_result(&mut front, events).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with(WRITTEN) && lines[0].ends_with(NEXT_STEP) && lines[0].contains("handoff.md"), "{lines:?}");
    assert!(!lines[0].contains(&env.root.display().to_string()), "a path inside the project is written relative to it: {lines:?}");
    finish(front, handle).await;
}

// ---- /new, /resume, /quit ----

#[tokio::test]
async fn new_starts_a_fresh_session_and_ends_the_old_one() {
    let env = Env::new();
    let (mut front, handle) = session(&env, one_turn());
    let (first, _) = start(&mut front).await;
    turn(&mut front, "go").await;

    front
        .ops
        .send(Op::SlashCommand { name: "new".into(), args: String::new() })
        .await
        .unwrap();
    let events = until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
    let Some(Event::SessionStarted { session: second, .. }) =
        events.iter().find(|e| matches!(e, Event::SessionStarted { .. }))
    else {
        panic!("{events:?}");
    };
    assert_ne!(*second, first);
    finish(front, handle).await;

    let db = env.db();
    let ended: Option<i64> = db
        .read(|c| {
            Ok(c.query_row("SELECT ended_at FROM sessions WHERE id = ?1", [&first.0], |r| r.get(0))?)
        })
        .unwrap();
    assert!(ended.is_some(), "the old session is ended in the store");
}

#[tokio::test]
async fn resume_lists_earlier_sessions_and_enter_continues_one() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("a", "echo", json!({"text": "x"}))]),
        text_reply("first answer"),
        text_reply("second answer"),
    ]);
    let (mut front, handle) = session(&env, script.clone());
    let (first, _) = start(&mut front).await;
    turn(&mut front, "remember the codeword plum").await;

    front
        .ops
        .send(Op::SlashCommand { name: "new".into(), args: String::new() })
        .await
        .unwrap();
    until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;

    let opened = command(&mut front, "resume", "").await;
    let menu = menu_event(&opened, "resume").expect("a menu");
    let rows = menu_rows(menu);
    assert_eq!(rows.len(), 1, "only the earlier session with messages: {rows:?}");
    assert_eq!(rows[0].0, first.0);
    assert_eq!(rows[0].1[1], "remember the codeword plum");
    assert_eq!(rows[0].1[2], "1", "one turn");

    front
        .ops
        .send(Op::MenuAction {
            menu: "resume".into(),
            row: Some(first.0.clone()),
            key: "enter".into(),
            input: None,
        })
        .await
        .unwrap();
    let events = until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
    assert!(events.iter().any(|e| matches!(e, Event::MenuClosed { .. })));
    let resumed = events
        .iter()
        .find_map(|e| match e {
            Event::SessionStarted { session, .. } => Some(session.clone()),
            _ => None,
        })
        .expect("a session started");
    assert_eq!(resumed, first);

    turn(&mut front, "what was the codeword").await;
    let last = script.requests().pop().expect("a request");
    let history = format!("{:?}", last.messages);
    assert!(history.contains("remember the codeword plum"), "the next prompt continues the history");
    finish(front, handle).await;
}

#[tokio::test]
async fn resume_with_an_id_goes_straight_there_and_an_unknown_id_is_an_error() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![text_reply("hi")]));
    let (first, _) = start(&mut front).await;
    turn(&mut front, "hello").await;
    front
        .ops
        .send(Op::SlashCommand { name: "new".into(), args: String::new() })
        .await
        .unwrap();
    until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;

    let unknown = errors(&command(&mut front, "resume", "ffffffff").await);
    assert_eq!(unknown, ["no session `ffffffff`"]);

    let prefix = &first.0[..12];
    front
        .ops
        .send(Op::SlashCommand { name: "resume".into(), args: prefix.into() })
        .await
        .unwrap();
    let events = until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::SessionStarted { session, .. } if *session == first)),
        "{events:?}"
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn quit_ends_the_session() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    front
        .ops
        .send(Op::SlashCommand { name: "quit".into(), args: String::new() })
        .await
        .unwrap();
    until(&mut front, |e| matches!(e, Event::SessionEnded)).await;
    handle.wait().await.unwrap();
}

// ---- sections in text output (ADR 0008 A.4) ----

#[tokio::test]
async fn resume_list_prints_earlier_sessions_under_the_day_they_started() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("one"), text_reply("two")]);
    let (mut front, handle) = session(&env, script);
    let (first, _) = start(&mut front).await;
    turn(&mut front, "the first prompt").await;
    front
        .ops
        .send(Op::SlashCommand { name: "new".into(), args: String::new() })
        .await
        .unwrap();
    until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
    turn(&mut front, "the second prompt").await;
    front
        .ops
        .send(Op::SlashCommand { name: "new".into(), args: String::new() })
        .await
        .unwrap();
    until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;

    let events = command(&mut front, "resume", "list").await;
    assert!(menu_event(&events, "resume").is_none(), "a text list, not a menu");
    let groups = grouped_by(&events, |l| ["today", "yesterday", "earlier"].contains(&l));
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert!(groups[0].0.starts_with("today"), "the day of a session is said the way the user's clock says it");
    let lines = &groups[0].1;
    assert_eq!(lines.len(), 3, "two sessions and the hint: {lines:?}");
    assert!(lines[0].contains("the second prompt") && lines[1].contains("the first prompt"), "{lines:?}");
    assert!(lines[1].contains(&first.0[..8]), "{lines:?}");
    assert!(lines[2].starts_with("/resume <id>"));
    finish(front, handle).await;
}
