//! The colour rule (ADR 0007): each style draws its theme token at each colour depth; prose,
//! variables, operators and punctuation are never coloured; colours are named in `theme.rs`
//! only.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::text::{Line as RLine, Span as RSpan};
use ratatui::widgets::{Paragraph, Widget};
use teff_core::protocol::{Event, OutputStyle, PermissionMode, Role, TextKind, ToolStatus};

use super::*;
use crate::transcript::{Builder, Line, LineKind, Span, Style};
use crate::tui::app::App;
use crate::tui::git::GitState;
use crate::tui::theme::{self, DEPTHS, Depth, Token};
use crate::tui::welcome::{self, Welcome};
use crate::tui::{ShellInfo, palette, view};

const FINDING: &str = "Fixed in src/auth/refresh.ts:42 and `parse()`.\n\n\
```rust src/lib.rs\n#[derive(Debug)]\nstruct P { n: u8 }\nfn main() {\n    let s = \"hi\"; // note\n    let n = 42;\n    p.n = n;\n}\n```\n\n\
```python\ndef f(x):\n    return \"y\" + str(3)  # c\n```\n\n\
```bash\nls -la src/main.rs\n```\n\n\
> **warning** see [docs](https://example.com)\n\n- item with crates\\teff\\main.rs\n";

const OLD: &str = "fn a() {\n    let t = 15 * MINUTE;\n    issue(sub, ttl)\n}\n";
const NEW: &str = "fn a() {\n    let t = 15 * MINUTE;\n    issue(sub, family)\n    revoke(1);\n}\n";

fn transcript() -> Vec<Line> {
    let mut b = Builder::new(OutputStyle::Descriptive);
    b.set_width(100);
    let mut lines = Vec::new();
    for ev in [
        started("shop-api", Some("main"), PermissionMode::Manual),
        tool(
            "c1",
            Role::Worker,
            Some("T1"),
            "edit",
            "src/auth/refresh.rs",
        ),
        Event::Diff {
            path: "src/auth/refresh.rs".into(),
            old: OLD.into(),
            new: NEW.into(),
        },
        finished("c1", ToolStatus::Ok, Some("2 edits")),
        tool("c2", Role::Orchestrator, None, "read", "src/old.rs"),
        finished("c2", ToolStatus::Failed, Some("not found")),
        Event::Denied {
            action: "rm ../notes.txt".into(),
            reason: "outside project".into(),
        },
        status(Role::Reviewer, Some("T1"), "approved", "", None),
        text(TextKind::Reasoning, "thinking about src/a.rs", true),
        text(TextKind::Finding, FINDING, true),
        text(TextKind::Question, "Keep **both** files?", true),
        plan(2, "do things"),
        gate(teff_core::protocol::GateVerdict::Yes, 0.9),
        Event::Error {
            message: "boom".into(),
        },
    ] {
        lines.extend(b.push(&ev));
    }
    lines.push(Line::new(
        LineKind::Status,
        vec![
            Span::new("bold", Style::Bold),
            Span::new(" dim", Style::Dim),
            Span::new(" reverse", Style::Reverse),
            Span::new(" primary", Style::Primary),
            Span::new(" shell", Style::Shell),
        ],
    ));
    // the welcome box, the three mode lines, a running tool and the active agents
    lines.extend(welcome::lines(
        &Welcome {
            version: "1.0.0".into(),
            model: Some("p/m:free".into()),
            effort: Some("high".into()),
            cwd: "~/src".into(),
            git: Some(GitState {
                branch: "main".into(),
                ahead_behind: Some((1, 2)),
                changed: 3,
            }),
        },
        100,
    ));
    let mut app = App::new(&ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    });
    app.on_event(&tool("c9", Role::Orchestrator, None, "read", "src/lib.rs"));
    for (id, role) in [
        ("implementor-1", Role::Implementor),
        ("reviewer-1", Role::Reviewer),
        ("worker-1", Role::Worker),
        ("worker-2", Role::Worker),
    ] {
        app.on_event(&Event::SubagentStarted {
            agent: id.into(),
            role,
            task: None,
            session: None,
        });
    }
    app.on_event(&Event::SubagentStopped {
        agent: "reviewer-1".into(),
        ok: true,
        summary: "approved".into(),
    });
    app.on_event(&Event::SubagentStopped {
        agent: "worker-1".into(),
        ok: false,
        summary: "typecheck".into(),
    });
    app.on_event(&Event::SubagentStopped {
        agent: "worker-2".into(),
        ok: false,
        summary: "interrupted".into(),
    });
    for mode in [
        PermissionMode::Manual,
        PermissionMode::Auto,
        PermissionMode::Yolo,
    ] {
        app.on_event(&Event::ModeChanged { mode });
        lines.push(Line::new(LineKind::Status, view::mode_line(&app, 100)));
    }
    let now = Instant::now();
    for row in view::running_rows(&app, 100, now) {
        lines.push(Line::new(LineKind::Status, row));
    }
    for row in view::agent_rows(&app, 100, now) {
        lines.push(Line::new(LineKind::Status, row));
    }
    lines.extend(crate::tui::context_grid::lines(
        &super::context_grid::report(),
        100,
    ));
    lines
}

