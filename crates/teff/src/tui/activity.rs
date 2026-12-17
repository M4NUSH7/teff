//! The activity panel: subagents, shell commands and sessions in three tabs, in the place of the prompt.

#![allow(dead_code, reason = "the full screen opens the panel")]

use std::cell::Cell;
use std::cmp::Reverse;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style as RStyle;
use ratatui::text::{Line as RLine, Span as RSpan};
use ratatui::widgets::Paragraph;
use teff_core::protocol::{
    AgentId, Decision, JobId, JobInfo, JobOrigin, JobState, MessageKind, Op, OrchestratorInfo, OrchestratorState,
};
use teff_core::subagents::AgentState;
use teff_core::subagents::display::display_id;

use super::agents::AgentLine;
use super::app::App;
use super::block::Action;
use super::marks::{self, Mark};
use super::palette;
use super::parts;
use super::space::{self, Size};
use super::theme::Token;
use super::view::{clip, elapsed, to_rline, width_of};
use crate::transcript::{Span, Style};

/// Rows a page key moves.
const PAGE: usize = 5;
/// Rows of the list the keys assume the panel shows.
const WINDOW: usize = 5;
/// Rows of the output that always stay reachable.
const MIN_BODY: usize = 4;
/// The column of an agent's name: wide enough for `implementor-12`.
const NAME_COLS: usize = 14;

const TABS: [(Tab, &str); 3] = [(Tab::Subagents, "Subagents"), (Tab::Shell, "Shell"), (Tab::Sessions, "Sessions")];

/// The three lists of the panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Subagents,
    Shell,
    Sessions,
}

impl Tab {
    fn step(self, forward: bool) -> Tab {
        let n = TABS.len();
        let at = TABS.iter().position(|(t, _)| *t == self).unwrap_or(0);
        TABS[if forward { (at + 1) % n } else { (at + n - 1) % n }].0
    }
}

/// What the panel keeps between keys and frames.
#[derive(Clone, Debug, Default)]
pub struct ActivityState {
    pub open: bool,
    pub tab: Tab,
    /// The selected row of the list.
    pub cursor: usize,
    /// The job whose output is shown instead of the list.
    pub output: Option<JobId>,
    /// The first row of the list, or how many rows the output is scrolled back from its end.
    pub top: usize,
    /// When the output of the open job was last asked for.
    pub polled: Option<Instant>,
    /// The open job had ended when it was opened: that first ask is already the last.
    pub opened_ended: bool,
    /// The rows of the terminal at the last `height`: the padding of the panel follows them.
    rows: Cell<u16>,
}

/// What a key did to the panel.
#[derive(Clone, Debug, PartialEq)]
pub enum ActivityKey {
    /// The panel does not take the key.
    Pass,
    /// The panel took the key and nothing else happens.
    Taken,
    /// Send these ops.
    Ops(Vec<Op>),
    /// The screen runs this action.
    Do(Action),
    /// Follow this agent.
    Focus(AgentId),
    /// Start a reply to this agent's question; the panel closes.
    Reply(AgentId),
    /// Answer this agent's deviation.
    Answer(AgentId, Decision),
}

/// Every agent, the running ones first, then the ended ones by end time, newest first.
fn sorted_agents(app: &App) -> Vec<&AgentLine> {
    let mut lines: Vec<&AgentLine> = app.agents.items().iter().collect();
    lines.sort_by_key(|l| (l.ended.is_some(), l.ended.map(Reverse)));
    lines
}

/// Every job, the running ones first, then the newest first.
fn sorted_jobs(app: &App) -> Vec<&JobInfo> {
    let mut jobs: Vec<&JobInfo> = app.jobs.iter().collect();
    jobs.sort_by_key(|j| (j.state != JobState::Running, Reverse(j.started_ms)));
    jobs
}

fn clean(line: &str) -> String {
    line.chars().map(|c| if c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()).collect()
}

/// The rows of the output of `job`: its text, or the one row that says it is hidden.
fn output_lines(app: &App, job: JobId) -> Vec<String> {
    if app.jobs.iter().any(|j| j.id == job && j.masked) {
        return vec!["output is hidden".to_owned()];
    }
    match &app.job_text {
        Some((id, text, _)) if *id == job => text.lines().map(clean).collect(),
        _ => Vec::new(),
    }
}

