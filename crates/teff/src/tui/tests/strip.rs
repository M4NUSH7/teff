//! The session strip: its text and styles per state, the current marker, the narrow form,
//! and its row above the input box.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Modifier;
use teff_core::context::rfc3339;
use teff_core::protocol::{AgentId, CommandInfo, Event, Op, OrchestratorInfo, OrchestratorState, OutputStyle, SessionId};

use super::*;
use crate::tui::app::App;
use crate::tui::strip::{CURRENT, badge, line_at};
use crate::tui::{ShellInfo, palette, view};
use crate::transcript::{Span, Style};

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn info(n: u32, state: OrchestratorState, left_min: Option<u64>) -> OrchestratorInfo {
    OrchestratorInfo {
        agent: AgentId(format!("orchestrator-{n}")),
        n,
        session: SessionId(format!("s{n}")),
        state,
        started: rfc3339(now()),
        stopped: None,
        expires: left_min.map(|m| rfc3339(now() + Duration::from_secs(m * 60))),
    }
}

fn current(n: u32) -> AgentId {
    AgentId(format!("orchestrator-{n}"))
}

fn joined(spans: &[Span]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

fn style_of(spans: &[Span], needle: &str) -> Style {
    spans.iter().find(|s| s.text.contains(needle)).unwrap_or_else(|| panic!("no span with {needle:?}")).style
}

fn two() -> Vec<OrchestratorInfo> {
    vec![info(1, OrchestratorState::Stopped, Some(12)), info(2, OrchestratorState::Working, None)]
}

fn shell() -> ShellInfo {
    ShellInfo { subagents_max: 3, style: OutputStyle::Efficient, initial_prompt: None, clear_on_start: false, resize_settle_ms: 0 }
}

fn app_with(list: Vec<OrchestratorInfo>, current: u32) -> App {
    let mut app = App::new(&shell());
    app.on_event(&started("shop-api", None, PermissionMode::Manual));
    app.on_event(&Event::Orchestrators { list, current: self::current(current) });
    app
}

fn alt(app: &mut App, c: char) -> Vec<Op> {
    app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT), Instant::now()).ops
}

#[test]
fn the_strip_is_hidden_with_one_orchestrator() {
    let one = vec![info(1, OrchestratorState::Working, None)];
    assert!(line_at(&one, &current(1), 80, now()).is_none());
    assert!(line_at(&[], &current(1), 80, now()).is_none());
    assert!(line_at(&two(), &current(2), 80, now()).is_some());
}

#[test]
fn each_state_has_its_text_and_colour() {
    let list = vec![
        info(1, OrchestratorState::Working, None),
        info(2, OrchestratorState::Verifying, None),
        info(3, OrchestratorState::HandingOff, None),
        info(4, OrchestratorState::Stopped, Some(12)),
        info(5, OrchestratorState::Expired, None),
    ];
    let line = line_at(&list, &current(1), 120, now()).unwrap();
    let all = joined(&line.spans);
    for want in [" 1 working ", " 2 verifying ", " 3 handing off ", " 4 stopped \u{b7} 12m ", "[5 expired O-S5]"] {
        assert!(all.contains(want), "{all:?} lacks {want:?}");
    }
    assert_eq!(style_of(&line.spans, "1 working"), Style::ModeManual);
    assert_eq!(style_of(&line.spans, "2 verifying"), Style::ModeAuto);
    assert_eq!(style_of(&line.spans, "3 handing off"), Style::ModeAuto);
    assert_eq!(style_of(&line.spans, "4 stopped"), Style::ModeYolo);
    assert_eq!(style_of(&line.spans, "5 expired"), Style::Dim);
    assert_eq!(badge(OrchestratorState::Stopped), Style::ModeYolo);
}

#[test]
fn minutes_left_round_up_and_count_down_to_zero() {
    let mut list = two();
    list[0].expires = Some(rfc3339(now() + Duration::from_secs(61)));
    assert!(joined(&line_at(&list, &current(2), 80, now()).unwrap().spans).contains("stopped \u{b7} 2m"));
    list[0].expires = Some(rfc3339(now() - Duration::from_secs(5)));
    assert!(joined(&line_at(&list, &current(2), 80, now()).unwrap().spans).contains("stopped \u{b7} 0m"));
    list[0].expires = None;
    assert!(joined(&line_at(&list, &current(2), 80, now()).unwrap().spans).contains(" 1 stopped "));
}

