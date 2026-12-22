use super::h43::H43;
use super::{started, text, turn_ended, turn_started};
use crate::transcript::{Builder, Style};
use crate::tui::{ShellInfo, app::App, markdown, orb};
use teff_core::protocol::{Event, OutputStyle, PermissionMode, TextKind};

const MESSAGE: &str = "A **finding**.\n\n```rust src/main.rs\n// note\nfn main() {\n    let message = \"hello\";\n}\n```\n\nThe end.\n";

#[test]
fn transcript_streams_before_done_and_matches_finished_markdown() {
    for size in [1, 7, 64] {
        let mut builder = Builder::new(OutputStyle::Efficient);
        let mut actual = Vec::new();
        let mut code_before_done = false;
        for chunk in MESSAGE.as_bytes().chunks(size) {
            let lines = builder.push(&text(
                TextKind::Finding,
                std::str::from_utf8(chunk).unwrap(),
                false,
            ));
            code_before_done |= lines.iter().any(|line| line.text().contains("fn main"));
            actual.extend(lines.into_iter().map(|line| line.spans));
        }
        actual.extend(
            builder
                .push(&text(TextKind::Finding, "", true))
                .into_iter()
                .map(|line| line.spans),
        );
        assert!(code_before_done);
        assert_eq!(actual, markdown::render_at(MESSAGE, 80), "chunks of {size}");
        assert!(builder.open_line().is_none());
    }
}

#[test]
fn open_line_is_coloured_and_closing_delimiters_never_enter_code() {
    let mut builder = Builder::new(OutputStyle::Efficient);
    builder.push(&text(TextKind::Finding, "```rust\nlet text = \"hel", false));
    let line = builder.open_line().unwrap();
    assert_eq!(line.text(), "│ let text = \"hel");
    assert!(line.spans.iter().any(|s| matches!(s.style, Style::Tok(_))));
    let output = builder.push(&text(TextKind::Finding, "lo\";\n```\n", false));
    assert!(output.iter().any(|l| l.text().contains("hello")));
    assert!(builder.open_line().is_none());
    assert!(!output.iter().any(|l| l.text().contains("```")));
}

#[test]
fn unfinished_fences_bare_fences_tildes_and_unicode_keep_their_lines() {
    for source in [
        "```ruby\nreturn \"hi\"",
        "~~~python\nreturn 3\n~~~",
        "```\nuncoloured\n```",
        "```\n```",
        "```rust\n```",
        "```\nline\n\n\n```",
        "```\n```\n\nwords",
        "words\n\n```rust\n// café\nlet x = 1;\n```\n\nend",
        "````text\n```\n````\n",
        "```ruby\nreturn 1\n   ```\n",
    ] {
        let mut builder = Builder::new(OutputStyle::Efficient);
        let mut actual = Vec::new();
        for ch in source.chars() {
            actual.extend(
                builder
                    .push(&text(TextKind::Finding, &ch.to_string(), false))
                    .into_iter()
                    .map(|line| line.spans),
            );
        }
        actual.extend(
            builder
                .push(&text(TextKind::Finding, "", true))
                .into_iter()
                .map(|line| line.spans),
        );
        assert_eq!(actual, markdown::render_at(source, 80), "{source:?}");
    }
}

#[test]
fn list_fences_follow_the_fix_round_streaming_amendment() {
    let source = "1. Do X:\n   ```bash\n   echo hi\n   ```\n";
    let documented = "1. Do X:\n\n```bash\n   echo hi\n```\n";
    let mut builder = Builder::new(OutputStyle::Efficient);
    let mut actual = Vec::new();
    for ch in source.chars() {
        actual.extend(
            builder
                .push(&text(TextKind::Finding, &ch.to_string(), false))
                .into_iter()
                .map(|line| line.spans),
        );
    }
    actual.extend(
        builder
            .push(&text(TextKind::Finding, "", true))
            .into_iter()
            .map(|line| line.spans),
    );
    assert_eq!(actual, markdown::render_at(documented, 80));
    assert_ne!(actual, markdown::render_at(source, 80));
}

fn shell() -> ShellInfo {
    ShellInfo {
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
    }
}

#[test]
fn streamed_message_has_one_leading_blank_and_one_first_line_orb_in_test_backend() {
    let mut app = App::new(&shell());
    let mut screen = H43::with_info(80, 20, &shell());
    screen.app.full = true;
    for ev in [started("fixture", None, PermissionMode::Manual), turn_started()] {
        app.on_event(&ev);
        screen.event(&ev);
    }
    let status = Event::Status {
        role: teff_core::protocol::Role::Orchestrator,
        task: None,
        verb: "reading".into(),
        target: "a.rs".into(),
        reason: None,
    };
    screen.event(&status);
    let mut lines = app.on_event(&status);
    for chunk in [
        "```rust\n",
        "fn main() {\n",
        "    let x = 1;\n",
        "}\n",
        "```\n",
    ] {
        let ev = text(TextKind::Finding, chunk, false);
        screen.event(&ev);
        lines.extend(app.on_event(&ev));
    }
    let end = text(TextKind::Finding, "", true);
    screen.event(&end);
    lines.extend(app.on_event(&end));
    let orb_text: String = orb::still().iter().map(|span| span.text.as_str()).collect();
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.text().starts_with(&orb_text))
            .count(),
        1
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.agent.is_none() && line.spans.is_empty())
            .count(),
        1
    );
    screen.draw();
    let shown = screen.rows();
    assert_eq!(
        shown
            .iter()
            .filter(|row| row.trim_start().starts_with(orb_text.trim()))
            .count(),
        1,
        "{shown:#?}"
    );
    let orb_at = shown.iter().position(|row| row.trim_start().starts_with(orb_text.trim())).unwrap();
    assert_eq!(shown[orb_at - 1], "", "one blank row above the message: {shown:#?}");
    assert!(shown[orb_at - 2].contains("reading a.rs"), "{shown:#?}");
    app.on_event(&turn_ended());
    app.on_event(&turn_started());
    let next = app.on_event(&text(TextKind::Finding, "next message", true));
    assert!(next.iter().any(|line| line.text().starts_with(&orb_text)));
}
