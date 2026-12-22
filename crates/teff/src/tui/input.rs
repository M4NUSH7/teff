//! The prompt box: a `ratatui-textarea` with this session's prompt history.

use std::collections::VecDeque;
use std::time::Duration;

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui_textarea::{CursorMove, TextArea, WrapMode};
use teff_core::protocol::ImageInput;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout_at};

use super::attach::Attachment;
use super::parts;

/// A burst of this many keys or more is one paste that arrived as keys.
const BURST_KEYS: usize = 16;
/// The longest wait for the next key while a burst is too short to be a paste.
const BURST_WINDOW: Duration = Duration::from_millis(10);
/// The longest wait once it is a paste: the console was measured to pause for up to 98 ms inside a long one.
const PASTE_WINDOW: Duration = Duration::from_millis(250);
/// Enter or Tab after a longer pause than this ends the paste, unless more of it follows within the same time.
const PRESS_WINDOW: Duration = Duration::from_millis(45);

/// A terminal event and when it arrived.
pub struct Arrived {
    event: CtEvent,
    /// `None` when the source kept no time: the event then counts from when it is read.
    at: Option<Instant>,
}

impl Arrived {
    /// An event that arrived at `at`.
    pub fn new(event: CtEvent, at: Instant) -> Arrived {
        Arrived { event, at: Some(at) }
    }
}

impl From<CtEvent> for Arrived {
    fn from(event: CtEvent) -> Arrived {
        Arrived { event, at: None }
    }
}

/// A key release, which some terminals report after each press.
pub(super) fn is_release(event: &CtEvent) -> bool {
    matches!(event, CtEvent::Key(key) if key.kind == KeyEventKind::Release)
}

/// A pasted text one key at a time: a character (Ctrl and Alt together are AltGr), a tab or a line break.
fn pasted_char(event: &CtEvent) -> Option<String> {
    let CtEvent::Key(key) = event else {
        return None;
    };
    let held = key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT);
    let alt_gr = held == KeyModifiers::CONTROL | KeyModifiers::ALT;
    if is_release(event) || !(held.is_empty() || alt_gr) {
        return None;
    }
    match &key.code {
        KeyCode::Char(c) => Some(c.to_string()),
        KeyCode::Tab => Some("\t".to_owned()),
        KeyCode::Enter => Some("\n".to_owned()),
        _ => None,
    }
}

/// What `next` has read but not returned; it outlives a `next` that is dropped while it waits.
#[derive(Default)]
pub struct Ahead {
    /// Events read ahead of their turn, in order.
    queue: VecDeque<CtEvent>,
    /// The text of the keys collected so far, one character per key at the front of `queue`.
    text: String,
    /// The keys in `text`.
    count: usize,
    /// When the burst ends if no further key arrives; `None` while nothing is collected.
    until: Option<Instant>,
    /// When the last collected key arrived.
    last: Option<Instant>,
    /// The last key of the paste is an Enter or Tab that came after a pause: a key press if nothing follows it.
    pressed: bool,
    /// The event that arrived too late for the burst before it; it comes after `queue`.
    held: Option<Arrived>,
}

impl Ahead {
    /// Adds an event; true when it is a key of a burst, which may go on.
    fn collect(&mut self, arrived: Arrived) -> bool {
        let Arrived { event, at } = arrived;
        let piece = pasted_char(&event);
        self.queue.push_back(event);
        let Some(piece) = piece else {
            return false;
        };
        self.text.push_str(&piece);
        self.count += 1;
        let at = at.unwrap_or_else(Instant::now);
        let paused = self.count > BURST_KEYS && self.last.is_some_and(|last| at > last + PRESS_WINDOW);
        self.last = Some(at);
        self.pressed = paused && matches!(piece.as_str(), "\n" | "\t");
        let window = match self.count {
            _ if self.pressed => PRESS_WINDOW,
            BURST_KEYS.. => PASTE_WINDOW,
            _ => BURST_WINDOW,
        };
        self.until = Some(at + window);
        true
    }

    /// Ends the burst: enough keys become one paste, fewer stay in the queue as keys.
    fn finish(&mut self) {
        self.until = None;
        let mut text = std::mem::take(&mut self.text);
        let mut count = std::mem::take(&mut self.count);
        if std::mem::take(&mut self.pressed) {
            text.pop();
            count -= 1;
        }
        if count >= BURST_KEYS {
            self.queue.drain(..count);
            self.queue.push_front(CtEvent::Paste(text));
        }
    }
}

