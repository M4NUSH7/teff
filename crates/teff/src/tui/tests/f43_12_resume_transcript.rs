//! Frozen tests of the resume replay: a stored conversation becomes blocks, with no width in them.

use std::path::PathBuf;

use serde_json::json;
use teff_core::facts::codec::to_blocks;
use teff_provider::Part;
use teff_store::Db;
use teff_store::rows::{self, Message, Session, ToolCall};
use tempfile::TempDir;

use crate::transcript::{Line, LineKind, Style};
use crate::tui::block::{Block, Gutter};
use crate::tui::blocks::Store;
use crate::tui::replay;

/// A project folder holding a `teff.db` with the session `s1`.
struct Project {
    dir: TempDir,
    db: Db,
}

impl Project {
    fn new() -> Project {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("teff.db")).unwrap();
        db.write(|tx| {
            rows::insert_session(
                tx,
                &Session {
                    id: "s1".into(),
                    parent_id: None,
                    role: "orchestrator".into(),
                    agent_name: None,
                    provider: None,
                    model: None,
                    title: None,
                    mode: "manual".into(),
                    output_style: "efficient".into(),
                    created_at: 1000,
                    updated_at: 1000,
                    ended_at: None,
                    handoff_from: None,
                    handoff_doc: None,
                },
            )
        })
        .unwrap();
        Project { dir, db }
    }

    /// One message of `s1`; `seq` orders it.
    fn message(&self, seq: i64, role: &str, content: Option<&str>, blocks: Option<String>) {
        let message = Message {
            id: format!("m{seq}"),
            session_id: "s1".into(),
            turn: 1,
            seq,
            role: role.into(),
            content: content.map(str::to_owned),
            blocks,
            tokens: None,
            created_at: 1000 + seq,
        };
        self.db.write(move |tx| rows::insert_message(tx, &message)).unwrap();
    }

    fn user(&self, seq: i64, text: &str) {
        self.message(seq, "user", Some(text), None);
    }

    fn assistant(&self, seq: i64, parts: &[Part]) {
        self.message(seq, "assistant", None, Some(to_blocks(parts)));
    }

    /// A stored call of the tool `edit` with `status`, owned by message `m{seq}`.
    fn call(&self, id: &str, seq: i64, status: &str) {
        let call = ToolCall {
            id: id.into(),
            session_id: "s1".into(),
            message_id: Some(format!("m{seq}")),
            turn: 1,
            tool: "edit".into(),
            server: None,
            input: "{}".into(),
            output: None,
            blob: None,
            status: status.into(),
            approval: None,
            exit_code: None,
            duration_ms: None,
            created_at: 2000,
        };
        self.db.write(move |tx| rows::insert_tool_call(tx, &call)).unwrap();
    }

    /// Closes the store, then loads `session` from it.
    fn load(self, session: &str) -> Result<Vec<Block>, String> {
        let Project { dir, db } = self;
        drop(db);
        let path: PathBuf = dir.path().join("teff.db");
        replay::load(&path, session, dir.path())
    }
}

fn text_part(text: &str) -> Part {
    Part::Text(text.into())
}

fn call_part(id: &str, path: &str) -> Part {
    Part::ToolCall { id: id.into(), name: "edit".into(), args: json!({ "path": path }) }
}

fn texts(lines: &[Line]) -> Vec<String> {
    lines.iter().map(Line::text).collect()
}

fn lines_of(block: &Block) -> Vec<String> {
    match block {
        Block::Lines(lines) => texts(lines),
        other => panic!("not a Lines block: {other:?}"),
    }
}

/// One entry per block: the text of its lines, or its markdown source and gutter.
fn dump(blocks: &[Block]) -> Vec<String> {
    blocks
        .iter()
        .map(|block| match block {
            Block::Lines(lines) => texts(lines).join("|"),
            Block::Markdown { src, gutter, .. } => format!("md {gutter:?} {src}"),
            other => format!("{other:?}"),
        })
        .collect()
}

/// The text of a user block.
fn user_of(block: &Block) -> &str {
    match block {
        Block::User { text, agent: None, .. } => text,
        other => panic!("not a user block: {other:?}"),
    }
}