fn running_job(app: &App, job: JobId) -> bool {
    app.jobs.iter().any(|j| j.id == job && j.state == JobState::Running)
}

/// A key the panel swallows so that it is not typed into the hidden prompt.
fn typed(key: KeyEvent) -> ActivityKey {
    let held = key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    if matches!(key.code, KeyCode::Char(_)) && !held { ActivityKey::Taken } else { ActivityKey::Pass }
}

impl ActivityState {
    /// Opens the panel on the tab that has something running.
    pub fn open(&mut self, app: &App) {
        let agent = app.agents.items().iter().any(|l| l.state == AgentState::Running);
        let job = app.jobs.iter().any(|j| j.state == JobState::Running);
        self.go(if !agent && job { Tab::Shell } else { Tab::Subagents });
        self.open = true;
    }

    fn go(&mut self, tab: Tab) {
        self.tab = tab;
        self.cursor = 0;
        self.top = 0;
        self.output = None;
        self.polled = None;
    }

    /// Rows the list of the open tab holds that can be selected.
    fn len(&self, app: &App) -> usize {
        match self.tab {
            Tab::Subagents => app.agents.items().len(),
            Tab::Shell => app.jobs.len() + 1,
            Tab::Sessions => app.orchestrators.len() + 1,
        }
    }

    /// Keeps the cursor inside the window the keys assume.
    fn follow(&mut self) {
        if self.cursor < self.top {
            self.top = self.cursor;
        } else if self.cursor >= self.top + WINDOW {
            self.top = self.cursor + 1 - WINDOW;
        }
    }

    fn close_output(&mut self) {
        self.output = None;
        self.top = 0;
        self.polled = None;
    }

