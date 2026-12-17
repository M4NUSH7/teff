//! The activity panel: subagents, shell commands and sessions in three tabs, in the place of the prompt.

#![allow(dead_code, reason = "the full screen opens the panel")]

use std::cmp::Reverse;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style as RStyle;
use ratatui::widgets::Paragraph;
use teff_core::protocol::{
    AgentId, Decision, JobId, JobInfo, JobOrigin, JobState, MessageKind, Op, OrchestratorInfo, OrchestratorState,
};
use teff_core::subagents::AgentState;
use teff_core::subagents::display::display_id;

use super::agents::AgentLine;
use super::app::App;
use super::block::Action;
use super::theme::Token;
use super::view::{clip, elapsed, spread, to_rline, width_of};
use super::{overlay, palette};
use crate::transcript::{Span, Style};

/// Columns between the panel's edge and the bar of a row; the text starts two columns after the bar.
const MARGIN: u16 = 1;
/// The widest a row grows.
const MAX_ROW: u16 = 104;
/// Rows a page key moves.
const PAGE: usize = 5;
/// Rows of the list the keys assume the panel shows.
const WINDOW: usize = 5;
/// Rows of the output that always stay reachable.
const MIN_BODY: usize = 4;
/// The column of an agent's name: wide enough for `implementor-12`.
const NAME_COLS: usize = 14;
/// From this many panel rows a padding row stands above and below.
const PAD_FROM: u16 = 9;

const TABS: [(Tab, &str); 3] = [(Tab::Subagents, "Subagents"), (Tab::Shell, "Shell"), (Tab::Sessions, "Sessions")];

/// The left and the right part of a row.
type Cells = (Vec<Span>, Vec<Span>);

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
            Tab::Sessions => app.orchestrators.len(),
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
            Tab::Sessions => app.orchestrators.get(self.cursor).map_or(ActivityKey::Taken, |o| {
                ActivityKey::Ops(vec![Op::SwitchOrchestrator { agent: o.agent.clone() }])
            }),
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

/// Rows the panel takes on a terminal of `rows` rows.
pub fn height(_app: &App, _state: &ActivityState, rows: u16) -> u16 {
    u16::max(8, rows / 3)
}

fn wall_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis()).unwrap_or(u64::MAX)
}

