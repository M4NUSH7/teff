//! ADR 0008 A: resize, unpadded scrollback, the agent message shade, the working indicator, the
//! orb, the phrases, sections, clearing on start and on a fresh session.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use teff_core::protocol::{
    ActivityPhase, CommandInfo, Event, OutputStyle, PermissionMode, TextKind, channel,
};

use super::*;
use crate::transcript::{Builder, LineKind, Style, section_line};
use crate::tui::app::App;
use crate::tui::theme::Depth;
use crate::tui::welcome::Welcome;
use crate::tui::{ShellInfo, orb, phrases, view};

fn info() -> ShellInfo {
    ShellInfo {
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
    }
}

#[test]
fn command_output_outside_a_turn_is_not_an_agent_message() {
    let mut app = App::new(&info());
    let lines = app.on_event(&text(TextKind::Finding, "/help output", true));
    assert_eq!(texts(&lines), ["/help output"]);
    assert!(lines.iter().all(|l| l.agent.is_none()));
}

#[test]
fn a_blank_line_separates_turns() {
    let mut app = App::new(&info());
    let mut all = app.submit("one".into()).lines;
    all.extend(app.on_event(&turn_started()));
    all.extend(app.on_event(&tool("c1", teff_core::protocol::Role::Orchestrator, None, "read", "a.rs")));
    all.extend(app.on_event(&finished("c1", teff_core::protocol::ToolStatus::Ok, None)));
    all.extend(app.on_event(&text(TextKind::Finding, "Done.", true)));
    all.extend(app.on_event(&turn_ended()));
    all.extend(app.submit("two".into()).lines);
    let t = texts(&all);
    let orb: String = orb::still().iter().map(|s| s.text.as_str()).collect();
    assert_eq!(
        t,
        [
            "› one".to_owned(),
            String::new(),
            "● Read(a.rs)".to_owned(),
            String::new(),
            format!("{orb} Done."),
            String::new(),
            "› two".to_owned(),
            String::new(),
        ]
    );
}

#[test]
fn the_indicator_follows_the_phase_and_goes_at_the_end_of_the_turn() {
    let mut app = App::new(&info());
    assert!(view::indicator(&app, 100, Instant::now()).is_none(), "idle: no line");
    app.on_event(&turn_started());
    let line = |app: &App, at: Instant| -> String {
        view::indicator(app, 120, at)
            .unwrap()
            .iter()
            .map(|s| s.text.as_str())
            .collect()
    };
    let start = app.turn.as_ref().unwrap().since;
    let first = line(&app, start);
    assert!(first.contains(" thinking \u{b7} "), "{first:?}");
    assert!(first.contains(" \u{b7} 0s \u{b7} \u{2193} 0 tokens"), "{first:?}");
    app.on_event(&Event::Activity {
        phase: ActivityPhase::Reading,
        detail: Some("src/a.rs".into()),
    });
    let spans = view::indicator(&app, 120, start).unwrap();
    let phase = spans.iter().find(|s| s.text == "reading").expect("the keyword");
    assert_eq!(phase.style, Style::Phase);
    assert!(spans.iter().any(|s| s.text == " src/a.rs" && s.style == Style::Dim));
    // the phrase rotates every 3 s; time and tokens follow
    app.on_event(&text(TextKind::Finding, &"x".repeat(400), false));
    let later = line(&app, start + Duration::from_secs(4));
    assert!(later.contains(" \u{b7} 4s \u{b7} \u{2193} 100 tokens"), "{later:?}");
    let seed = app.turn.as_ref().unwrap().seed;
    assert!(first.contains(phrases::at(seed, Duration::ZERO)));
    assert!(later.contains(phrases::at(seed, Duration::from_secs(4))));
    assert_ne!(phrases::at(seed, Duration::ZERO), phrases::at(seed, Duration::from_secs(4)));
    // the orb moves while the turn runs
    let orb_at = |t: u64| -> String {
        view::indicator(&app, 120, start + Duration::from_millis(t)).unwrap()[1..3]
            .iter()
            .map(|s| s.text.as_str())
            .collect()
    };
    assert_ne!(orb_at(0), orb_at(600));
    // idle hides it; a later phase brings it back; the turn's end removes it
    app.on_event(&Event::Activity {
        phase: ActivityPhase::Idle,
        detail: None,
    });
    assert!(view::indicator(&app, 120, start).is_none());
    app.on_event(&Event::Activity {
        phase: ActivityPhase::Editing,
        detail: Some("b.rs".into()),
    });
    assert!(line(&app, Instant::now()).contains("editing b.rs"));
    app.on_event(&turn_ended());
    assert!(view::indicator(&app, 120, Instant::now()).is_none());
}

#[test]
fn the_orb_lights_its_rings_from_the_centre_out() {
    let cycle = orb::CYCLE.as_millis() as u64;
    let at = |ms: u64| orb::lit_at(Duration::from_millis(ms));
    assert_eq!(at(0), [true, false, false], "the centre first");
    assert_eq!(at(cycle / 4), [true, true, false]);
    assert_eq!(at(cycle / 2), [false, true, true]);
    assert_eq!(at(cycle * 3 / 4), [false, false, true], "then the corners");
    assert_eq!(at(cycle), at(0), "one wave per cycle");
    for ms in (0..cycle).step_by(100) {
        let frame = orb::frame(Duration::from_millis(ms), Depth::TrueColor);
        assert_eq!(frame.len(), 2);
        for cell in &frame {
            let c = cell.text.chars().next().unwrap();
            assert!(('\u{2800}'..='\u{28ff}').contains(&c), "braille: {c:?}");
            assert!(matches!(cell.style, Style::Agent | Style::AgentBright));
        }
    }
    // a lit centre is the bright cell
    assert_eq!(orb::frame(Duration::ZERO, Depth::TrueColor)[1].style, Style::AgentBright);
    // without colour, and idle, it holds still
    for ms in [0, 300, 700] {
        assert_eq!(orb::frame(Duration::from_millis(ms), Depth::None), orb::still());
    }
    let still: String = orb::still().iter().map(|s| s.text.as_str()).collect();
    assert_eq!(still, "\u{2810}\u{2817}");
}

