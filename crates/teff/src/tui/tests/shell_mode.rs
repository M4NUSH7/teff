//! Shell mode: the `!` input look, its label, the submit, and the transcript block of a run.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::text::{Line as RLine, Span as RSpan};
use ratatui::widgets::{Paragraph, Widget};
use teff_core::protocol::{Event, Op, OutputStyle, PermissionMode, RequestId, TextKind};

use super::*;
use crate::transcript::{Builder, Line, LineKind, Style};
use crate::tui::app::App;
use crate::tui::shell_mode::{self, ShellSubmit};
use crate::tui::theme::{DEPTHS, Depth};
use crate::tui::{ShellInfo, palette, view};

fn app() -> App {
    let mut app = App::new(&ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    });
    app.on_event(&started("shop-api", Some("main"), PermissionMode::Manual));
    app
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_key(key(KeyCode::Char(c)), Instant::now());
    }
}

fn with_input(text: &str) -> App {
    let mut app = app();
    typed(&mut app, text);
    app
}

#[test]
fn the_look_is_off_for_normal_text_and_a_command() {
    for text in ["", "ls", "hello !", "/model", " !ls"] {
        let look = shell_mode::look(&with_input(text));
        assert_eq!((look.border, look.marker, look.marker_text, look.label), (Style::Primary, Style::Primary, None, None), "{text:?}");
    }
}

#[test]
fn the_look_is_on_and_labelled_while_the_text_starts_with_a_bang() {
    for text in ["!", "!ls", "! ls", "!ls -- --mask"] {
        let look = shell_mode::look(&with_input(text));
        assert_eq!((look.border, look.marker), (Style::Shell, Style::Shell), "{text:?}");
        assert_eq!(look.marker_text.as_deref(), Some("! "), "{text:?}");
        assert_eq!(look.label.as_deref(), Some("shell"), "{text:?}");
    }
    for text in ["!!", "!!ls", "!ls --mask", "! !ls", "!ls  --mask"] {
        let look = shell_mode::look(&with_input(text));
        assert_eq!(look.label.as_deref(), Some("shell \u{b7} hidden from agent"), "{text:?}");
    }
}

#[test]
fn the_label_follows_the_text_typed_so_far_and_the_mode_ends_with_the_bang() {
    let mut app = app();
    typed(&mut app, "!ls");
    assert_eq!(shell_mode::look(&app).label.as_deref(), Some("shell"));
    typed(&mut app, " --mask");
    assert_eq!(shell_mode::look(&app).label.as_deref(), Some("shell \u{b7} hidden from agent"));
    for _ in 0..7 {
        app.on_key(key(KeyCode::Backspace), Instant::now());
    }
    assert_eq!(shell_mode::look(&app).label.as_deref(), Some("shell"));
    app.on_key(key(KeyCode::Left), Instant::now());
    app.on_key(key(KeyCode::Left), Instant::now());
    app.on_key(key(KeyCode::Backspace), Instant::now());
    assert_eq!(app.input.text(), "ls");
    let look = shell_mode::look(&app);
    assert_eq!((look.border, look.marker_text, look.label), (Style::Primary, None, None));

    // Esc clears the line, and the `!` with it.
    {
        let mut app = with_input("!ls");
        assert!(shell_mode::look(&app).label.is_some());
        app.on_key(key(KeyCode::Esc), Instant::now());
        assert_eq!(app.input.text(), "");
        assert!(shell_mode::look(&app).label.is_none());
    }
}

#[test]
fn an_approval_that_is_up_shows_the_normal_look() {
    let mut app = with_input("!ls");
    assert_eq!(shell_mode::look(&app).label.as_deref(), Some("shell"));
    app.on_event(&Event::ApprovalRequested {
        request: RequestId::from("r1"),
        call: None,
        action: "run x".into(),
        reason: "not allow-listed".into(),
    });
    let look = shell_mode::look(&app);
    assert_eq!((look.border, look.marker_text, look.label), (Style::Primary, None, None));
}

fn screen(app: &App) -> Buffer {
    let rows = 30;
    let mut terminal = Terminal::new(TestBackend::new(100, rows)).unwrap();
    terminal.draw(|f| view::draw(f, app, &[], rows, Instant::now())).unwrap();
    terminal.backend().buffer().clone()
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width).map(|x| buffer[(x, y)].symbol().to_owned()).collect()
}