/// Draws one transcript line per row at `depth` and returns the buffer with, per cell, the
/// style of the span that produced it (`None` for padding).
fn render(lines: &[Line], depth: Depth) -> (Buffer, Vec<Vec<Option<Style>>>) {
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

fn reset(c: Option<Color>) -> Color {
    c.unwrap_or(Color::Reset)
}

#[test]
fn every_cell_draws_its_styles_tokens_at_every_depth() {
    let lines = transcript();
    for depth in DEPTHS {
        let (buf, owners) = render(&lines, depth);
        let mut coloured = 0;
        for (row, line) in lines.iter().enumerate() {
            for col in 0..100 {
                let cell = &buf[(col as u16, row as u16)];
                let Some(owner) = owners[row][col] else {
                    assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset));
                    continue;
                };
                let (fg, bg, _) = palette::resolve(owner, depth);
                assert_eq!(
                    (cell.fg, cell.bg),
                    (reset(fg), reset(bg)),
                    "{owner:?} at {depth:?}, {row},{col} in {:?}",
                    line.text()
                );
                if cell.fg != Color::Reset || cell.bg != Color::Reset {
                    coloured += 1;
                    assert!(palette::colored(owner), "{owner:?} drew a colour");
                }
            }
        }
        match depth {
            Depth::None => assert_eq!(coloured, 0, "NO_COLOR draws no colour"),
            _ => assert!(
                coloured > 100,
                "{depth:?} saw only {coloured} coloured cells"
            ),
        }
    }
}

#[test]
fn prose_variables_operators_and_punctuation_are_never_coloured() {
    let lines = transcript();
    let (buf, _) = render(&lines, Depth::TrueColor);
    let row_of = |needle: &str| {
        lines
            .iter()
            .position(|l| l.text().contains(needle))
            .unwrap_or_else(|| panic!("no row with {needle:?}"))
    };
    let col_of = |row: usize, needle: &str| {
        let text = lines[row].text();
        let byte = text.find(needle).unwrap();
        RSpan::raw(&text[..byte]).width()
    };
    let uncoloured = |row: usize, from: usize, text: &str| {
        for i in 0..RSpan::raw(text).width() {
            let cell = &buf[((from + i) as u16, row as u16)];
            assert_eq!(
                (cell.fg, cell.bg),
                (Color::Reset, Color::Reset),
                "{text:?} at {row},{}",
                from + i
            );
        }
    };
    // prose
    let prose = row_of("Fixed in");
    uncoloured(prose, 0, "Fixed in ");
    let q = row_of("Keep both");
    uncoloured(q, 0, &lines[q].text());
    // in `let s = "hi"; // note`: the variable, `=` and `;`
    let code = row_of("let s =");
    uncoloured(code, col_of(code, "s = "), "s = ");
    uncoloured(code, col_of(code, ";"), ";");
    // in `p.n = n;`: `p.` and ` = n;`
    let field = row_of("p.n = n");
    let at = col_of(field, "p.n");
    uncoloured(field, at, "p.");
    uncoloured(field, at + 3, " = n;");
}