    // [SOT:tui:activity] the panel's keys: the tabs, the list, the output and the questions
    /// What `key` does to the open panel.
    pub fn on_key(&mut self, app: &App, key: KeyEvent) -> ActivityKey {
        if key.kind == KeyEventKind::Release {
            return ActivityKey::Taken;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('t') {
            self.close_output();
            self.open = false;
            return ActivityKey::Taken;
        }
        if let Some(job) = self.output {
            return self.output_key(app, job, key);
        }
        match key.code {
            KeyCode::Esc => {
                self.open = false;
                ActivityKey::Taken
            }
            KeyCode::Left | KeyCode::BackTab => {
                self.go(self.tab.step(false));
                ActivityKey::Taken
            }
            KeyCode::Right | KeyCode::Tab => {
                self.go(self.tab.step(true));
                ActivityKey::Taken
            }
            KeyCode::Up => {
                if self.cursor == 0 {
                    self.open = false;
                } else {
                    self.cursor -= 1;
                    self.follow();
                }
                ActivityKey::Taken
            }
            KeyCode::Down => {
                self.cursor = (self.cursor + 1).min(self.len(app).saturating_sub(1));
                self.follow();
                ActivityKey::Taken
            }
            KeyCode::PageUp => {
                self.cursor = self.cursor.saturating_sub(PAGE);
                self.follow();
                ActivityKey::Taken
            }
            KeyCode::PageDown => {
                self.cursor = (self.cursor + PAGE).min(self.len(app).saturating_sub(1));
                self.follow();
                ActivityKey::Taken
            }
            KeyCode::Enter => self.enter(app),
            KeyCode::Char('d') if ctrl => self.stop(app),
            KeyCode::Char(c @ ('r' | 'y' | 'n')) if !ctrl && self.tab == Tab::Subagents => self.answer(app, c),
            _ => typed(key),
        }
    }

    /// Enter on the selected row.
    fn enter(&mut self, app: &App) -> ActivityKey {
        match self.tab {
            Tab::Subagents => sorted_agents(app)
                .get(self.cursor)
                .map_or(ActivityKey::Taken, |l| ActivityKey::Focus(l.agent.clone())),
            Tab::Shell => match sorted_jobs(app).get(self.cursor) {
                Some(job) => {
                    self.output = Some(job.id);
                    self.top = 0;
                    self.polled = None;
                    self.opened_ended = job.state != JobState::Running;
                    if job.masked { ActivityKey::Taken } else { ActivityKey::Ops(vec![Op::JobOutput { job: job.id }]) }
                }
                None if self.cursor == app.jobs.len() => ActivityKey::Do(Action::Terminal),
                None => ActivityKey::Taken,
            },
            Tab::Sessions => match app.orchestrators.get(self.cursor) {
                Some(o) => ActivityKey::Ops(vec![Op::SwitchOrchestrator { agent: o.agent.clone() }]),
                None => ActivityKey::Do(Action::Slash("orchestrator".to_owned())),
            },
        }
    }

    /// ctrl+d on the selected row: interrupt a running agent, kill a running job.
    fn stop(&self, app: &App) -> ActivityKey {
        match self.tab {
            Tab::Subagents => match sorted_agents(app).get(self.cursor) {
                Some(l) if l.state == AgentState::Running => {
                    ActivityKey::Ops(vec![Op::AgentInterrupt { agent: l.agent.clone() }])
                }
                _ => ActivityKey::Taken,
            },
            Tab::Shell => match sorted_jobs(app).get(self.cursor) {
                Some(j) if j.state == JobState::Running => ActivityKey::Ops(vec![Op::JobKill { job: j.id }]),
                _ => ActivityKey::Taken,
            },
            Tab::Sessions => ActivityKey::Taken,
        }
    }

    /// `r`, `y` and `n` on the question of the selected agent.
    fn answer(&self, app: &App, c: char) -> ActivityKey {
        let Some(line) = sorted_agents(app).get(self.cursor).copied() else {
            return ActivityKey::Taken;
        };
        let Some(pending) = &line.pending else {
            return ActivityKey::Taken;
        };
        let agent = line.agent.clone();
        match c {
            'r' => ActivityKey::Reply(agent),
            'y' if pending.kind == MessageKind::Deviation => ActivityKey::Answer(agent, Decision::Approve),
            'n' if pending.kind == MessageKind::Deviation => ActivityKey::Answer(agent, Decision::Deny),
            _ => ActivityKey::Taken,
        }
    }

    /// A key while the output of `job` stands in the place of the list.
    fn output_key(&mut self, app: &App, job: JobId, key: KeyEvent) -> ActivityKey {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let most = output_lines(app, job).len().saturating_sub(MIN_BODY);
        match key.code {
            KeyCode::Esc => {
                self.close_output();
                ActivityKey::Taken
            }
            KeyCode::Up => {
                self.top = (self.top + 1).min(most);
                ActivityKey::Taken
            }
            KeyCode::Down => {
                self.top = self.top.saturating_sub(1);
                ActivityKey::Taken
            }
            KeyCode::PageUp => {
                self.top = (self.top + PAGE).min(most);
                ActivityKey::Taken
            }
            KeyCode::PageDown => {
                self.top = self.top.saturating_sub(PAGE);
                ActivityKey::Taken
            }
            KeyCode::Char('d') if ctrl => {
                if running_job(app, job) { ActivityKey::Ops(vec![Op::JobKill { job }]) } else { ActivityKey::Taken }
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab | KeyCode::Enter => ActivityKey::Taken,
            _ => typed(key),
        }
    }

    /// Time-driven work: the ops that refresh an open output.
    pub fn tick(&mut self, app: &App, now: Instant) -> Vec<Op> {
        let Some(job) = self.output else {
            return Vec::new();
        };
        let live = app.jobs.iter().any(|j| j.id == job && j.state == JobState::Running && !j.masked);
        // a job that ended while open: ask until its end is in
        let ended = app.jobs.iter().any(|j| j.id == job && j.state != JobState::Running && !j.masked);
        let text = app.job_text.as_ref().filter(|t| t.0 == job);
        let end_in = text.is_some_and(|t| t.2) || (text.is_none() && self.opened_ended);
        let live = live || (ended && !end_in);
        let due = self.polled.is_none_or(|p| now.saturating_duration_since(p) >= Duration::from_secs(1));
        if !live || !due {
            return Vec::new();
        }
        self.polled = Some(now);
        vec![Op::JobOutput { job }]
    }
}

/// Rows the panel takes on a terminal of `rows` rows; the rows are kept for the draw, which pads by them.
pub fn height(_app: &App, state: &ActivityState, rows: u16) -> u16 {
    state.rows.set(rows);
    Size::of(0, rows).act_h()
}

fn wall_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis()).unwrap_or(u64::MAX)
}