#[test]
fn the_frame_title_the_marker_and_the_border_are_drawn_in_the_shell_look() {
    let shell = screen(&with_input("!!ls"));
    let rows: Vec<String> = (0..shell.area.height).map(|y| row_text(&shell, y)).collect();
    let top = rows.iter().position(|r| r.contains("shell \u{b7} hidden from agent")).expect("the frame title");
    assert!(rows.iter().any(|r| r.contains("! !!ls")), "marker and text: {rows:#?}");
    let purple = palette::style(Style::Shell).fg;
    let plain = palette::style(Style::Primary).fg;
    let corner = rows[top].find('\u{256d}').expect("the rounded corner");
    let cell = &shell[(rows[top][..corner].chars().count() as u16, top as u16)];
    assert_eq!(Some(cell.fg), purple, "the border is the shell colour");
    let marker = rows.iter().position(|r| r.contains("! !!ls")).unwrap();
    let at = rows[marker].find('!').unwrap();
    assert_eq!(Some(shell[(rows[marker][..at].chars().count() as u16, marker as u16)].fg), purple);

    let normal = screen(&with_input("ls"));
    let rows: Vec<String> = (0..normal.area.height).map(|y| row_text(&normal, y)).collect();
    assert!(!rows.iter().any(|r| r.contains("shell")), "{rows:#?}");
    let top = rows.iter().position(|r| r.contains('\u{256d}')).expect("the frame");
    let corner = rows[top].find('\u{256d}').unwrap();
    assert_eq!(Some(normal[(rows[top][..corner].chars().count() as u16, top as u16)].fg), plain);
}

fn run_of(submit: Option<ShellSubmit>) -> String {
    match submit {
        Some(ShellSubmit::Run(Op::SlashCommand { name, args })) => {
            assert_eq!(name, "shell");
            args
        }
        other => panic!("expected a run, got {other:?}"),
    }
}

#[test]
fn submit_builds_the_op_keeps_the_second_bang_and_refuses_an_empty_line() {
    assert_eq!(run_of(shell_mode::submit("!ls")), "ls");
    assert_eq!(run_of(shell_mode::submit("! ls -la")), "ls -la");
    assert_eq!(run_of(shell_mode::submit("!!ls")), "!ls");
    assert_eq!(run_of(shell_mode::submit("!ls --mask")), "ls --mask");
    assert_eq!(run_of(shell_mode::submit("!ls -- --mask")), "ls -- --mask");
    for empty in ["!", "! ", "!   "] {
        assert!(matches!(shell_mode::submit(empty), Some(ShellSubmit::Empty)), "{empty:?}");
    }
    for other in ["ls", "/model", "", " !ls"] {
        assert!(shell_mode::submit(other).is_none(), "{other:?}");
    }
}

#[test]
fn enter_sends_the_shell_op_and_a_bare_bang_only_prints_a_status() {
    let mut app = with_input("!!echo hi");
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert!(
        matches!(out.ops.as_slice(), [Op::SlashCommand { name, args }] if name == "shell" && args == "!echo hi"),
        "{:?}",
        out.ops
    );
    assert!(texts(&out.lines).iter().any(|l| l.contains("!!echo hi")), "the line is echoed: {:?}", texts(&out.lines));

    let mut app = with_input("!");
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert!(out.ops.is_empty(), "{:?}", out.ops);
    assert!(texts(&out.lines).iter().any(|l| l.contains("type a command after !")), "{:?}", texts(&out.lines));
}

const PLAIN_BLOCK: &str = "! echo hi\nexit 0\nhi\nthere";

fn block_lines(text: &str, width: u16) -> Vec<Line> {
    let mut b = Builder::new(OutputStyle::Descriptive);
    b.set_width(width);
    b.push(&text_event(text))
}

fn text_event(text: &str) -> Event {
    Event::Text { kind: TextKind::Shell, text: text.into(), done: true }
}

/// The lines of a masked run: the core sends it with its own kind.
fn masked_lines(text: &str, width: u16) -> Vec<Line> {
    let mut b = Builder::new(OutputStyle::Descriptive);
    b.set_width(width);
    b.push(&Event::Text { kind: TextKind::ShellMasked, text: text.into(), done: true })
}

fn draw_lines(lines: &[Line], depth: Depth) -> (Buffer, Vec<Vec<Option<Style>>>) {
    let area = Rect::new(0, 0, 100, lines.len() as u16);
    let mut buf = Buffer::empty(area);
    let mut owners = vec![vec![None; 100]; lines.len()];
    for (row, line) in lines.iter().enumerate() {
        let rline = RLine::from(
            line.spans
                .iter()
                .map(|s| RSpan::styled(s.text.clone(), palette::style_at(s.style, depth)))
                .collect::<Vec<_>>(),
        );
        Paragraph::new(rline).render(Rect::new(0, row as u16, 100, 1), &mut buf);
        let mut col = 0;
        for span in &line.spans {
            for _ in 0..RSpan::raw(span.text.as_str()).width() {
                if col < 100 {
                    owners[row][col] = Some(span.style);
                }
                col += 1;
            }
        }
    }
    (buf, owners)
}

