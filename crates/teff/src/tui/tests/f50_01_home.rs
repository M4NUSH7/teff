//! Frozen tests of the first screen, the wordmark, the grid of the conversation and the blocks that stand on a surface.

use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style as RStyle};
use ratatui::text::{Line as RLine, Text};
use ratatui::widgets::{Paragraph, Widget};
use teff_core::protocol::{AgentId, CommandInfo, Event, OutputStyle, RequestId, Role, TextKind, ToolStatus};
use unicode_width::UnicodeWidthStr;

use super::menu::config_menu;
use super::{app, finished, key, text, tool, turn_ended, turn_started, type_text};
use crate::transcript::{Builder, Line, LineKind, Span, Style};
use crate::tui::app::App;
use crate::tui::block::{Block, Gutter, UserState};
use crate::tui::blocks::{self, GUTTER, Store, ingest};
use crate::tui::copy::Copy;
use crate::tui::home::{self, GLYPHS};
use crate::tui::scroll::ScrollState;
use crate::tui::theme::{self, Depth, Token};
use crate::tui::welcome::{self, LOGO, Welcome};

const FACE: [Token; 6] = [Token::Logo1, Token::Logo2, Token::Logo3, Token::Logo4, Token::Logo5, Token::Logo6];

/// Whether module (`r`, `c`) of the wordmark is lit.
fn lit(r: usize, c: usize) -> bool {
    GLYPHS.get(r).and_then(|row| row.as_bytes().get(c)) == Some(&b'#')
}

/// The colour token of module (`r`, `c`) on the grid of 7 rows by 20 columns.
fn module(r: usize, c: usize) -> Option<Token> {
    if lit(r, c) {
        return Some(FACE[r]);
    }
    let up = r > 0 && lit(r - 1, c);
    let up_left = r > 0 && c > 0 && lit(r - 1, c - 1);
    (up || up_left).then_some(Token::LogoShade)
}

fn fg_of(token: Token) -> Color {
    theme::color_at(token, theme::depth(), true).unwrap_or(Color::Reset)
}

fn bg_of(token: Token) -> Color {
    theme::color_at(token, theme::depth(), false).unwrap_or(Color::Reset)
}

fn bg_of_module(token: Option<Token>) -> Color {
    token.map_or(Color::Reset, bg_of)
}

