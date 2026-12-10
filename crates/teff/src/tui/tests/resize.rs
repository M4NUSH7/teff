//! A resize settles, then the screen is cleared and redrawn once at the new size, the transcript tail re-wrapped (`general.resize_settle_ms`).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use teff_core::protocol::{CommandInfo, Event, OutputStyle, PermissionMode, channel};
use tokio::sync::mpsc;

use super::*;
use crate::tui::{Screen, ShellInfo, drive};

/// A test backend that counts the cells drawn and the erases of the visible screen (cursor to the origin, erase below; never erase-all).
struct Counting {
    inner: TestBackend,
    cells: usize,
    clears: usize,
}

impl Backend for Counting {
    type Error = <TestBackend as Backend>::Error;
    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let cells: Vec<(u16, u16, &Cell)> = content.collect();
        self.cells += cells.len();
        self.inner.draw(cells.into_iter())
    }
    fn append_lines(&mut self, n: u16) -> Result<(), Self::Error> {
        self.inner.append_lines(n)
    }
    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.inner.hide_cursor()
    }
    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.inner.show_cursor()
    }
    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.inner.get_cursor_position()
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, p: P) -> Result<(), Self::Error> {
        self.inner.set_cursor_position(p)
    }
    fn clear(&mut self) -> Result<(), Self::Error> {
        self.inner.clear()
    }
    fn clear_region(&mut self, t: ClearType) -> Result<(), Self::Error> {
        if matches!(t, ClearType::AfterCursor) {
            self.clears += 1;
        }
        self.inner.clear_region(t)
    }
    fn size(&self) -> Result<Size, Self::Error> {
        self.inner.size()
    }
    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.inner.window_size()
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.inner.flush()
    }
}

fn info(settle: u64) -> ShellInfo {
    ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: settle,
    }
}

fn commit(subject: &str) -> Event {
    Event::Commit {
        subject: subject.into(),
        branch: "b".into(),
        sha: "abc1234".into(),
    }
}

/// What a scripted session saw: the counters before the burst, inside the settle window and
/// after it, and the final screen rows.
struct Seen {
    before: (usize, usize),
    during: (usize, usize),
    during_rows: Vec<String>,
    after: (usize, usize),
    rows: Vec<String>,
}

/// The terminal narrowing (each size is one resize); the test backend keeps its cells in one
/// flat buffer, so a width change moves every row but the first.
/// Every size stays at or above the 60x15 floor, so the full frame is drawn at each.
const NARROW: [(u16, u16); 4] = [(78, 20), (76, 20), (74, 20), (72, 20)];
/// The terminal getting shorter only: no row moves, so lines already on screen stay where they were.
const SHORTER: [(u16, u16); 4] = [(80, 19), (80, 18), (80, 17), (80, 16)];