#[test]
fn only_the_current_box_carries_the_marker() {
    let line = line_at(&two(), &current(2), 80, now()).unwrap();
    let markers: Vec<usize> =
        line.spans.iter().enumerate().filter(|(_, s)| s.text == CURRENT).map(|(i, _)| i).collect();
    assert_eq!(markers.len(), 1);
    assert_eq!(line.spans[markers[0]].style, Style::Primary);
    assert!(line.spans[markers[0] + 1].text.contains("2 working"), "{:?}", line.spans);
}

#[test]
fn a_narrow_strip_shows_the_current_box_and_the_rest_as_a_count() {
    let list = vec![
        info(1, OrchestratorState::Stopped, Some(12)),
        info(2, OrchestratorState::Working, None),
        info(3, OrchestratorState::Stopped, Some(3)),
    ];
    let line = line_at(&list, &current(2), 24, now()).unwrap();
    let all = joined(&line.spans);
    assert!(all.contains("2 working") && all.ends_with(" +2"), "{all:?}");
    assert!(!all.contains("stopped"), "{all:?}");
}

#[test]
fn alt_digits_send_the_switch_for_a_listed_orchestrator() {
    let mut app = app_with(two(), 2);
    let ops = alt(&mut app, '1');
    assert_eq!(ops, vec![Op::SwitchOrchestrator { agent: current(1) }]);
    assert!(alt(&mut app, '7').is_empty(), "no orchestrator 7");
    let mut alone = app_with(vec![info(1, OrchestratorState::Working, None)], 1);
    assert!(alt(&mut alone, '1').is_empty(), "one orchestrator has no strip to switch in");
}