fn agent_cells(app: &App, l: &AgentLine, now: Instant) -> Cells {
    let (dot, style) = if l.pending.is_some() {
        ("?", Style::Agent)
    } else {
        match l.state {
            AgentState::Queued => ("\u{25cc}", Style::Dim),
            AgentState::Running => ("\u{25d0}", Style::Agent),
            AgentState::Done => ("\u{2713}", Style::Ok),
            AgentState::Failed => ("\u{2717}", Style::Err),
            AgentState::Interrupted => ("\u{25a0}", Style::Dim),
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
    let mut left = vec![Span::new(dot, style), Span::plain("  "), Span::plain(format!("{name}{} ", " ".repeat(pad)))];
    if let Some(id) = app.agents.display_of(&l.agent) {
        left.push(Span::new(format!("{id}  "), Style::Dim));
    }
    left.push(Span::new(activity, Style::Dim));
    let span = l.ended.unwrap_or(now).saturating_duration_since(l.started);
    (left, vec![Span::new(elapsed(span), Style::Dim)])
}

fn job_cells(job: &JobInfo, now_ms: u64) -> Cells {
    let (dot, style) = match &job.state {
        JobState::Running => ("\u{25d0}", Style::Agent),
        JobState::Done { exit: 0 } => ("\u{2713}", Style::Ok),
        JobState::Killed => ("\u{25a0}", Style::Dim),
        _ => ("\u{2717}", Style::Err),
    };
    let command = if job.masked {
        Span::new("hidden command", Style::Dim)
    } else {
        Span::plain(job.command.lines().next().unwrap_or(""))
    };
    let left = vec![Span::new(dot, style), Span::plain("  "), command];
    let who = match &job.origin {
        JobOrigin::User => "you".to_owned(),
        JobOrigin::Agent(Some(agent)) => agent.0.clone(),
        JobOrigin::Agent(None) => "lead".to_owned(),
    };
    let mut right = vec![Span::new(who, Style::Dim), Span::plain("  ")];
    match &job.state {
        JobState::Done { exit } if *exit != 0 => right.push(Span::new(format!("exit {exit}  "), Style::Err)),
        JobState::TimedOut => right.push(Span::new("timed out  ", Style::Err)),
        JobState::Failed { .. } => right.push(Span::new("failed  ", Style::Err)),
        _ => {}
    }
    let end = job.ended_ms.unwrap_or(now_ms);
    right.push(Span::new(elapsed(Duration::from_millis(end.saturating_sub(job.started_ms))), Style::Dim));
    (left, right)
}

fn session_cells(info: &OrchestratorInfo, current: bool, peers: &[teff_core::protocol::SessionId]) -> Cells {
    let word = match info.state {
        OrchestratorState::Working => "working",
        OrchestratorState::Verifying => "verifying",
        OrchestratorState::HandingOff => "handing off",
        OrchestratorState::Stopped => "stopped",
        OrchestratorState::Expired => "expired",
    };
    let id = display_id('O', &info.session, peers);
    let mark = if current { "\u{25aa}" } else { " " };
    let left = vec![Span::new(mark, Style::Primary), Span::plain("  "), Span::plain(format!("{} {word} {id}", info.n))];
    (left, Vec::new())
}

/// What a tab lists: a note above, the selectable rows, a note below.
struct Listing {
    lead: Option<&'static str>,
    cells: Vec<Cells>,
    trail: Option<&'static str>,
}

fn listing(app: &App, tab: Tab, now: Instant) -> Listing {
    match tab {
        Tab::Subagents => {
            let cells: Vec<Cells> = sorted_agents(app).into_iter().map(|l| agent_cells(app, l, now)).collect();
            Listing { lead: cells.is_empty().then_some("No subagents"), cells, trail: None }
        }
        Tab::Shell => {
            let ms = wall_ms();
            let mut cells: Vec<Cells> = sorted_jobs(app).into_iter().map(|j| job_cells(j, ms)).collect();
            let lead = cells.is_empty().then_some("No shell commands");
            cells.push((vec![Span::plain("+ Open a terminal")], Vec::new()));
            Listing { lead, cells, trail: None }
        }
        Tab::Sessions => {
            let peers = app.agents.peers();
            let cells: Vec<Cells> = app
                .orchestrators
                .iter()
                .map(|o| session_cells(o, app.current_orchestrator.as_ref() == Some(&o.agent), &peers))
                .collect();
            let note = "One session. /orchestrator starts another";
            let lead = cells.is_empty().then_some(note);
            let trail = (cells.len() == 1).then_some(note);
            Listing { lead, cells, trail }
        }
    }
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
        Tab::Sessions => none,
    }
}

fn put(frame: &mut Frame, spans: &[Span], at: Rect) {
    frame.render_widget(Paragraph::new(to_rline(spans)), at);
}

fn note(text: &str, width: usize) -> Vec<Span> {
    clip(vec![Span::new(text, Style::Dim)], width)
}

/// The output of the open job: its command, then the last rows that fit, following the end.
fn draw_output(frame: &mut Frame, app: &App, state: &ActivityState, job: JobId, at: Rect) {
    if at.height == 0 {
        return;
    }
    let width = usize::from(at.width);
    let masked = app.jobs.iter().any(|j| j.id == job && j.masked);
    let title = app.jobs.iter().find(|j| j.id == job).map_or("", |j| j.command.lines().next().unwrap_or(""));
    let title = if masked { "hidden command" } else { title };
    put(frame, &clip(vec![Span::new(title, Style::Bold)], width), Rect::new(at.x, at.y, at.width, 1));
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

/// The rows of the open tab in `at`, the selected one barred; the window follows the cursor.
fn draw_list(frame: &mut Frame, app: &App, state: &ActivityState, now: Instant, at: Rect) {
    let list = listing(app, state.tab, now);
    let lead = usize::from(list.lead.is_some());
    let total = lead + list.cells.len() + usize::from(list.trail.is_some());
    let rows = usize::from(at.height);
    let cursor = state.cursor.min(list.cells.len().saturating_sub(1));
    let shown = cursor + lead;
    let mut first = state.top.min(total.saturating_sub(rows));
    if shown < first {
        first = shown;
    } else if shown >= first + rows {
        first = shown + 1 - rows;
    }
    let text = usize::from(at.width.saturating_sub(2));
    for (k, i) in (first..total.min(first + rows)).enumerate() {
        let y = at.y + u16::try_from(k).unwrap_or(0);
        let rect = Rect::new(at.x, y, at.width, 1);
        let line = match i.checked_sub(lead).and_then(|c| list.cells.get(c).map(|cells| (c, cells))) {
            Some((c, (left, right))) => {
                overlay::row(to_rline(left).spans, to_rline(right).spans, at.width, c == cursor)
            }
            None => {
                let words = if i < lead { list.lead } else { list.trail };
                let mut spans = vec![Span::plain("  ")];
                spans.extend(note(words.unwrap_or(""), text));
                to_rline(&spans)
            }
        };
        frame.render_widget(Paragraph::new(line), rect);
    }
}

/// Draws the panel in `area`.
pub fn draw(frame: &mut Frame, area: Rect, app: &App, state: &ActivityState, now: Instant) {
    if area.width < 8 || area.height < 4 {
        return;
    }
    if let Some(bg) = palette::surface(Token::Raised) {
        frame.buffer_mut().set_style(area, RStyle::default().bg(bg));
    }
    let pad = u16::from(area.height >= PAD_FROM);
    let top = area.y + pad;
    let rows = area.height - 2 * pad;
    let list_width = (area.width - 2 * MARGIN).min(MAX_ROW);
    let (lx, tx, tw) = (area.x + MARGIN, area.x + MARGIN + 2, list_width - 2);
    let mut tabs = Vec::new();
    for (i, (tab, name)) in TABS.iter().enumerate() {
        if i > 0 {
            tabs.push(Span::plain("  "));
        }
        tabs.push(Span::new(*name, if *tab == state.tab { Style::Bold } else { Style::Dim }));
    }
    let header = spread(tabs, vec![Span::new("esc", Style::Dim)], usize::from(tw));
    put(frame, &header, Rect::new(tx, top, tw, 1));
    let list_rows = rows.saturating_sub(3);
    if list_rows > 0 {
        match state.output {
            Some(job) => draw_output(frame, app, state, job, Rect::new(tx, top + 2, tw, list_rows)),
            None => draw_list(frame, app, state, now, Rect::new(lx, top + 2, list_width, list_rows)),
        }
    }
    let mut keys = Vec::new();
    for (key, what) in hints(app, state) {
        if !keys.is_empty() {
            keys.push(Span::plain("  "));
        }
        keys.push(Span::new(key, Style::Primary));
        keys.push(Span::new(format!(" {what}"), Style::Dim));
    }
    put(frame, &clip(keys, usize::from(tw)), Rect::new(tx, top + rows - 1, tw, 1));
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