/// The rows drawn into a buffer `width` wide, line styles included.
fn paint(rows: &[RLine<'static>], width: u16) -> Buffer {
    let area = Rect::new(0, 0, width, rows.len() as u16);
    let mut buf = Buffer::empty(area);
    Paragraph::new(Text::from(rows.to_vec())).render(area, &mut buf);
    buf
}

fn cells_text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn row_text(row: &RLine<'static>) -> String {
    row.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// The column of the first letter or digit of `row`.
fn first_letter_col(row: &str) -> Option<usize> {
    let at = row.char_indices().find(|(_, c)| c.is_alphanumeric())?.0;
    Some(width_of(&row[..at]))
}

fn welcome_info() -> Welcome {
    Welcome {
        version: "0.3.1".into(),
        model: Some("anthropic/sonnet-5-5".into()),
        effort: None,
        cwd: "~/shop-api".into(),
        git: None,
    }
}

fn blank() -> Line {
    Line::new(LineKind::Status, Vec::new())
}

fn said(words: &str) -> Line {
    Line::new(LineKind::Finding, vec![Span::plain(words)])
}

/// An app of the full screen and the store its lines go to, the way the screen feeds them.
struct Rig {
    app: App,
    store: Store,
}

impl Rig {
    fn new(width: u16) -> Rig {
        let mut app = app();
        app.full = true;
        app.set_width(width);
        app.builder.enable_sink();
        Rig { app, store: Store::new() }
    }

    fn feed(&mut self, lines: Vec<Line>) {
        let sink = self.app.builder.enable_sink();
        ingest(&mut self.store, &sink, lines);
    }

    fn event(&mut self, ev: &Event) {
        let lines = self.app.on_event(ev);
        self.feed(lines);
    }

    fn say(&mut self, words: &str) {
        let out = self.app.submit(words.to_owned());
        self.feed(out.lines);
    }

    fn rows(&mut self, width: u16) -> Vec<String> {
        self.store.rows(width).iter().map(row_text).collect()
    }
}

/// A conversation with every kind of text: your message, prose, a tool call, an agent reply and a shell run.
fn conversation(width: u16) -> Rig {
    let mut rig = Rig::new(width);
    rig.say("hello user");
    rig.event(&text(TextKind::Finding, "plain prose words", true));
    rig.event(&turn_started());
    rig.event(&tool("c1", Role::Worker, None, "edit", "a.rs"));
    rig.event(&finished("c1", ToolStatus::Ok, None));
    rig.event(&text(TextKind::Finding, "agent words", true));
    rig.event(&turn_ended());
    rig.event(&text(TextKind::Shell, "! ls\nexit 0\nfile_one\n", true));
    rig
}

fn draw_home(app: &App, area: Rect, prompt_h: u16) -> (Buffer, home::HomeLayout) {
    let lay = home::layout(area, prompt_h).expect("the first screen fits");
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal.draw(|f| home::draw(f, app, &lay)).unwrap();
    (terminal.backend().buffer().clone(), lay)
}

/// Cells of `area` that carry a symbol or a background.
fn drawn_cells(buf: &Buffer, area: Rect) -> usize {
    let mut n = 0;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &buf[(x, y)];
            if cell.symbol() != " " || cell.bg != Color::Reset {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn glyphs_are_nineteen_by_six() {
    assert_eq!(GLYPHS.len(), 6);
    for row in GLYPHS {
        assert_eq!(row.chars().count(), 19, "{row:?}");
        assert!(row.chars().all(|c| c == '#' || c == '.'), "{row:?}");
    }
    assert_eq!(GLYPHS[0], ".#.........###..###");
    assert_eq!(GLYPHS[5], ".###.####..#....#..");
}

#[test]
fn face_falls_from_light_to_grey() {
    for (r, face) in FACE.iter().enumerate() {
        for c in 0..19 {
            if lit(r, c) {
                assert_eq!(home::cell(r, c), Some(*face), "module ({r}, {c})");
            }
        }
    }
}

#[test]
fn edge_sits_below_and_right() {
    assert_eq!(home::cell(6, 1), Some(Token::LogoShade));
    assert_eq!(home::cell(6, 4), Some(Token::LogoShade));
    assert_eq!(home::cell(5, 4), None);
    for r in 0..7 {
        for c in 0..20 {
            assert_eq!(home::cell(r, c), module(r, c), "module ({r}, {c})");
        }
    }
}

#[test]
fn large_logo_is_forty_by_seven() {
    let rows = home::logo(80, 24);
    assert_eq!(rows.len(), 7, "{rows:?}");
    for row in &rows {
        assert_eq!(width_of(&row_text(row)), 40, "{row:?}");
    }
    let buf = paint(&rows, 40);
    for r in 0..7u16 {
        for c in 0..20u16 {
            for x in [2 * c, 2 * c + 1] {
                let cell = &buf[(x, r)];
                assert_eq!(cell.symbol(), " ", "module ({r}, {c})");
                assert_eq!(cell.bg, bg_of_module(module(usize::from(r), usize::from(c))), "module ({r}, {c})");
            }
        }
    }
}

#[test]
fn small_logo_is_twenty_by_four() {
    let rows = home::logo(40, 16);
    assert_eq!(rows.len(), 4, "{rows:?}");
    for row in &rows {
        assert_eq!(width_of(&row_text(row)), 20, "{row:?}");
    }
    let buf = paint(&rows, 20);
    for k in 0..4usize {
        for c in 0..20usize {
            let cell = &buf[(c as u16, k as u16)];
            match (module(2 * k, c), module(2 * k + 1, c)) {
                (Some(up), Some(low)) => {
                    assert_eq!((cell.symbol(), cell.fg, cell.bg), ("\u{2580}", fg_of(up), bg_of(low)), "cell ({k}, {c})");
                }
                (Some(up), None) => {
                    assert_eq!((cell.symbol(), cell.fg), ("\u{2580}", fg_of(up)), "cell ({k}, {c})");
                }
                (None, Some(low)) => {
                    assert_eq!((cell.symbol(), cell.fg), ("\u{2584}", fg_of(low)), "cell ({k}, {c})");
                }
                (None, None) => assert_eq!(cell.symbol(), " ", "cell ({k}, {c})"),
            }
        }
    }
    assert!(home::logo(20, 16).is_empty(), "too narrow");
    assert!(home::logo(80, 10).is_empty(), "too low");
}

#[test]
fn no_colour_logo_is_plain_text() {
    let large = home::logo_at(80, 24, Depth::None);
    assert_eq!(large.len(), 7, "{large:?}");
    for (r, row) in large.iter().enumerate() {
        let want: String = (0..20).map(|c| if lit(r, c) { "\u{2588}\u{2588}" } else { "  " }).collect();
        assert_eq!(row_text(row), want, "large row {r}");
        assert_eq!(row.style, RStyle::default(), "large row {r}");
        assert!(row.spans.iter().all(|s| s.style == RStyle::default()), "large row {r}: {row:?}");
    }
    let small = home::logo_at(40, 16, Depth::None);
    assert_eq!(small.len(), 4, "{small:?}");
    for (k, row) in small.iter().enumerate() {
        let want: String = (0..20)
            .map(|c| match (lit(2 * k, c), lit(2 * k + 1, c)) {
                (true, true) => '\u{2588}',
                (true, false) => '\u{2580}',
                (false, true) => '\u{2584}',
                (false, false) => ' ',
            })
            .collect();
        assert_eq!(row_text(row), want, "small row {k}");
        assert_eq!(row.style, RStyle::default(), "small row {k}");
        assert!(row.spans.iter().all(|s| s.style == RStyle::default()), "small row {k}: {row:?}");
    }
}

#[test]
fn home_shows_until_the_first_turn() {
    let mut store = Store::new();
    assert!(home::shows(&app(), &store), "an empty store");
    store.push(Block::Welcome(welcome_info()));
    store.push(Block::Lines(vec![blank()]));
    assert!(home::shows(&app(), &store), "a fresh app with a welcome block");

    let mut said_store = Store::new();
    said_store.push(Block::Welcome(welcome_info()));
    said_store.push(Block::Lines(vec![said("hello")]));
    assert!(!home::shows(&app(), &said_store), "a line of text in the store");
    let mut user_store = Store::new();
    user_store.push(Block::User { text: "hello".into(), agent: None, state: UserState::Sent });
    assert!(!home::shows(&app(), &user_store), "a message in the store");

    let mut running = app();
    running.turn_running = true;
    assert!(!home::shows(&running, &store), "a running turn");
    let mut turned = app();
    turned.on_event(&turn_started());
    turned.on_event(&turn_ended());
    assert!(!home::shows(&turned, &store), "a turn has run");
    let mut asking = app();
    asking.on_event(&Event::ApprovalRequested {
        request: RequestId::from("q1"),
        call: None,
        action: "edit a.rs".into(),
        reason: "writes a file".into(),
    });
    assert!(!home::shows(&asking, &store), "an approval waits");
    let mut focused = app();
    focused.on_event(&Event::FocusAgent { agent: AgentId::from("worker-1") });
    assert!(!home::shows(&focused, &store), "an agent is followed");
}

#[test]
fn prompt_is_centred_and_at_most_76() {
    let wide = home::layout(Rect::new(0, 0, 160, 40), 4).expect("160 x 40 fits");
    assert_eq!(wide.prompt.width, 76);
    assert_eq!(wide.prompt.height, 4);
    assert_eq!(wide.prompt.x, (160 - 76) / 2);
    let narrow = home::layout(Rect::new(0, 0, 70, 40), 4).expect("70 x 40 fits");
    assert_eq!(narrow.prompt.width, 66);
    assert_eq!(narrow.prompt.x, (70 - 66) / 2);
}

#[test]
fn stack_is_centred_and_drops_the_logo_first() {
    let area = Rect::new(0, 0, 80, 40);
    let lay = home::layout(area, 4).expect("80 x 40 fits");
    assert_eq!(lay.logo.height, 7);
    assert_eq!(lay.prompt.y, lay.logo.bottom() + 2, "two blank rows between the logo and the prompt");
    let above = lay.logo.y - area.y;
    let below = area.bottom() - lay.foot.bottom().max(lay.note.bottom());
    assert!(above.abs_diff(below) <= 1, "above {above}, below {below}: {lay:?}");

    let low = home::layout(Rect::new(0, 0, 80, 15), 9).expect("the prompt alone fits in 80 x 15");
    assert_eq!(low.logo.height, 0, "{low:?}");
    assert_eq!(low.prompt.height, 9);
    assert!(low.prompt.width > 0, "{low:?}");
}

#[test]
fn layout_is_none_when_the_prompt_does_not_fit() {
    assert_eq!(home::layout(Rect::new(0, 0, 80, 4), 4), None);
    assert_eq!(home::layout(Rect::new(0, 0, 80, 5), 4), None);
}

#[test]
fn transcript_logo_is_three_rows() {
    assert_eq!(LOGO.len(), 3);
    for (k, row) in LOGO.iter().enumerate() {
        assert_eq!(width_of(row), 19, "row {k}: {row:?}");
        assert!(row.chars().all(|c| matches!(c, '\u{2588}' | '\u{2580}' | '\u{2584}' | ' ')), "row {k}: {row:?}");
        let want: String = (0..19)
            .map(|c| match (lit(2 * k, c), lit(2 * k + 1, c)) {
                (true, true) => '\u{2588}',
                (true, false) => '\u{2580}',
                (false, true) => '\u{2584}',
                (false, false) => ' ',
            })
            .collect();
        assert_eq!(*row, want, "row {k}");
    }
    let rows = welcome::lines(&welcome_info(), 80);
    let texts: Vec<String> = rows.iter().map(Line::text).collect();
    let first = texts.iter().position(|r| r.contains("Teff v0.3.1")).expect("the title row");
    let wants = ["Teff v0.3.1", "sonnet-5-5", "~/shop-api", "/help for commands"];
    let styles = [Style::LogoA, Style::LogoB, Style::LogoC];
    let col = |row: &str, word: &str| row.find(word).map(|at| width_of(&row[..at]));
    for (i, want) in wants.into_iter().enumerate() {
        let row = texts.get(first + i).unwrap_or_else(|| panic!("text row {i} is missing: {texts:?}"));
        assert!(row.contains(want), "text row {i}: {row:?}");
        assert_eq!(col(row, want), col(&texts[first], wants[0]), "the four text rows start in one column: {texts:?}");
    }
    for (i, style) in styles.iter().enumerate() {
        assert!(texts[first + i].contains(LOGO[i]), "logo row {i}: {:?}", texts[first + i]);
        assert!(rows[first + i].spans.iter().any(|s| s.text == LOGO[i] && s.style == *style), "logo row {i} style");
    }
    assert!(!texts[first + 3].contains(['\u{2588}', '\u{2580}', '\u{2584}']), "the fourth text row has no logo: {:?}", texts[first + 3]);
}

#[test]
fn logo_hides_under_an_open_list() {
    let area = Rect::new(0, 0, 80, 40);
    let shown = app();
    let (buf, lay) = draw_home(&shown, area, 4);
    assert!(drawn_cells(&buf, lay.logo) > 0, "the logo is drawn on the first screen");

    let mut listing = app();
    listing.on_event(&Event::CommandList { commands: vec![CommandInfo::new("new", "Start a new session")] });
    type_text(&mut listing, "/");
    let (buf, with_list) = draw_home(&listing, area, 4);
    assert_eq!(drawn_cells(&buf, with_list.logo), 0, "the logo is not drawn under the `/` list");
    assert_eq!(with_list, lay, "no rect moves while the list is open");

    let mut menu = app();
    menu.on_event(&config_menu(None, "0.6"));
    let (buf, with_menu) = draw_home(&menu, area, 4);
    assert_eq!(drawn_cells(&buf, with_menu.logo), 0, "the logo is not drawn under an overlay");
    assert_eq!(with_menu, lay, "no rect moves while an overlay is open");
}

#[test]
fn conversation_has_no_logo() {
    let mut rig = Rig::new(100);
    rig.store.push(Block::Welcome(welcome_info()));
    rig.say("hello there");
    let rows = rig.rows(100);
    assert!(rows.iter().any(|r| r.contains("hello there")), "{rows:?}");
    for row in &rows {
        assert!(!row.contains(['\u{2588}', '\u{2580}', '\u{2584}', '\u{256d}', '\u{2502}']), "a logo or a frame row: {row:?}");
        assert!(!row.contains("Teff"), "a welcome row: {row:?}");
    }
}

#[test]
fn every_text_starts_in_one_column() {
    let mut rig = conversation(100);
    let rows = rig.rows(100);
    for probe in ["hello user", "plain prose words", "a.rs", "agent words", "file_one"] {
        let row = rows.iter().find(|r| r.contains(probe)).unwrap_or_else(|| panic!("no row holds {probe:?}: {rows:?}"));
        assert_eq!(first_letter_col(row), Some(usize::from(GUTTER)), "{probe:?}: {row:?}");
    }
}

#[test]
fn one_blank_row_between_blocks() {
    let mut rig = Rig::new(100);
    rig.say("add a test");
    rig.event(&turn_started());
    rig.event(&tool("c1", Role::Worker, None, "edit", "a.rs"));
    rig.event(&finished("c1", ToolStatus::Ok, None));
    rig.event(&tool("c2", Role::Worker, None, "edit", "b.rs"));
    rig.event(&finished("c2", ToolStatus::Ok, None));
    rig.event(&text(TextKind::Finding, "All done here", true));
    rig.event(&turn_ended());
    let rows = rig.rows(100);
    let at = |probe: &str| rows.iter().position(|r| r.contains(probe)).unwrap_or_else(|| panic!("no row holds {probe:?}: {rows:?}"));
    let (user, first, second, reply) = (at("add a test"), at("a.rs"), at("b.rs"), at("All done here"));
    assert_eq!(second, first + 1, "no blank row between two tool calls: {rows:?}");
    assert_eq!(reply, second + 2, "one blank row between the calls and the reply: {rows:?}");
    assert!(rows[second + 1].trim().is_empty(), "{rows:?}");
    assert!(first > user, "{rows:?}");
    let bar = '\u{2503}';
    assert!(rows[user + 1..first].iter().all(|r| r.trim_matches(|c| c == ' ' || c == bar).is_empty()), "{rows:?}");
    assert!(rows[user + 1].starts_with(bar), "the padding row of your message keeps the bar: {rows:?}");
    assert_eq!(first - user - 1, 2, "the padding row of your message and one blank row: {rows:?}");
    let between = rig.store.rows(100)[user + 1..first].to_vec();
    let without_ground = between.iter().filter(|r| r.spans.iter().all(|s| s.style.bg.is_none())).count();
    assert_eq!(without_ground, 1, "one row without a ground between the blocks: {rows:?}");
}

#[test]
fn prose_stops_at_104() {
    let long = "word ".repeat(120);
    let mut builder = Builder::new(OutputStyle::Efficient);
    builder.set_width(200);
    builder.push(&tool("c1", Role::Worker, None, "edit", &"x".repeat(300)));
    let tool_lines = builder.push(&finished("c1", ToolStatus::Ok, None));
    let cases = [
        ("prose", Block::Markdown { src: long.clone(), kind: LineKind::Finding, gutter: Gutter::None }),
        ("agent text", Block::Markdown { src: long, kind: LineKind::Finding, gutter: Gutter::Orb }),
        ("tool row", Block::Lines(tool_lines)),
    ];
    for (name, block) in cases {
        let rows = blocks::layout(&block, 200);
        assert!(rows.len() > 1, "{name}: the long text wraps");
        for row in &rows {
            let shown = row_text(row);
            assert!(width_of(shown.trim_end()) <= 107, "{name}: 104 columns of text after the gutter: {shown:?}");
        }
        if name != "tool row" {
            let widest = rows.iter().map(|row| width_of(row_text(row).trim_end())).max();
            assert_eq!(widest, Some(107), "{name}: the text uses all 104 columns");
        }
    }
}

#[test]
fn user_block_is_raised_with_a_bar() {
    let rows = blocks::user_rows("one\ntwo", None, 80);
    assert_eq!(rows.len(), 4, "a padding row, two text rows, a padding row: {rows:?}");
    let buf = paint(&rows, 80);
    for y in 0..4u16 {
        for x in 0..80u16 {
            assert_eq!(buf[(x, y)].bg, bg_of(Token::Raised), "({x}, {y})");
        }
    }
    for (y, words) in [(1u16, "one"), (2, "two")] {
        let cells = cells_text(&buf, y);
        assert_eq!(buf[(0, y)].symbol(), "\u{2503}", "{cells:?}");
        assert_eq!(buf[(0, y)].fg, fg_of(Token::Path), "the bar is cyan");
        assert!(cells.chars().skip(usize::from(GUTTER)).collect::<String>().starts_with(words), "{cells:?}");
    }
    for y in [0u16, 3] {
        let cells = cells_text(&buf, y);
        assert_eq!(buf[(0, y)].symbol(), "\u{2503}", "the padding row keeps the bar: {cells:?}");
        assert_eq!(buf[(0, y)].fg, fg_of(Token::Path), "the bar of the padding row is cyan");
        assert!(cells.trim_start_matches('\u{2503}').trim().is_empty(), "a padding row: {cells:?}");
    }
}

#[test]
fn agent_message_names_the_agent() {
    let rows = blocks::user_rows("hi", Some("coder-1"), 80);
    let buf = paint(&rows, 80);
    let lines: Vec<String> = (0..buf.area.height).map(|y| cells_text(&buf, y)).collect();
    let name_row = lines.iter().position(|r| r.contains("coder-1")).unwrap_or_else(|| panic!("the agent is not named: {lines:?}"));
    let text_row = lines.iter().position(|r| r.contains("hi")).unwrap_or_else(|| panic!("no text row: {lines:?}"));
    assert!(name_row < text_row, "the name is on its own first row: {lines:?}");
    assert!(!lines[name_row].contains("hi"), "{lines:?}");
    let at = lines[name_row].find("coder-1").map(|b| width_of(&lines[name_row][..b])).unwrap_or(0) as u16;
    assert_eq!(buf[(at, name_row as u16)].fg, fg_of(Token::Dim), "the name is dim");
    assert_eq!(buf[(0, text_row as u16)].symbol(), "\u{2503}");
    assert_eq!(buf[(0, text_row as u16)].fg, fg_of(Token::Agent), "the bar is purple");
}

#[test]
fn no_colour_user_block_has_no_padding() {
    let rows = blocks::user_rows_at("one\ntwo", None, 80, Depth::None);
    assert_eq!(rows.len(), 2, "no padding rows without colour: {rows:?}");
    for (row, words) in rows.iter().zip(["one", "two"]) {
        let shown = row_text(row);
        assert!(shown.starts_with('\u{2503}'), "{shown:?}");
        assert!(shown.contains(words), "{shown:?}");
        assert_eq!(row.style.bg, None, "{row:?}");
        assert!(row.spans.iter().all(|s| s.style.bg.is_none()), "{row:?}");
    }
}

#[test]
fn shell_block_is_a_panel() {
    let block = Block::Shell { text: "! ls\nexit 0\nfile_one_with_a_long_name\n".into(), hidden: false };
    let rows = blocks::layout(&block, 80);
    assert!(rows.len() >= 4, "a padding row above and below the text rows: {rows:?}");
    let buf = paint(&rows, 80);
    let panel = bg_of(Token::Panel);
    let panel_width = |y: u16| (0..80u16).take_while(|x| buf[(*x, y)].bg == panel).count();
    let last = buf.area.height - 1;
    for y in 0..=last {
        assert_eq!(panel_width(y), 80, "row {y} reaches the edge: {:?}", cells_text(&buf, y));
        assert_eq!(buf[(0, y)].symbol(), "\u{2503}", "the bar of row {y}");
        assert_eq!(buf[(0, y)].fg, fg_of(Token::Shell), "the bar of row {y} is magenta");
    }
    for y in [0, last] {
        assert!(cells_text(&buf, y).trim_start_matches('\u{2503}').trim().is_empty(), "padding rows above and below");
    }
}

#[test]
fn plain_text_has_no_gutter() {
    let mut rig = conversation(100);
    let plain = rig.store.plain(100);
    for row in &plain {
        assert!(!row.contains(['\u{2503}', '\u{25cf}']), "a marker in {row:?}");
        assert!(!row.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c)), "an orb in {row:?}");
        assert!(row.is_empty() || !row.starts_with(' '), "a leading blank in {row:?}");
    }
    for words in ["hello user", "plain prose words", "agent words", "file_one"] {
        assert!(plain.iter().any(|r| r == words), "{words:?} as a row of its own: {plain:?}");
    }
    assert!(plain.iter().any(|r| r.contains("a.rs")), "{plain:?}");

    let count = plain.len();
    let mut store = std::mem::take(&mut rig.store);
    let mut scroll = ScrollState::default();
    let mut copy = Copy::default();
    let mut clips: Vec<String> = Vec::new();
    let mut clip = |t: &str| {
        clips.push(t.to_owned());
        Ok(())
    };
    copy.open(count - 1);
    copy.on_key(key(KeyCode::Char('v')), &mut store, 100, 60, &mut scroll, &mut clip);
    for _ in 1..count {
        copy.on_key(key(KeyCode::Up), &mut store, 100, 60, &mut scroll, &mut clip);
    }
    copy.on_key(key(KeyCode::Char('y')), &mut store, 100, 60, &mut scroll, &mut clip);
    assert_eq!(clips.len(), 1, "one copy");
    for row in clips[0].lines() {
        assert!(!row.contains(['\u{2503}', '\u{25cf}']), "a marker in the copied {row:?}");
        assert!(row.is_empty() || !row.starts_with(' '), "a leading blank in the copied {row:?}");
    }
    assert!(clips[0].contains("hello user") && clips[0].contains("file_one"), "{:?}", clips[0]);
}