/// The tokens only the full screen draws: its surfaces, its rule and the welcome logo.
const SCREEN_TOKENS: [Token; 12] = [
    Token::Ground,
    Token::Panel,
    Token::Raised,
    Token::Select,
    Token::Line,
    Token::LogoShade,
    Token::Logo1,
    Token::Logo2,
    Token::Logo3,
    Token::Logo4,
    Token::Logo5,
    Token::Logo6,
];

#[test]
fn the_walk_sees_every_token() {
    let lines = transcript();
    let (buf, _) = render(&lines, Depth::TrueColor);
    let mut seen = HashSet::new();
    for cell in &buf.content {
        for c in [cell.fg, cell.bg] {
            if let Color::Rgb(r, g, b) = c {
                seen.insert((r, g, b));
            }
        }
    }
    for token in theme::ALL {
        // the agent message shade is drawn by the view (`agent_message_text_sits_on_its_shade`)
        if token == Token::Text || token == Token::MsgAgentBg {
            continue;
        }
        // the surfaces, the line and the logo are drawn by the screen, not by the transcript
        if SCREEN_TOKENS.contains(&token) {
            continue;
        }
        assert!(
            seen.contains(&theme::rgb(token)),
            "{token:?} is not drawn anywhere"
        );
    }
}

#[test]
fn sixteen_colours_keep_only_keyword_string_and_comment_of_the_syntax() {
    use crate::transcript::Tok;
    let kept = [Tok::Keyword, Tok::String, Tok::Comment];
    for tok in [
        Tok::Keyword,
        Tok::String,
        Tok::Comment,
        Tok::Function,
        Tok::Type,
        Tok::Number,
        Tok::Attribute,
        Tok::Property,
    ] {
        let (fg, _, _) = palette::resolve(Style::Tok(tok), Depth::Ansi16);
        assert_eq!(fg.is_some(), kept.contains(&tok), "{tok:?}");
        if let Some(c) = fg {
            assert!(!matches!(c, Color::Rgb(..) | Color::Indexed(_)));
            assert_ne!(c, Color::Black, "no foreground disappears on black");
        }
        let (fg, _, _) = palette::resolve(Style::Tok(tok), Depth::Ansi256);
        assert!(matches!(fg, Some(Color::Indexed(_))));
    }
    // diff lines whose backgrounds round to black use ok and err for the text instead
    let (fg, bg, m) = palette::resolve(Style::AddedSpan(None), Depth::Ansi16);
    assert!(
        matches!(fg, Some(Color::Green | Color::LightGreen)),
        "{fg:?}"
    );
    assert_eq!(bg, None);
    assert!(m.contains(Modifier::REVERSED));
    // yolo stays black on red
    let (fg, bg, _) = palette::resolve(Style::ModeYolo, Depth::Ansi16);
    assert_eq!(fg, Some(Color::Black));
    assert!(matches!(bg, Some(Color::LightRed | Color::Red)));
}

#[test]
fn no_color_keeps_bold_dim_and_reverse_only() {
    let allowed = Modifier::BOLD | Modifier::DIM | Modifier::REVERSED | Modifier::UNDERLINED;
    for line in transcript() {
        for span in &line.spans {
            let s = palette::style_at(span.style, Depth::None);
            assert_eq!((s.fg, s.bg), (None, None), "{:?}", span.style);
            assert!(allowed.contains(s.add_modifier), "{:?}", span.style);
            let sgr = palette::sgr_at(span.style, Depth::None);
            assert!(
                !sgr.contains("38;") && !sgr.contains("48;") && !sgr.contains("[3"),
                "{sgr:?}"
            );
        }
    }
    let m = |s: Style| palette::style_at(s, Depth::None).add_modifier;
    assert!(m(Style::ModeYolo).contains(Modifier::REVERSED));
    assert!(m(Style::Dim).contains(Modifier::DIM));
    assert!(m(Style::AddedSpan(None)).contains(Modifier::REVERSED));
}