#[test]
fn the_strip_takes_one_row_above_the_input_box() {
    let alone = app_with(vec![info(1, OrchestratorState::Working, None)], 1);
    let both = app_with(two(), 2);
    let now = Instant::now();
    assert_eq!(view::height(&both, 60, 24, now), view::height(&alone, 60, 24, now) + 1);

    let rows = 15;
    let mut terminal = Terminal::new(TestBackend::new(60, rows)).unwrap();
    terminal.draw(|f| view::draw(f, &both, &[], rows, now)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    let row = |y: u16| (0..60).map(|x| buffer[(x, y)].symbol().to_owned()).collect::<String>();
    let at = (0..rows).find(|y| row(*y).contains("stopped")).expect("the strip is drawn");
    assert!(row(at).contains("2 working"), "{:?}", row(at));
    assert!(row(at + 1).starts_with('\u{256d}'), "the input box follows: {:?}", row(at + 1));
}

#[test]
fn a_switch_prints_the_rule_then_replays_what_the_target_said() {
    let mut app = app_with(two(), 2);
    let said = Event::Agent {
        agent: current(1),
        event: Box::new(text(TextKind::Finding, "the loop is done\n", true)),
    };
    assert!(app.on_event(&said).is_empty(), "a wrapped orchestrator line is buffered, not printed");
    let lines = app.on_event(&Event::OrchestratorSwitched { from: current(2), to: current(1) });
    let shown = texts(&lines);
    assert_eq!(shown[0], "\u{2500}\u{2500} orchestrator-1 \u{2500}\u{2500}");
    assert!(shown[1..].iter().any(|l| l.contains("the loop is done")), "{shown:?}");
    let again = app.on_event(&Event::OrchestratorSwitched { from: current(1), to: current(1) });
    assert_eq!(texts(&again).len(), 1, "what was shown is not replayed twice");
}

#[test]
fn a_switch_ends_the_turn_the_old_orchestrator_was_running() {
    let mut app = app_with(two(), 2);
    app.on_event(&Event::TurnStarted { turn: TurnId::from("1") });
    assert!(app.turn_running);
    app.on_event(&Event::OrchestratorSwitched { from: current(2), to: current(1) });
    assert!(!app.turn_running && app.turn.is_none());
}

#[test]
fn a_switch_drops_the_old_turns_approvals_and_keeps_the_subagents() {
    let mut app = app_with(two(), 2);
    let ask = |request: &str| Event::ApprovalRequested {
        request: request.into(),
        call: None,
        action: "run ls".into(),
        reason: "ask".into(),
    };
    app.on_event(&ask("r1"));
    app.on_event(&Event::Agent { agent: AgentId::from("worker-1"), event: Box::new(ask("r2")) });
    assert_eq!(app.approvals.len(), 2);
    app.on_event(&Event::OrchestratorSwitched { from: current(2), to: current(1) });
    assert_eq!(app.approvals.len(), 1, "only the cancelled turn's approval goes");
    assert_eq!(app.approvals[0].action, "worker-1: run ls");
}

#[test]
fn the_expiry_is_read_with_its_offset() {
    let mut list = two();
    let later = rfc3339(now() + Duration::from_secs(10 * 60 + 2 * 3600));
    list[0].expires = Some(format!("{}+02:00", later.trim_end_matches('Z')));
    let line = line_at(&list, &current(2), 80, now()).unwrap();
    assert!(joined(&line.spans).contains("stopped \u{b7} 10m"), "{:?}", joined(&line.spans));
}

#[test]
fn the_strip_is_painted_per_state_with_the_current_box_bold() {
    let list = vec![
        info(1, OrchestratorState::Working, None),
        info(2, OrchestratorState::Verifying, None),
        info(3, OrchestratorState::Stopped, Some(12)),
        info(4, OrchestratorState::Expired, None),
    ];
    let app = app_with(list, 2);
    let rows = 30;
    let mut terminal = Terminal::new(TestBackend::new(100, rows)).unwrap();
    terminal.draw(|f| view::draw(f, &app, &[], rows, Instant::now())).unwrap();
    let buffer = terminal.backend().buffer().clone();
    let row = (0..rows)
        .map(|y| (0..100).map(|x| buffer[(x, y)].symbol().to_owned()).collect::<String>())
        .position(|r| r.contains("1 working"))
        .expect("the strip is drawn") as u16;
    let text: String = (0..100).map(|x| buffer[(x, row)].symbol().to_owned()).collect();
    let cell = |needle: &str| {
        let at = text.find(needle).unwrap_or_else(|| panic!("no {needle:?} in {text:?}"));
        buffer[(text[..at].chars().count() as u16, row)].clone()
    };
    let ink = palette::style(Style::ModeYolo).fg;
    let working = cell("1 working");
    assert_eq!((working.fg, Some(working.bg)), (ink.unwrap(), palette::style(Style::ModeManual).fg));
    assert!(!working.modifier.contains(Modifier::BOLD), "only the current box is bold");
    let verifying = cell("2 verifying");
    assert_eq!((verifying.fg, Some(verifying.bg)), (ink.unwrap(), palette::style(Style::ModeAuto).fg));
    assert!(verifying.modifier.contains(Modifier::BOLD), "the current box is bold");
    let stopped = cell("3 stopped");
    assert_eq!(Some(stopped.bg), palette::style(Style::ModeYolo).bg);
    assert!(!stopped.modifier.contains(Modifier::BOLD));
    let expired = cell("4 expired");
    assert_eq!(Some(expired.fg), palette::style(Style::Dim).fg);
    assert_ne!(Some(expired.bg), palette::style(Style::ModeManual).fg);
    assert_eq!(cell(CURRENT.trim()).fg, palette::style(Style::Primary).fg.unwrap());
}

#[test]
fn the_orchestrator_commands_complete_to_the_numbers_that_exist() {
    let numbers = |app: &App, name: &str| -> Vec<String> {
        app.commands.iter().find(|c| c.name == name).unwrap().args.clone()
    };
    let spec = |name: &str| CommandInfo::new(name, "s");
    let mut app = app_with(two(), 2);
    app.on_event(&Event::CommandList { commands: vec![spec("orchestrator"), spec("orchestrator-kill"), spec("help")] });
    assert_eq!(numbers(&app, "orchestrator"), ["1", "2"]);
    assert_eq!(numbers(&app, "orchestrator-kill"), ["1", "2"]);
    assert!(numbers(&app, "help").is_empty());
    let mut list = two();
    list.push(info(3, OrchestratorState::Stopped, Some(5)));
    app.on_event(&Event::Orchestrators { list, current: current(2) });
    assert_eq!(numbers(&app, "orchestrator"), ["1", "2", "3"]);
    app.on_event(&Event::Orchestrators { list: vec![info(2, OrchestratorState::Working, None)], current: current(2) });
    assert_eq!(numbers(&app, "orchestrator-kill"), ["2"], "a removed orchestrator leaves the list");
}