// [SOT:tui:paste-burst] the next terminal event of a screen; a paste that arrives as keys is made whole here
pub async fn next<E: Into<Arrived>>(keys: &mut mpsc::UnboundedReceiver<E>, ahead: &mut Ahead) -> Option<CtEvent> {
    loop {
        let read = match ahead.until {
            Some(until) => timeout_at(until, keys.recv()).await.ok().flatten().map(Into::into),
            None => match ahead.queue.pop_front() {
                Some(event) => return Some(event),
                None => match ahead.held.take() {
                    Some(held) => Some(held),
                    None => Some(keys.recv().await?.into()),
                },
            },
        };
        let goes_on = match read {
            Some(arrived) if is_release(&arrived.event) => true,
            // keys that waited in the channel together may still have arrived far apart
            Some(arrived) if ahead.until.zip(arrived.at).is_some_and(|(until, at)| at > until) => {
                ahead.held = Some(arrived);
                false
            }
            Some(arrived) => ahead.collect(arrived),
            None => false,
        };
        if !goes_on {
            ahead.finish();
        }
    }
}

/// A long paste behind its one-line token.
struct Pasted {
    token: String,
    text: String,
}

pub struct Input {
    area: TextArea<'static>,
    history: Vec<String>,
    /// Index into `history` while browsing it.
    browsing: Option<usize>,
    /// What was typed before browsing started.
    draft: String,
    /// The images of this prompt, each stood for by its `[image n]` token in the text.
    attachments: Vec<Attachment>,
    /// The number the next attachment takes.
    next_n: u32,
    /// Long pastes shown as one token, with the whole text behind it.
    pasted: Vec<Pasted>,
    /// The attachments of the draft while the history is shown.
    draft_attachments: Vec<Attachment>,
    /// The chips of the draft while the history is shown.
    draft_pasted: Vec<Pasted>,
    draft_next_n: u32,
}

fn blank(text: &str) -> TextArea<'static> {
    let lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    let mut area = TextArea::new(lines);
    area.set_cursor_line_style(Style::default());
    area.set_cursor_style(Style::default().add_modifier(Modifier::REVERSED));
    area.set_wrap_mode(WrapMode::Word);
    area.move_cursor(CursorMove::Bottom);
    area.move_cursor(CursorMove::End);
    area
}

impl Input {
    pub fn new() -> Self {
        Input {
            area: blank(""),
            history: Vec::new(),
            browsing: None,
            draft: String::new(),
            attachments: Vec::new(),
            next_n: 1,
            pasted: Vec::new(),
            draft_attachments: Vec::new(),
            draft_pasted: Vec::new(),
            draft_next_n: 1,
        }
    }