fn tone(token: Token) -> RStyle {
    parts::style(token)
}

fn dim_span(text: impl Into<String>) -> RSpan<'static> {
    RSpan::styled(text.into(), tone(Token::Dim))
}

/// One row of a list: its mark, its left part and its right part (flush right).
struct Item {
    mark: Option<Mark>,
    left: Vec<RSpan<'static>>,
    right: Vec<RSpan<'static>>,
}

/// One line of the list: a note, or a row with the index it has among the rows that can be chosen.
enum Entry {
    Note(String),
    Row(usize, Item),
}

/// `m:ss left` with the clock yellow, or `no limit`.
fn time_left(due: Option<Instant>, now: Instant) -> Vec<RSpan<'static>> {
    let Some(due) = due else {
        return vec![dim_span("no limit")];
    };
    let left = due.saturating_duration_since(now);
    let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    vec![RSpan::styled(format!("{}:{:02}", seconds / 60, seconds % 60), tone(Token::Warn)), dim_span(" left")]
}

fn agent_item(app: &App, l: &AgentLine, now: Instant) -> Item {
    let mark = if l.pending.is_some() {
        Mark::Ask
    } else {
        match l.state {
            AgentState::Queued => Mark::Waiting,
            AgentState::Running => Mark::Running,
            AgentState::Done => Mark::Chosen,
            AgentState::Failed => Mark::Failed,
            AgentState::Interrupted => Mark::Stopped,
        }
    };
    let name = l.agent.0.as_str();
    let pad = NAME_COLS.saturating_sub(width_of(name));
    let activity = l.pending.as_ref().map_or_else(
        || l.activity.lines().next().unwrap_or_default().to_owned(),
        |p| {
            let verb = match p.kind {
                MessageKind::Deviation => "wants",
                MessageKind::NeedsOverride => "needs override",
                _ => "asks",
            };
            format!("{verb}: {}", p.subject)
        },
    );
    let mut left = vec![RSpan::styled(format!("{name}{} ", " ".repeat(pad)), tone(Token::Text))];
    if let Some(id) = app.agents.display_of(&l.agent) {
        left.push(dim_span(format!("{id}  ")));
    }
    left.push(dim_span(activity));
    let right = match &l.pending {
        Some(p) => time_left(p.due, now),
        None => {
            let span = l.ended.unwrap_or(now).saturating_duration_since(l.started);
            vec![dim_span(elapsed(span))]
        }
    };
    Item { mark: Some(mark), left, right }
}

/// How a job stands, in words and the colour of the words.
fn job_words(job: &JobInfo) -> (String, Token) {
    match &job.state {
        JobState::Running => ("running".to_owned(), Token::Agent),
        JobState::Done { exit: 0 } => ("exit 0".to_owned(), Token::Ok),
        JobState::Done { exit } => (format!("exit {exit}"), Token::Err),
        JobState::Killed => ("stopped by you".to_owned(), Token::Dim),
        JobState::TimedOut => ("ran out of time".to_owned(), Token::Err),
        JobState::Failed { .. } => ("failed".to_owned(), Token::Err),
    }
}

fn job_mark(job: &JobInfo) -> Mark {
    match &job.state {
        JobState::Running => Mark::Running,
        JobState::Done { exit: 0 } => Mark::Chosen,
        JobState::Killed => Mark::Stopped,
        _ => Mark::Failed,
    }
}

/// The time a job has run or ran.
fn job_time(job: &JobInfo, now_ms: u64) -> String {
    let end = job.ended_ms.unwrap_or(now_ms);
    elapsed(Duration::from_millis(end.saturating_sub(job.started_ms)))
}