/// Runs a session on an 80x20 screen: `early` commits shown before anything moves, a burst of
/// resizes (each one `gap_ms` apart, through `sizes`), `lines` engine commits sent
/// mid-burst, then a wait past the settle time.
async fn session(sizes: [(u16, u16); 4], settle: u64, gap_ms: u64, early: &[&str], lines: &[&str]) -> Seen {
    let counting = Counting {
        inner: TestBackend::new(80, 20),
        cells: 0,
        clears: 0,
    };
    let mut screen = Screen::new(counting).unwrap();
    let handle = Rc::clone(&screen.backend.0);
    let (front, engine) = channel(16);
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let count = |h: &Rc<RefCell<Counting>>| {
        let b = h.borrow();
        (b.cells, b.clears)
    };
    let seen = Rc::new(RefCell::new(None));
    let out = Rc::clone(&seen);
    let h = Rc::clone(&handle);
    let owned: Vec<String> = lines.iter().map(|s| (*s).to_owned()).collect();
    let first: Vec<String> = early.iter().map(|s| (*s).to_owned()).collect();
    let play = async move {
        let events = engine.events;
        let mut ops = engine.ops;
        events.send(started("p", None, PermissionMode::Manual)).await.unwrap();
        for line in &first {
            events.send(commit(line)).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        let before = count(&h);
        for (i, (w, rows)) in sizes.into_iter().enumerate() {
            h.borrow_mut().inner.resize(w, rows);
            keys_tx.send(CtEvent::Resize(w, rows)).unwrap();
            if i == 0 {
                // The driver reads keys in order, so once it has sent this prompt it has acted on
                // the resize; no engine line is sent before that, whichever ready channel wins.
                for key in [KeyCode::Char('x'), KeyCode::Enter] {
                    keys_tx.send(CtEvent::Key(KeyEvent::new(key, KeyModifiers::NONE))).unwrap();
                }
                ops.recv().await.expect("the driver acted on the resize and sent the prompt");
            }
            if let Some(line) = owned.get(i) {
                events.send(commit(line)).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(gap_ms)).await;
        }
        // inside the settle window: the burst is over but the time has not passed
        tokio::time::sleep(Duration::from_millis(gap_ms)).await;
        let during = count(&h);
        let during_rows = screen_rows(&h.borrow().inner);
        tokio::time::sleep(Duration::from_millis(settle + 400)).await;
        let after = count(&h);
        let rows = screen_rows(&h.borrow().inner);
        *out.borrow_mut() = Some(Seen {
            before,
            during,
            during_rows,
            after,
            rows,
        });
        events.send(Event::SessionEnded).await.unwrap();
        drop(ops);
    };
    let run = async {
        let (result, ()) = tokio::join!(drive(&mut screen, front, info(settle), keys), play);
        result.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("the session ends");
    Rc::try_unwrap(seen).ok().unwrap().into_inner().unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn a_burst_of_resizes_draws_nothing_then_redraws_the_viewport_once() {
    let seen = session(NARROW, 300, 40, &[], &[]).await;
    assert_eq!(seen.during, seen.before, "nothing drawn or cleared while the size moves");
    assert_eq!(seen.after.1, seen.before.1 + 1, "one clear of the visible screen when the size settles");
    assert!(seen.after.0 > seen.during.0, "a redraw followed");
    assert!(seen.rows.iter().any(|r| r.starts_with('\u{256d}')), "the frame is drawn: {:?}", seen.rows);
    let tops = seen.rows.iter().filter(|r| r.starts_with('\u{256d}')).count();
    assert_eq!(tops, 1, "one input frame, no repeated border: {:?}", seen.rows);
    assert!(seen.rows[seen.rows.len() - 4].starts_with('\u{256d}'), "the frame is on the last rows: {:?}", seen.rows);
}

#[tokio::test(flavor = "current_thread")]
async fn the_settle_redraw_keeps_the_transcript_tail_on_screen() {
    let seen = session(SHORTER, 300, 40, &["early line"], &[]).await;
    let flat = |rows: &[String]| rows.concat().replace(' ', "");
    assert!(flat(&seen.during_rows).contains("earlyline"), "shown while the size moves: {:?}", seen.during_rows);
    assert!(flat(&seen.rows).contains("earlyline"), "redrawn after the settle: {:?}", seen.rows);
    assert!(seen.rows[0].contains("early line"), "the stream starts on the first row: {:?}", seen.rows);
    assert_eq!(seen.after.1, seen.before.1 + 1, "cleared once, at the settle, and nowhere else");
}

#[tokio::test(flavor = "current_thread")]
async fn engine_lines_during_the_settle_window_appear_after_the_refresh_in_order() {
    let seen = session(NARROW, 300, 40, &[], &["commit one", "commit two"]).await;
    assert!(
        !seen.during_rows.iter().any(|r| r.contains("commit")),
        "held while the size moves: {:?}",
        seen.during_rows
    );
    let at = |t: &str| seen.rows.iter().position(|r| r.contains(t));
    let (one, two) = (at("commit one"), at("commit two"));
    assert!(one.is_some() && two.is_some(), "both lines shown: {:?}", seen.rows);
    assert!(one < two, "in order: {:?}", seen.rows);
    assert_eq!(seen.after.1, seen.before.1 + 1, "one clear at the settle");
}

#[tokio::test(flavor = "current_thread")]
async fn a_fresh_screen_during_the_settle_window_keeps_the_held_lines() {
    let mut screen = Screen::new(Counting { inner: TestBackend::new(80, 20), cells: 0, clears: 0 }).unwrap();
    let handle = Rc::clone(&screen.backend.0);
    let (front, engine) = channel(16);
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let out = Rc::new(RefCell::new((Vec::new(), 0)));
    let seen = Rc::clone(&out);
    let play = async move {
        let events = engine.events;
        let mut ops = engine.ops;
        events.send(started("p", None, PermissionMode::Manual)).await.unwrap();
        let clear = CommandInfo { name: "clear".into(), summary: String::new(), args: Vec::new(), ..CommandInfo::default() };
        events.send(Event::CommandList { commands: vec![clear] }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        handle.borrow_mut().inner.resize(78, 20);
        keys_tx.send(CtEvent::Resize(78, 20)).unwrap();
        for key in "/clear".chars().map(KeyCode::Char).chain([KeyCode::Enter]) {
            keys_tx.send(CtEvent::Key(KeyEvent::new(key, KeyModifiers::NONE))).unwrap();
        }
        ops.recv().await.expect("the driver sent /clear");
        // a line finished inside the window, then the new session that clears the screen
        events.send(commit("held one")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        events.send(started("p", None, PermissionMode::Manual)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300 + 400)).await;
        *seen.borrow_mut() = (screen_rows(&handle.borrow().inner), handle.borrow().clears);
        events.send(Event::SessionEnded).await.unwrap();
        drop(ops);
    };
    let run = async {
        let (result, ()) = tokio::join!(drive(&mut screen, front, info(300), keys), play);
        result.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(10), run).await.expect("the session ends");
    let (rows, clears) = Rc::try_unwrap(out).ok().unwrap().into_inner();
    assert!(clears > 0, "the fresh session cleared the screen");
    assert!(rows.iter().any(|r| r.contains("held one")), "the held line reaches the scrollback: {rows:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn zero_settle_redraws_at_once_on_every_resize() {
    let seen = session(NARROW, 0, 40, &[], &[]).await;
    assert!(seen.during.0 > seen.before.0, "drawn during the burst, as before");
    let cleared = seen.after.1 - seen.before.1;
    assert!((1..=NARROW.len()).contains(&cleared), "one clear and rebuild per size seen: {cleared}");
}