#[test]
fn there_are_enough_distinct_phrases_and_a_turn_walks_them_all() {
    assert!(phrases::PHRASES.len() >= 40);
    let distinct: HashSet<&str> = phrases::PHRASES.iter().copied().collect();
    assert_eq!(distinct.len(), phrases::PHRASES.len());
    for p in phrases::PHRASES {
        let first = p.split(' ').next().unwrap();
        assert!(first.ends_with("ing"), "a gerund: {p}");
    }
    let walked: HashSet<&str> = (0..phrases::PHRASES.len() as u64)
        .map(|i| phrases::at(5, phrases::EVERY * i as u32))
        .collect();
    assert_eq!(walked.len(), phrases::PHRASES.len());
    assert_eq!(phrases::at(5, Duration::from_millis(2999)), phrases::at(5, Duration::ZERO));
}

#[test]
fn a_section_is_a_titled_rule_to_the_width() {
    let mut b = Builder::new(OutputStyle::Efficient);
    b.set_width(30);
    let lines = b.push(&text(TextKind::Section, "Session", true));
    assert_eq!(texts(&lines), [format!("\u{2500}\u{2500} Session {}", "\u{2500}".repeat(19))]);
    assert_eq!(lines[0].kind, LineKind::Section);
    assert_eq!(lines[0].spans[1].style, Style::Bold);
    assert_eq!(lines[0].spans[0].style, Style::Faint);
    assert_eq!(lines[0].spans[3].style, Style::Faint);
    assert_eq!(section_line("x", 4).text(), "\u{2500}\u{2500} x");
    // in the TUI it is not an agent message, even during a turn
    let mut app = App::new(&info());
    app.on_event(&turn_started());
    let lines = app.on_event(&text(TextKind::Section, "Stats", true));
    assert!(lines.iter().all(|l| l.agent.is_none()));
}

#[tokio::test(flavor = "current_thread")]
async fn the_printer_draws_a_section_in_plain_dashes_off_a_terminal() {
    let (front, mut engine) = channel(16);
    let play = async move {
        let _ = engine.ops.recv().await;
        for ev in [
            turn_started(),
            text(TextKind::Section, "Totals", true),
            text(TextKind::Finding, "x", true),
            turn_ended(),
        ] {
            engine.events.send(ev).await.unwrap();
        }
        while let Some(op) = engine.ops.recv().await {
            if op == teff_core::protocol::Op::Shutdown {
                engine.events.send(Event::SessionEnded).await.unwrap();
                break;
            }
        }
    };
    let mut out = Vec::new();
    let (code, ()) = tokio::join!(
        crate::headless::run_with(front, "go".into(), &mut out, OutputStyle::Efficient, false),
        play
    );
    assert_eq!(code, 0);
    let out = String::from_utf8(out).unwrap();
    let rule = out.lines().find(|l| l.contains("Totals")).expect("the section");
    assert!(rule.starts_with("-- Totals ---"), "{rule:?}");
    assert!(!rule.contains('\u{2500}'));
}

fn welcome() -> Welcome {
    Welcome {
        version: env!("CARGO_PKG_VERSION").into(),
        model: None,
        effort: None,
        cwd: "~/p".into(),
        git: None,
    }
}

#[test]
fn new_and_clear_start_a_fresh_screen_with_a_fresh_welcome_box() {
    let commands = ["new", "model"]
        .iter()
        .map(|n| CommandInfo {
            name: (*n).into(),
            summary: String::new(),
            args: Vec::new(),
            ..CommandInfo::default()
        })
        .collect();
    let cmd = "/new";
    let mut app = App::new(&info());
    app.set_welcome(Some(welcome()));
    app.on_event(&Event::CommandList { commands: Vec::clone(&commands) });
    let first = app.on_event(&started("p", None, PermissionMode::Manual));
    assert!(texts(&first).iter().any(|t| t.contains("Teff")));
    assert!(!app.take_fresh_screen());
    app.on_event(&usage(10, 0, 0.5, 0.4, "x/m"));
    app.submit(cmd.into());
    let second = app.on_event(&started("p", None, PermissionMode::Manual));
    assert!(app.take_fresh_screen(), "{cmd}");
    assert!(!app.take_fresh_screen(), "once");
    assert!(texts(&second).iter().any(|t| t.contains("Teff")), "{cmd}: a fresh welcome box");
    assert_eq!(app.builder.totals().cost_usd, 0.0, "the new session's usage starts at zero");
    // a session switch for another reason (`/resume`) keeps the screen
    let mut app = App::new(&info());
    app.set_welcome(Some(welcome()));
    app.on_event(&Event::CommandList { commands });
    app.on_event(&started("p", None, PermissionMode::Manual));
    app.submit("/model".into());
    let again = app.on_event(&started("p", None, PermissionMode::Manual));
    assert!(!app.take_fresh_screen());
    assert!(!texts(&again).iter().any(|t| t.contains("Teff")));
}