fn job_item(job: &JobInfo, now_ms: u64) -> Item {
    let command = if job.masked {
        dim_span("hidden command")
    } else {
        RSpan::styled(job.command.lines().next().unwrap_or("").to_owned(), tone(Token::Text))
    };
    let who = match &job.origin {
        JobOrigin::User => "you".to_owned(),
        JobOrigin::Agent(Some(agent)) => agent.0.clone(),
        JobOrigin::Agent(None) => "lead".to_owned(),
    };
    let (words, token) = job_words(job);
    let right = vec![
        dim_span(who),
        RSpan::raw("  "),
        RSpan::styled(words, tone(token)),
        RSpan::raw("  "),
        dim_span(job_time(job, now_ms)),
    ];
    Item { mark: Some(job_mark(job)), left: vec![command], right }
}

fn session_item(info: &OrchestratorInfo, current: bool, peers: &[teff_core::protocol::SessionId]) -> Item {
    let word = match info.state {
        OrchestratorState::Working => "working",
        OrchestratorState::Verifying => "verifying",
        OrchestratorState::HandingOff => "handing off",
        OrchestratorState::Stopped => "stopped",
        OrchestratorState::Expired => "expired",
    };
    let id = display_id('O', &info.session, peers);
    let left = vec![RSpan::styled(format!("{} {word} {id}", info.n), tone(Token::Text))];
    Item { mark: current.then_some(Mark::Chosen), left, right: Vec::new() }
}

/// The row that starts something: the plus in the mark column and its words.
fn plus_item(words: &str) -> Item {
    Item { mark: Some(Mark::Plus), left: vec![RSpan::styled(words.to_owned(), tone(Token::Text))], right: Vec::new() }
}

/// What a tab lists, in order: the rows that can be chosen carry their index.
fn entries(app: &App, tab: Tab, now: Instant) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut rows: Vec<Item> = Vec::new();
    let (mut lead, mut trail): (Option<&str>, Option<&str>) = (None, None);
    let plus = match tab {
        Tab::Subagents => {
            rows.extend(sorted_agents(app).into_iter().map(|l| agent_item(app, l, now)));
            lead = rows.is_empty().then_some("No subagents. Start one: ask for work in parallel");
            None
        }
        Tab::Shell => {
            let ms = wall_ms();
            rows.extend(sorted_jobs(app).into_iter().map(|j| job_item(j, ms)));
            lead = rows.is_empty().then_some("No shell commands. Start one with ! and a command");
            Some("Open a terminal")
        }
        Tab::Sessions => {
            let peers = app.agents.peers();
            rows.extend(
                app.orchestrators
                    .iter()
                    .map(|o| session_item(o, app.current_orchestrator.as_ref() == Some(&o.agent), &peers)),
            );
            let note = "One session. /orchestrator starts another";
            lead = rows.is_empty().then_some(note);
            trail = (rows.len() == 1).then_some(note);
            Some("Start another session")
        }
    };
    out.extend(lead.map(|t| Entry::Note(t.to_owned())));
    let count = rows.len();
    out.extend(rows.into_iter().enumerate().map(|(i, item)| Entry::Row(i, item)));
    out.extend(plus.map(|words| Entry::Row(count, plus_item(words))));
    out.extend(trail.map(|t| Entry::Note(t.to_owned())));
    out
}

/// The keys that act on the selected row, as `(key, what it does)`.
fn hints(app: &App, state: &ActivityState) -> Vec<(&'static str, &'static str)> {
    if let Some(job) = state.output {
        let mut keys = vec![("\u{2191}\u{2193}", "scroll")];
        if running_job(app, job) {
            keys.push(("ctrl+d", "kill"));
        }
        keys.push(("esc", "back"));
        return keys;
    }
    let none = vec![("\u{2190}\u{2192}", "tabs")];
    match state.tab {
        Tab::Subagents => {
            let Some(line) = sorted_agents(app).get(state.cursor).copied() else {
                return none;
            };
            let mut keys = vec![("enter", "follow")];
            if line.state == AgentState::Running {
                keys.push(("ctrl+d", "stop"));
            }
            if let Some(pending) = &line.pending {
                keys.push(("r", "reply"));
                if pending.kind == MessageKind::Deviation {
                    keys.push(("y", "approve"));
                    keys.push(("n", "deny"));
                }
            }
            keys
        }
        Tab::Shell => match sorted_jobs(app).get(state.cursor) {
            Some(job) if job.state == JobState::Running => vec![("enter", "output"), ("ctrl+d", "kill")],
            Some(_) => vec![("enter", "output")],
            None => vec![("enter", "open")],
        },
        Tab::Sessions if app.orchestrators.get(state.cursor).is_some() => vec![("enter", "switch")],
        Tab::Sessions => vec![("enter", "start")],
    }
}