#[test]
fn the_printer_and_the_screen_share_one_map() {
    for depth in DEPTHS {
        for line in transcript() {
            for span in &line.spans {
                let (fg, bg, m) = palette::resolve(span.style, depth);
                let sgr = palette::sgr_at(span.style, depth);
                assert_eq!(sgr.is_empty(), fg.is_none() && bg.is_none() && m.is_empty());
                if let Some(c) = fg {
                    assert!(sgr.contains(&theme::sgr_color(c, true)), "{sgr:?}");
                }
                if let Some(c) = bg {
                    assert!(sgr.contains(&theme::sgr_color(c, false)), "{sgr:?}");
                }
            }
        }
    }
    assert_eq!(
        palette::sgr_at(Style::Path, Depth::TrueColor),
        "\x1b[38;2;31;213;240m"
    );
    assert_eq!(
        palette::sgr_at(Style::Path, Depth::Ansi256),
        "\x1b[38;5;45m"
    );
    assert_eq!(palette::sgr_at(Style::Path, Depth::None), "\x1b[4m");
    assert_eq!(palette::sgr_at(Style::Plain, Depth::TrueColor), "");
}

#[test]
fn the_256_colour_index_is_the_nearest_xterm_colour() {
    for (rgb, want) in [
        ((0xff, 0xff, 0xff), 231),
        ((0x1f, 0xd5, 0xf0), 45),
        ((0x00, 0x00, 0x00), 16),
        ((0x8a, 0x8a, 0x8a), 245),
    ] {
        assert_eq!(theme::nearest_256(rgb), want, "{rgb:?}");
    }
    // every token maps to a cube or grey index
    for token in theme::ALL {
        assert!(theme::nearest_256(theme::rgb(token)) >= 16);
    }
}

#[test]
fn the_depth_follows_the_environment() {
    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        }
    }
    assert_eq!(
        Depth::from_env(env(&[("COLORTERM", "truecolor")])),
        Depth::TrueColor
    );
    assert_eq!(
        Depth::from_env(env(&[("COLORTERM", "24bit")])),
        Depth::TrueColor
    );
    assert_eq!(
        Depth::from_env(env(&[("WT_SESSION", "x")])),
        Depth::TrueColor
    );
    assert_eq!(
        Depth::from_env(env(&[("TERM", "xterm-256color")])),
        Depth::Ansi256
    );
    assert_eq!(Depth::from_env(env(&[])), Depth::Ansi256);
    assert_eq!(Depth::from_env(env(&[("TERM", "xterm")])), Depth::Ansi16);
    assert_eq!(Depth::from_env(env(&[("TERM", "dumb")])), Depth::None);
    assert_eq!(
        Depth::from_env(env(&[("NO_COLOR", "1"), ("COLORTERM", "truecolor")])),
        Depth::None
    );
    assert_eq!(
        Depth::from_env(env(&[("NO_COLOR", ""), ("COLORTERM", "truecolor")])),
        Depth::TrueColor,
        "an empty NO_COLOR does not count"
    );
}

/// Reads every source file under `crates/teff/src` except the shell's tests.
fn sources(dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "tests") {
                continue;
            }
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push((
                path.display().to_string(),
                fs::read_to_string(&path).unwrap(),
            ));
        }
    }
}

#[test]
fn colours_are_named_in_the_theme_file_only() {
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    assert!(files.len() > 10);
    let colour = ["Color", "::"].concat();
    let mut theme_seen = false;
    for (name, body) in files {
        if name.ends_with("theme.rs") {
            theme_seen = true;
            continue;
        }
        // The exit printer encodes every colour as SGR, so it names them all.
        if name.ends_with("alt.rs") {
            continue;
        }
        assert!(!body.contains(colour.as_str()), "{colour} in {name}");
    }
    assert!(theme_seen);
}