    pub fn widget(&self) -> &TextArea<'static> {
        &self.area
    }

    pub fn text(&self) -> String {
        self.area.lines().join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.area.lines().iter().all(String::is_empty)
    }

    /// Rows the text needs at `width` columns (at least one). A line that exactly fills a row
    /// takes the next one for the cursor.
    pub fn rows(&self, width: u16) -> u16 {
        let width = usize::from(width.max(1));
        let rows: usize = self.area.lines().iter().map(|l| parts::wrap_at(l, width).len()).sum();
        rows.clamp(1, usize::from(u16::MAX)) as u16
    }

    pub fn clear(&mut self) {
        self.area = blank("");
        self.browsing = None;
        self.draft.clear();
        self.attachments.clear();
        self.pasted.clear();
        self.draft_attachments.clear();
        self.draft_pasted.clear();
        self.next_n = 1;
        self.draft_next_n = 1;
    }

    /// The attachments whose token is still in the text, in the order the tokens appear.
    pub fn attachments(&self) -> Vec<&Attachment> {
        let text = self.text();
        let mut found: Vec<(usize, &Attachment)> = self
            .attachments
            .iter()
            .filter_map(|a| text.find(&a.token()).map(|at| (at, a)))
            .collect();
        found.sort_by_key(|(at, _)| *at);
        found.into_iter().map(|(_, a)| a).collect()
    }

    /// What the prompt sends with its text: [`Input::attachments`] as engine inputs.
    pub fn images(&self) -> Vec<ImageInput> {
        self.attachments().into_iter().map(|a| a.input.clone()).collect()
    }

    /// Adds an image: its token goes in at the cursor.
    pub fn attach(&mut self, input: ImageInput) {
        let attachment = Attachment::new(self.next_n, input);
        self.next_n += 1;
        self.area.insert_str(attachment.token());
        self.attachments.push(attachment);
    }

    /// Whether the cursor sits right after the token of an attachment or a chip: its length in chars.
    fn token_before_cursor(&self) -> Option<usize> {
        let (row, col) = (self.area.cursor().0, self.area.cursor().1);
        let before: String = self.area.lines().get(row)?.chars().take(col).collect();
        if let Some(token) = self.attachments.iter().map(Attachment::token).find(|t| before.ends_with(t.as_str())) {
            return Some(token.chars().count());
        }
        self.pasted.iter().find(|p| before.ends_with(&p.token)).map(|p| p.token.chars().count())
    }

    pub fn newline(&mut self) {
        self.area.insert_newline();
    }

    pub fn insert_str(&mut self, text: &str) {
        self.area.insert_str(text);
    }

    /// Puts a long paste in the prompt as its chip token, keeping the whole text behind it.
    pub fn insert_chip(&mut self, token: String, text: String) {
        self.area.insert_str(&token);
        self.pasted.push(Pasted { token, text });
    }

    /// The whole text behind the first chip still in the prompt.
    pub fn chip_text(&self) -> Option<String> {
        let text = self.text();
        self.pasted.iter().find(|p| text.contains(&p.token)).map(|p| p.text.clone())
    }

    /// An editing key; returns true when the text changed or the cursor moved.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Backspace
            && key.modifiers == KeyModifiers::NONE
            && let Some(len) = self.token_before_cursor()
        {
            for _ in 0..len {
                self.area.delete_char();
            }
            self.prune();
            return true;
        }
        let changed = self.area.input(key);
        self.prune();
        changed
    }

    /// Drops the attachments and chips whose token is no longer in the text.
    fn prune(&mut self) {
        if self.attachments.is_empty() && self.pasted.is_empty() {
            return;
        }
        let text = self.text();
        self.attachments.retain(|a| text.contains(&a.token()));
        self.pasted.retain(|p| text.contains(&p.token));
    }

    /// Takes the typed text for sending, recording it in the history.
    pub fn take(&mut self) -> String {
        let text = self.expanded();
        if !text.trim().is_empty() && self.history.last() != Some(&text) {
            self.history.push(text.clone());
        }
        self.clear();
        text
    }

    /// The prompt text with every chip token replaced by the whole text behind it.
    fn expanded(&self) -> String {
        let mut out = self.text();
        for p in &self.pasted {
            out = out.replace(&p.token, &p.text);
        }
        out
    }

    /// Up: moves the cursor up a row, or at the top walks back through the history.
    pub fn up(&mut self) {
        let before = self.area.cursor();
        self.area.move_cursor(CursorMove::Up);
        if self.area.cursor() != before {
            return;
        }
        let next = match self.browsing {
            Some(0) => return,
            Some(i) => i - 1,
            None if self.history.is_empty() => return,
            None => {
                self.draft = self.text();
                self.draft_attachments = std::mem::take(&mut self.attachments);
                self.draft_pasted = std::mem::take(&mut self.pasted);
                self.draft_next_n = std::mem::replace(&mut self.next_n, 1);
                self.history.len() - 1
            }
        };
        self.browsing = Some(next);
        self.area = blank(&self.history[next]);
    }

    /// Whether Down would do nothing: the cursor is on the last line and no newer history entry
    /// is shown, so the agent list may take the key.
    pub fn down_is_idle(&self) -> bool {
        let mut probe = self.area.clone();
        probe.move_cursor(CursorMove::Down);
        probe.cursor() == self.area.cursor() && self.browsing.is_none()
    }

    /// Down: moves the cursor down a row, or at the bottom walks forward through the history.
    pub fn down(&mut self) {
        let before = self.area.cursor();
        self.area.move_cursor(CursorMove::Down);
        if self.area.cursor() != before {
            return;
        }
        let Some(i) = self.browsing else {
            return;
        };
        if i + 1 < self.history.len() {
            self.browsing = Some(i + 1);
            self.area = blank(&self.history[i + 1]);
        } else {
            self.browsing = None;
            let draft = std::mem::take(&mut self.draft);
            self.area = blank(&draft);
            self.attachments = std::mem::take(&mut self.draft_attachments);
            self.pasted = std::mem::take(&mut self.draft_pasted);
            self.next_n = self.draft_next_n;
        }
    }
}