/// The first line of the `Lines` blocks whose text contains `needle`.
fn find_line(blocks: &[Block], needle: &str) -> Option<Line> {
    blocks.iter().find_map(|block| match block {
        Block::Lines(lines) => lines.iter().find(|l| l.text().contains(needle)).cloned(),
        _ => None,
    })
}

#[test]
fn empty_session_gives_no_blocks() {
    let blocks = Project::new().load("s1").unwrap();
    assert!(blocks.is_empty(), "{:?}", dump(&blocks));
}

#[test]
fn unknown_session_is_an_error_or_empty() {
    let project = Project::new();
    project.user(1, "add tokens");
    let blocks = project.load("no-such-session").unwrap();
    assert!(blocks.is_empty(), "{:?}", dump(&blocks));
}

#[test]
fn user_text_becomes_a_user_block() {
    let project = Project::new();
    project.user(1, "add tokens");
    let blocks = project.load("s1").unwrap();
    assert_eq!(blocks.len(), 2, "{:?}", dump(&blocks));
    assert_eq!(user_of(&blocks[0]), "add tokens");
    assert_eq!(lines_of(&blocks[1]), [""], "an empty line follows");
}

#[test]
fn multi_line_user_text_keeps_its_lines() {
    let project = Project::new();
    project.user(1, "first line\nsecond line");
    let blocks = project.load("s1").unwrap();
    assert_eq!(blocks.len(), 2, "{:?}", dump(&blocks));
    assert_eq!(user_of(&blocks[0]), "first line\nsecond line");
}

#[test]
fn one_empty_line_stands_on_each_side_of_a_user_message() {
    let project = Project::new();
    project.user(1, "first");
    project.user(2, "second");
    project.assistant(3, &[call_part("call1", "src/a.rs")]);
    project.user(4, "third");
    project.assistant(5, &[text_part("done")]);
    let shape: Vec<String> = project
        .load("s1")
        .unwrap()
        .iter()
        .map(|block| match block {
            Block::User { text, .. } => format!("user {text}"),
            Block::Markdown { src, .. } => format!("text {src}"),
            other => lines_of(other).join("|"),
        })
        .collect();
    let want = ["user first", "", "user second", "", "\u{25cf} Edit(src/a.rs)", "", "user third", "", "text done"];
    assert_eq!(shape, want);
}

#[test]
fn assistant_text_is_markdown_with_the_orb() {
    let project = Project::new();
    project.user(1, "go");
    project.assistant(2, &[text_part("one"), text_part("two")]);
    project.user(3, "again");
    project.assistant(4, &[text_part("three")]);
    let blocks = project.load("s1").unwrap();
    let markdown: Vec<(String, Gutter, LineKind)> = blocks
        .iter()
        .filter_map(|block| match block {
            Block::Markdown { src, kind, gutter } => Some((src.clone(), *gutter, *kind)),
            _ => None,
        })
        .collect();
    let want = [("one", Gutter::Orb), ("two", Gutter::Blank), ("three", Gutter::Orb)];
    assert_eq!(markdown.len(), want.len(), "{:?}", dump(&blocks));
    for ((src, gutter, kind), (want_src, want_gutter)) in markdown.iter().zip(want) {
        assert_eq!(src, want_src);
        assert_eq!(*gutter, want_gutter, "{src}");
        assert_eq!(*kind, LineKind::Finding, "{src}");
    }
}

#[test]
fn tool_call_is_one_head_line() {
    let cases = [
        (Some("ok"), Style::Ok),
        (Some("denied"), Style::Warn),
        (Some("cancelled"), Style::Warn),
        (Some("failed"), Style::Err),
        (None, Style::Ok),
    ];
    for (status, dot) in cases {
        let project = Project::new();
        project.user(1, "edit it");
        project.assistant(2, &[call_part("call1", "src/a.rs")]);
        if let Some(status) = status {
            project.call("call1", 2, status);
        }
        let blocks = project.load("s1").unwrap();
        let head = find_line(&blocks, "Edit(").unwrap_or_else(|| panic!("{status:?}: no head line in {:?}", dump(&blocks)));
        assert_eq!(head.text(), "\u{25cf} Edit(src/a.rs)", "{status:?}");
        assert_eq!(head.spans[0].text, "\u{25cf}", "{status:?}");
        assert_eq!(head.spans[0].style, dot, "{status:?}: the dot colour");
        let heads = dump(&blocks).iter().filter(|d| d.contains("Edit(")).count();
        assert_eq!(heads, 1, "{status:?}: one head line");
    }
}