fn put(frame: &mut Frame, spans: &[Span], at: Rect) {
    frame.render_widget(Paragraph::new(to_rline(spans)), at);
}

fn note(text: &str, width: usize) -> Vec<Span> {
    clip(vec![Span::new(text, Style::Dim)], width)
}

/// A row of `width` columns from its spans; the tint of a chosen row covers all of it.
fn full_row(mut spans: Vec<RSpan<'static>>, width: usize, chosen: bool) -> RLine<'static> {
    let used = parts::spans_width(&spans);
    spans.push(RSpan::raw(" ".repeat(width.saturating_sub(used))));
    if chosen {
        let pick = palette::selected();
        for span in &mut spans {
            span.style = span.style.patch(pick);
        }
    }
    RLine::from(spans)
}

/// The columns of a text from the text column to `end`.
fn text_cols(end: usize) -> usize {
    end.saturating_sub(usize::from(space::TEXT))
}

/// A row of the list: bar, mark, blank, then the text from the text column to `end`.
fn item_line(item: &Item, chosen: bool, width: usize, end: usize) -> RLine<'static> {
    let bar = if chosen { RSpan::styled("\u{2503}", tone(Token::Path)) } else { RSpan::raw(" ") };
    let mark = match item.mark {
        Some(m) => {
            let (glyph, token) = marks::mark(m, marks::plain());
            RSpan::styled(glyph, tone(token))
        }
        None => RSpan::raw(" "),
    };
    let room = text_cols(end);
    let content = if item.right.is_empty() {
        parts::cut_spans(item.left.clone(), room).0
    } else {
        parts::spread(item.left.clone(), item.right.clone(), room)
    };
    let mut spans = vec![bar, mark, RSpan::raw(" ")];
    spans.extend(content);
    full_row(spans, width, chosen)
}

/// The words after a job's command in its head: how it stands and for how long.
fn job_head(app: &App, job: JobId, width: usize) -> Vec<Span> {
    let Some(info) = app.jobs.iter().find(|j| j.id == job) else {
        return Vec::new();
    };
    let (words, token) = job_words(info);
    let style = match token {
        Token::Agent => Style::Agent,
        Token::Ok => Style::Ok,
        Token::Err => Style::Err,
        _ => Style::Dim,
    };
    let command = if info.masked { "hidden command" } else { info.command.lines().next().unwrap_or("") };
    let tail = vec![
        Span::new(words, style),
        Span::plain("  "),
        Span::new(job_time(info, wall_ms()), Style::Dim),
    ];
    let tail_w: usize = tail.iter().map(|s| width_of(&s.text)).sum();
    let mut head = clip(vec![Span::new(command, Style::Bold)], width.saturating_sub(tail_w + 2));
    head.push(Span::plain("  "));
    head.extend(tail);
    head
}

/// The output of the open job: its command and how it stands, then the last rows that fit, following the end.
fn draw_output(frame: &mut Frame, app: &App, state: &ActivityState, job: JobId, at: Rect) {
    if at.height == 0 {
        return;
    }
    let width = usize::from(at.width);
    put(frame, &job_head(app, job, width), Rect::new(at.x, at.y, at.width, 1));
    let lines = output_lines(app, job);
    let body = usize::from(at.height - 1);
    if lines.is_empty() {
        if body > 0 {
            put(frame, &note("no output yet", width), Rect::new(at.x, at.y + 1, at.width, 1));
        }
        return;
    }
    let back = state.top.min(lines.len().saturating_sub(body));
    let end = lines.len() - back;
    let start = end.saturating_sub(body);
    for (k, line) in lines[start..end].iter().enumerate() {
        let y = at.y + 1 + u16::try_from(k).unwrap_or(0);
        put(frame, &clip(vec![Span::plain(line.as_str())], width), Rect::new(at.x, y, at.width, 1));
    }
}