#[test]
fn a_run_is_a_purple_rule_the_command_the_header_and_the_output() {
    let lines = block_lines(PLAIN_BLOCK, 60);
    assert_eq!(texts(&lines)[1..], ["! echo hi", "exit 0", "hi", "there"]);
    let rule = &lines[0];
    assert_eq!(rule.kind, LineKind::Section);
    assert!(rule.text().starts_with("\u{2500}\u{2500} shell \u{2500}"), "{}", rule.text());
    assert_eq!(rule.text().chars().count(), 60);
    assert!(rule.spans.iter().all(|s| s.style == Style::Shell));
    assert_eq!(lines[1].spans[0].style, Style::Shell, "the command");
    assert_eq!(lines[2].spans[0].style, Style::Dim, "the exit header");
    assert_eq!((lines[3].spans[0].style, lines[4].spans[0].style), (Style::Plain, Style::Plain));
}

#[test]
fn only_a_masked_run_says_hidden_from_agent() {
    let plain = texts(&block_lines(PLAIN_BLOCK, 60));
    assert!(!plain.iter().any(|l| l.contains("hidden from agent")), "{plain:?}");

    let lines = masked_lines(PLAIN_BLOCK, 60);
    let texts = texts(&lines);
    assert_eq!(texts[1..], ["! echo hi", "exit 0", "hi", "there", "hidden from agent"]);
    assert_eq!(lines.last().unwrap().spans[0].style, Style::Shell);
    assert_eq!(lines.iter().filter(|l| l.text() == "hidden from agent").count(), 1);
}

#[test]
fn an_unmasked_output_that_ends_in_the_label_is_still_a_plain_shell_block() {
    // The mark is the kind of the block, not a line of its text.
    let lines = block_lines(&format!("{PLAIN_BLOCK}\nhidden from agent"), 60);
    assert_eq!(texts(&lines)[1..], ["! echo hi", "exit 0", "hi", "there", "hidden from agent"]);
    assert_eq!(lines.last().unwrap().spans[0].style, Style::Plain, "the line is output, not the label");
    // A masked block whose own output ends in the label shows it twice: once as output, once as the mark.
    let both = masked_lines(&format!("{PLAIN_BLOCK}\nhidden from agent"), 60);
    assert_eq!(both.iter().filter(|l| l.text() == "hidden from agent").count(), 2);
    assert_eq!(both[both.len() - 2].spans[0].style, Style::Plain);
    assert_eq!(both.last().unwrap().spans[0].style, Style::Shell);
}

#[test]
fn a_refusal_and_an_output_with_markup_print_as_they_are() {
    let lines = block_lines("refused: denied by permissions.deny: shell(echo*)", 60);
    assert_eq!(texts(&lines)[1..], ["refused: denied by permissions.deny: shell(echo*)"]);
    let lines = block_lines("! cat x\nexit 0\n# not a heading\n* not a list\n`tick`", 60);
    assert_eq!(texts(&lines)[1..], ["! cat x", "exit 0", "# not a heading", "* not a list", "`tick`"]);
}

#[test]
fn the_block_is_purple_at_truecolor_and_keeps_its_text_at_16_colours_and_without_colour() {
    let lines = masked_lines(PLAIN_BLOCK, 100);
    for depth in DEPTHS {
        let (buf, owners) = draw_lines(&lines, depth);
        for (row, line) in lines.iter().enumerate() {
            let shown: String = (0..100).map(|x| buf[(x, row as u16)].symbol().to_owned()).collect();
            assert_eq!(shown.trim_end(), line.text(), "{depth:?} row {row}");
        }
        let (fg, _, modifier) = palette::resolve(Style::Shell, depth);
        match depth {
            Depth::TrueColor => assert_eq!(fg, Some(Color::Rgb(0xd0, 0x70, 0xe8))),
            Depth::Ansi256 | Depth::Ansi16 => assert!(fg.is_some(), "{depth:?}"),
            Depth::None => {
                assert_eq!(fg, None);
                assert!(modifier.contains(Modifier::BOLD), "the mono modifier of the shell style");
            }
        }
        // The rule, the command and the label are drawn in the shell style; the output is not.
        for row in [0, 1, 5] {
            let at = owners[row].iter().position(Option::is_some).unwrap();
            assert_eq!(owners[row][at], Some(Style::Shell), "{depth:?} row {row}");
            assert_eq!(buf[(at as u16, row as u16)].fg, palette::style_at(Style::Shell, depth).fg.unwrap_or(Color::Reset));
        }
        assert_eq!(owners[3][0], Some(Style::Plain));
    }
}