#[test]
fn tool_results_and_system_are_skipped() {
    let with = Project::new();
    let without = Project::new();
    for project in [&with, &without] {
        project.user(1, "go");
        project.assistant(3, &[text_part("done")]);
    }
    with.message(0, "system", Some("SYSTEM-PROMPT"), None);
    let result = Part::ToolResult { id: "call1".into(), content: "SECRET-RESULT".into(), is_error: false };
    with.message(2, "tool", Some("SECRET-RESULT"), Some(to_blocks(&[result])));
    let with = with.load("s1").unwrap();
    let without = without.load("s1").unwrap();
    assert_eq!(dump(&with), dump(&without));
    assert!(!dump(&with).iter().any(|d| d.contains("SYSTEM-PROMPT") || d.contains("SECRET-RESULT")), "{:?}", dump(&with));
}

#[test]
fn undecodable_message_gives_a_note() {
    let project = Project::new();
    project.message(1, "assistant", None, Some("{this is not json".into()));
    project.user(2, "after");
    let blocks = project.load("s1").unwrap();
    let note = find_line(&blocks, "[message m1 could not be read]").unwrap_or_else(|| panic!("no note in {:?}", dump(&blocks)));
    assert_eq!(note.text(), "[message m1 could not be read]");
    assert!(blocks.iter().any(|b| matches!(b, Block::User { text, .. } if text == "after")), "the next message still loads: {:?}", dump(&blocks));
}

#[test]
fn long_history_is_capped() {
    let project = Project::new();
    let db = &project.db;
    db.write(|tx| {
        for seq in 1..=600i64 {
            rows::insert_message(
                tx,
                &Message {
                    id: format!("m{seq}"),
                    session_id: "s1".into(),
                    turn: 1,
                    seq,
                    role: "user".into(),
                    content: Some(format!("q{seq}")),
                    blocks: None,
                    tokens: None,
                    created_at: 1000 + seq,
                },
            )?;
        }
        Ok(())
    })
    .unwrap();
    let blocks = project.load("s1").unwrap();
    assert!(blocks.len() <= 501, "at most 500 blocks and the row that says what is left out: {}", blocks.len());
    let users: Vec<&str> = blocks
        .iter()
        .filter_map(|block| match block {
            Block::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(users.last(), Some(&"q600"), "the newest message is kept");
    assert!(!users.contains(&"q1"), "the oldest is left out");
    let row = dump(&blocks[..1]).concat();
    let digits: String = row.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
    let said: usize = digits.parse().unwrap_or_else(|_| panic!("the first row says how many are left out: {row}"));
    let missing = 600 - users.len();
    assert!((missing..=2 * missing + 1).contains(&said), "{said} older ones for {missing} messages left out: {row}");
}

#[test]
fn replay_blocks_lay_out_at_four_widths() {
    let project = Project::new();
    project.user(1, "add tokens to the refresh path");
    let long = "a sentence that keeps going so that the layout has to wrap it at every width ".repeat(6);
    project.assistant(2, &[text_part(&long), call_part("call1", "src/auth/refresh.ts")]);
    project.call("call1", 2, "ok");
    let blocks = project.load("s1").unwrap();
    assert!(blocks.len() >= 3, "{:?}", dump(&blocks));
    let mut store = Store::new();
    for block in blocks {
        store.push(block);
    }
    for width in [60u16, 80, 120, 200] {
        let plain = store.plain(width);
        assert!(plain.iter().any(|r| r.contains("add tokens")), "{width}: the user line is laid out");
        assert!(plain.iter().any(|r| r.contains("Edit(src/auth/refresh.ts)")), "{width}: the tool line is laid out");
        for row in store.rows(width) {
            assert!(row.width() <= usize::from(width), "{width}: a row is {} wide", row.width());
        }
    }
}