/// The rows of the open tab in `at`: the chosen one barred and tinted over the full width.
fn draw_list(frame: &mut Frame, app: &App, state: &ActivityState, now: Instant, at: Rect, end: usize) {
    let list = entries(app, state.tab, now);
    let rows = usize::from(at.height);
    let width = usize::from(at.width);
    let count = list.iter().filter(|e| matches!(e, Entry::Row(..))).count();
    let cursor = state.cursor.min(count.saturating_sub(1));
    let shown = list.iter().position(|e| matches!(e, Entry::Row(i, _) if *i == cursor)).unwrap_or(0);
    let mut first = state.top.min(list.len().saturating_sub(rows));
    if shown < first {
        first = shown;
    } else if shown >= first + rows {
        first = shown + 1 - rows;
    }
    for (k, entry) in list.iter().enumerate().skip(first).take(rows) {
        let y = at.y + u16::try_from(k - first).unwrap_or(0);
        let line = match entry {
            Entry::Row(i, item) => item_line(item, *i == cursor, width, end),
            Entry::Note(words) => {
                let mut spans = vec![RSpan::raw(" ".repeat(usize::from(space::TEXT)))];
                spans.push(dim_span(parts::cut_end(words, text_cols(end)).text));
                full_row(spans, width, false)
            }
        };
        frame.render_widget(Paragraph::new(line), Rect::new(at.x, y, at.width, 1));
    }
}

/// Draws the panel in `area`: padding, tabs with `esc`, the list or the output, the keys.
pub fn draw(frame: &mut Frame, area: Rect, app: &App, state: &ActivityState, now: Instant) {
    if area.width < 8 || area.height < 4 {
        return;
    }
    if let Some(bg) = palette::surface(Token::Raised) {
        frame.buffer_mut().set_style(area, RStyle::default().bg(bg));
    }
    let rows_seen = state.rows.get();
    let size = Size::of(area.width, if rows_seen == 0 { area.height } else { rows_seen });
    let pad = if area.height >= 2 * size.act_pad() + 4 { size.act_pad() } else { 0 };
    let top = area.y + pad;
    let rows = area.height - 2 * pad;
    let width = usize::from(area.width);
    let text_x = area.x + space::TEXT;
    // rows end at the prose width or three columns before the edge; `esc` always ends three columns before it
    let end = width.saturating_sub(usize::from(space::GAP_R)).min(usize::from(space::TEXT + space::ACT_ROW));
    let tw = u16::try_from(text_cols(end)).unwrap_or(0);
    let head_w = width.saturating_sub(usize::from(space::ACT_ESC + space::TEXT));
    let labels: Vec<&str> = TABS.iter().map(|(_, name)| *name).collect();
    let open = TABS.iter().position(|(t, _)| *t == state.tab);
    let tabs = parts::tabs(&labels, open, head_w).spans;
    let header = parts::spread(tabs, vec![dim_span("esc")], head_w);
    let head_rect = Rect::new(text_x, top, u16::try_from(head_w).unwrap_or(0), 1);
    frame.render_widget(Paragraph::new(RLine::from(header)), head_rect);
    let list_rows = rows.saturating_sub(3);
    if list_rows > 0 {
        match state.output {
            Some(job) => draw_output(frame, app, state, job, Rect::new(text_x, top + 2, tw, list_rows)),
            None => draw_list(frame, app, state, now, Rect::new(area.x, top + 2, area.width, list_rows), end),
        }
    }
    let pairs: Vec<(&str, &str)> = hints(app, state).into_iter().map(|(key, what)| (what, key)).collect();
    let keys = parts::keys_row(&pairs, usize::from(tw));
    frame.render_widget(Paragraph::new(keys), Rect::new(text_x, top + rows - 1, tw, 1));
}

/// What runs now, as the foot row shows it: `2 subagents · 1 shell`; empty when nothing runs.
pub fn counts(app: &App) -> String {
    let agents = app.agents.items().iter().filter(|l| l.state == AgentState::Running).count();
    let shells = app.jobs.iter().filter(|j| j.state == JobState::Running).count();
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let mut parts = Vec::new();
    if agents > 0 {
        parts.push(format!("{agents} subagent{}", plural(agents)));
    }
    if shells > 0 {
        parts.push(format!("{shells} shell{}", plural(shells)));
    }
    parts.join(" \u{b7} ")
}
