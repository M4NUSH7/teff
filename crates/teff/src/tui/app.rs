//! Shell state and key handling. Pure: events and keys in, ops and finished lines out.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use teff_core::commands;
use teff_core::protocol::{
    ActivityPhase, AgentId, ApprovalDecision, CallId, CommandInfo, Event, ImageInput, JobId, JobInfo, MenuTab, Op,
    OrchestratorInfo, Decision, MessageKind, OutputStyle, PermissionMode, RequestId, Role, StatsView, TextKind,
    JobState,
};
use teff_core::trouble;
use teff_core::when;

use super::ShellInfo;
use super::agents::{AgentList, Pending};
use super::attach::{self, AttachError, ClipboardFn};
use super::block::{Block, NoteTone, PlanNote, UserState};
use super::complete;
use super::focus::{self, Focus};
use super::input::Input;
use super::menu::{MenuState, Reaction};
use super::prompt::{self, Room};
use super::prompt_box::Question;
use super::select::SelectState;
use super::shell_mode::{self, ShellSubmit};
use super::stats_view;
use super::theme::Token;
use super::view::MARKER;
use super::welcome::{self, Welcome};
use super::{orb, phrases};
use crate::diff::DiffView;
use crate::transcript::{Builder, Line, LineKind, Span, Style, Totals, diff_lines};

/// How long a first Ctrl+C waits for the second.
pub const QUIT_WINDOW: Duration = Duration::from_secs(2);
/// How long an attach error stays in the live area.
const NOTICE_WINDOW: Duration = Duration::from_secs(4);
/// How long the short answer of a command stands under the prompt.
const NOTICE_FOR: Duration = Duration::from_millis(3500);
/// How long the way to stop an answer stands on the working line after `esc`.
const HINT_FOR: Duration = Duration::from_secs(2);
/// The words of the note for an answer that came with nothing in it.
const EMPTY_WHAT: &str = "The model sent an empty answer";
const EMPTY_WHY: &str = "It ended without text and without a tool.";
const EMPTY_NEXT: &str = "send the message again, or /model to use another one";
/// The note that stands under an answer `ctrl+c` stopped.
const STOPPED_WHAT: &str = "You stopped this answer";
const STOPPED_NEXT: &str = "send a message to go on";
/// What the working line of the full screen says for a handoff.
const HANDING_OVER: &str = "Handing over";
/// The words of the refusal of `/terminal` while teff works.
const TERMINAL_WAITS: &str = "A terminal opens when the answer has ended";
/// Columns one Left or Right press moves a clipped diff.
const DIFF_STEP: i32 = 8;
/// Columns before an agent message's text: the orb and a space.
pub const AGENT_GUTTER: usize = orb::WIDTH + 1;
/// Ticks (of 100 ms) between redraws of the agents' clocks when no turn runs.
const IDLE_TICKS: u32 = 10;

/// The keyword the indicator shows for a phase.
pub fn phase_word(phase: ActivityPhase) -> &'static str {
    match phase {
        ActivityPhase::Thinking => "thinking",
        ActivityPhase::Writing => "writing",
        ActivityPhase::Working => "working",
        ActivityPhase::Reading => "reading",
        ActivityPhase::Editing => "editing",
        ActivityPhase::Orchestrating => "orchestrating",
        ActivityPhase::Compacting => "compacting",
        ActivityPhase::HandingOff => "handing off",
        ActivityPhase::Waiting => "waiting",
        ActivityPhase::Retrying => "retrying",
        ActivityPhase::Paused => "paused",
        ActivityPhase::Idle => "idle",
    }
}

/// The running turn, for the working indicator.
pub struct Turn {
    pub since: Instant,
    /// The random start of the turn's status phrases.
    pub seed: u64,
    /// Output tokens counted before the turn.
    output_base: u64,
    /// Characters streamed since the last `Usage`, not yet counted as tokens.
    streamed: usize,
    /// The phase keyword (`thinking`, `reading`, ...) and its detail.
    pub phase: String,
    pub detail: String,
}

/// What a note says: its tone and its three parts.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Said {
    tone: NoteTone,
    what: String,
    why: String,
    next: String,
}

impl Said {
    fn new(tone: NoteTone, what: &str, why: &str, next: &str) -> Said {
        Said { tone, what: what.to_owned(), why: why.to_owned(), next: next.to_owned() }
    }

    /// The parts of a text of the form `what: why; next: step`; a text without them is all `what`.
    fn of(tone: NoteTone, text: &str) -> Said {
        let parts = trouble::split(text);
        let why = parts.why.unwrap_or_default();
        Said { tone, what: parts.what, why, next: parts.next.unwrap_or_default() }
    }
}

/// A note of the running turn, held until the turn ends so that a repeat is counted.
struct Held {
    said: Said,
    count: u32,
}

pub struct Approval {
    pub request: RequestId,
    pub action: String,
    pub reason: String,
    /// Asked by a subagent, which outlives an orchestrator switch.
    pub from_agent: bool,
}

/// What a key press produced.
#[derive(Default)]
pub struct Out {
    pub ops: Vec<Op>,
    /// Finished lines for the scrollback.
    pub lines: Vec<Line>,
}

pub struct App {
    pub builder: Builder,
    pub project: String,
    pub branch: Option<String>,
    /// Status-line notes by key, from `Event::StatusNote`.
    pub notes: std::collections::BTreeMap<String, String>,
    pub mode: PermissionMode,
    pub role: Role,
    pub subagents_running: u32,
    pub subagents_max: u32,
    /// The orchestrator's model when the session started, until a call reports one.
    pub session_model: Option<String>,
    pub approvals: VecDeque<Approval>,
    pub input: Input,
    /// Reads the clipboard's image; tests put a stand-in here.
    pub clipboard: ClipboardFn,
    pub turn_running: bool,
    pub ended: bool,
    /// The commands of the last `CommandList`, for `/` completion.
    pub commands: Vec<CommandInfo>,
    /// Which completion Tab takes.
    pub complete_sel: usize,
    /// The open menu, which takes the keys while it is there.
    pub menu: Option<MenuState>,
    /// The `/stats` screen, which takes the keys while no menu is open over it.
    pub stats: Option<StatsView>,
    /// A clipped diff held in the live area until Esc or the next transcript line.
    pub diff: Option<DiffView>,
    /// The subagents of the run, in the order they started.
    pub agents: AgentList,
    /// The agent the screen follows; `None` shows the orchestrator.
    pub focus: Option<Focus>,
    /// The welcome box, printed once at `SessionStarted`; `None` once printed or when the
    /// shell runs without one.
    pub welcome: Option<Welcome>,
    /// The running turn; `None` when idle.
    pub turn: Option<Turn>,
    /// The welcome box a fresh session (`/new`, `/clear`) prints again.
    welcome_base: Option<Welcome>,
    /// Sessions started in this shell.
    sessions: u32,
    /// `/new` or `/clear` was sent: the next session starts on a cleared screen.
    fresh_pending: bool,
    /// The screen is to be cleared before the next lines.
    fresh_screen: bool,
    /// The last line sent to the scrollback was blank (true at the top of the screen).
    last_blank: bool,
    in_message: bool,
    /// Held lines are being released: the next `finish` treats them as turn lines.
    releasing: bool,
    ticks: u32,
    /// When each running tool call started.
    calls: HashMap<CallId, Instant>,
    width: u16,
    quit_armed: Option<Instant>,
    /// The last attach error and when it was raised.
    attach_notice: Option<(String, Instant)>,
    started: HashSet<String>,
    /// The run's orchestrators and the current one, for the strip; the strip shows with two or more.
    pub orchestrators: Vec<OrchestratorInfo>,
    pub current_orchestrator: Option<AgentId>,
    /// Lines of an orchestrator's buffer already shown, so a switch replays only what is new.
    replayed: HashMap<String, usize>,
    /// Turns started in this shell (`Event::TurnStarted`).
    #[allow(dead_code, reason = "kept for the screens that show the count")]
    pub turns: u32,
    /// When the app was created.
    #[allow(dead_code, reason = "kept for the screens that show the elapsed time")]
    pub since: Instant,
    /// The plan the agent last stated (`Event::Plan`).
    #[allow(dead_code, reason = "kept for the screens that show the plan")]
    pub plan: Option<PlanNote>,
    /// The paths changed so far, in first-change order (`Event::Diff`).
    #[allow(dead_code, reason = "kept for the screens that list the changed files")]
    pub changed: Vec<String>,
    /// The welcome box of the session, kept after it is printed, for the first screen.
    #[allow(dead_code, reason = "the first screen reads it")]
    pub welcome_info: Option<Welcome>,
    /// The shell commands of the run, from `Event::Job`, one entry per id.
    #[allow(dead_code, reason = "the activity panel reads it")]
    pub jobs: Vec<JobInfo>,
    /// The output of one job as last sent: its id, the text and whether it ended.
    #[allow(dead_code, reason = "the activity panel reads it")]
    pub job_text: Option<(JobId, String, bool)>,
    /// The choice made with the arrow keys on the first waiting question.
    #[allow(dead_code, reason = "the prompt box reads it")]
    pub ask_choice: Option<usize>,
    /// When the first waiting question came up; `None`: long ago.
    pub ask_since: Option<Instant>,
    /// A question of the screen itself, which is asked before those of the engine.
    pub asking: Option<Question>,
    /// The state of the menu overlay.
    #[allow(dead_code, reason = "the select overlay reads it")]
    pub select: SelectState,
    /// The tabs of the last menu that opened, to tell a change of tab from a new menu.
    select_tabs: Vec<MenuTab>,
    /// The answer to a save while an overlay is open, and when it came.
    #[allow(dead_code, reason = "the select overlay reads it")]
    pub menu_note: Option<(String, Instant)>,
    /// The app runs in the full screen.
    #[allow(dead_code, reason = "the full screen sets it")]
    pub full: bool,
    /// Messages sent while an answer runs, in order, until their turn starts.
    pub queued: Vec<String>,
    /// The end time of a short pause, whose seconds count down on each draw.
    pause_until: Option<String>,
    /// The position of the pause note of the current turn; `None` until a pause comes.
    pause_note: Option<usize>,
    /// A command was sent and its answer has not come yet.
    command_open: bool,
    /// The text of a command's answer, or of an error, that comes in pieces.
    text_buf: String,
    /// The short answer of a command, its tone and when it came.
    answered: Option<(String, NoteTone, Instant)>,
    /// The open command's one-line answers are rows now (a second line came).
    say_rows: bool,
    /// When `esc` came during an answer.
    esc_at: Option<Instant>,
    /// The notes of the running turn, in the order they came.
    held: Vec<Held>,
    /// The running turn showed a text, a tool or a note.
    turn_content: bool,
    /// `ctrl+c` stopped the running answer.
    stopped: bool,
    /// The answer to the trust question of the first screen.
    trust: Option<bool>,
    /// The room left in the model's window.
    room: Room,
}

impl App {
    pub fn new(info: &ShellInfo) -> Self {
        let mut builder = Builder::new(info.style);
        builder.set_text_indent(AGENT_GUTTER as u16);
        App {
            builder,
            project: String::new(),
            branch: None,
            mode: PermissionMode::Manual,
            role: Role::Orchestrator,
            subagents_running: 0,
            subagents_max: info.subagents_max,
            session_model: None,
            approvals: VecDeque::new(),
            input: Input::new(),
            clipboard: attach::from_clipboard,
            turn_running: false,
            ended: false,
            commands: Vec::new(),
            complete_sel: 0,
            menu: None,
            stats: None,
            diff: None,
            agents: AgentList::default(),
            focus: None,
            welcome: None,
            turn: None,
            welcome_base: None,
            sessions: 0,
            fresh_pending: false,
            fresh_screen: false,
            last_blank: true,
            in_message: false,
            releasing: false,
            ticks: 0,
            calls: HashMap::new(),
            width: 80,
            quit_armed: None,
            attach_notice: None,
            started: HashSet::new(),
            orchestrators: Vec::new(),
            current_orchestrator: None,
            replayed: HashMap::new(),
            notes: std::collections::BTreeMap::new(),
            turns: 0,
            since: Instant::now(),
            plan: None,
            changed: Vec::new(),
            welcome_info: None,
            jobs: Vec::new(),
            job_text: None,
            ask_choice: None,
            ask_since: None,
            asking: None,
            select: SelectState::default(),
            select_tabs: Vec::new(),
            menu_note: None,
            full: false,
            queued: Vec::new(),
            pause_until: None,
            pause_note: None,
            command_open: false,
            text_buf: String::new(),
            answered: None,
            say_rows: false,
            esc_at: None,
            held: Vec::new(),
            turn_content: false,
            stopped: false,
            trust: None,
            room: Room::default(),
        }
    }

    /// The short answer of a command and its tone, until a few seconds pass or the next key.
    #[allow(dead_code, reason = "the notice under the prompt reads it")]
    pub fn notice_of(&self, now: Instant) -> Option<(String, NoteTone)> {
        self.answered
            .as_ref()
            .filter(|(_, _, at)| now.duration_since(*at) <= NOTICE_FOR)
            .map(|(words, tone, _)| (words.clone(), *tone))
    }

    /// Whether the working line says that `ctrl+c` stops the answer, after an `esc` during it.
    #[allow(dead_code, reason = "the working line reads it")]
    pub fn stop_hint(&self, now: Instant) -> bool {
        self.esc_at.is_some_and(|at| now.duration_since(at) <= HINT_FOR)
    }

    /// The title of the terminal: `teff`, or `teff: {name}` once the session has a name.
    pub fn title(&self) -> String {
        match self.notes.get("session.name").filter(|name| !name.is_empty()) {
            Some(name) => format!("teff: {name}"),
            None => "teff".to_owned(),
        }
    }

    /// The answer to the trust question of the first screen: `Some(true)` for Trust; `None` until it is answered.
    pub fn trust_answer(&self) -> Option<bool> {
        self.trust
    }

    /// Refuses a terminal while teff works, with a notice under the prompt; false when nothing runs.
    pub fn refuse_terminal(&mut self) -> bool {
        if !self.turn_running {
            return false;
        }
        self.answered = Some((TERMINAL_WAITS.to_owned(), NoteTone::Warn, Instant::now()));
        true
    }

    /// The background commands that run now.
    fn background_running(&self) -> Vec<&JobInfo> {
        self.jobs.iter().filter(|j| j.background && j.state == JobState::Running).collect()
    }

    /// The question before teff ends while background commands run; `None` when none does.
    fn quit_question(&self) -> Option<Question> {
        let running = self.background_running();
        if running.is_empty() {
            return None;
        }
        let name = |job: &JobInfo| if job.masked { "a hidden command".to_owned() } else { job.command.clone() };
        let subject = running.iter().take(3).map(|j| name(j)).collect::<Vec<_>>().join(", ");
        let noun = if running.len() == 1 { "command" } else { "commands" };
        Some(Question {
            title: format!("Stop {} background {noun} and quit?", running.len()),
            subject,
            reason: "A background command ends when teff does.".to_owned(),
            buttons: vec![('q', "Quit".to_owned()), ('s', "Stay".to_owned())],
            due: None,
            accent: Token::Warn,
        })
    }

    /// The note of `said` as the marker line of its block.
    fn note_line(&mut self, said: &Said, count: u32) -> Line {
        let block = Block::Note { tone: said.tone, what: said.what.clone(), why: said.why.clone(), next: said.next.clone(), count };
        self.builder.enable_sink().borrow_mut().put(LineKind::Status, block)
    }

    // [SOT:tui:note-of-event] a note stands where it happened; held notes that follow each other are counted, and any other row puts them in
    /// Puts a note in the conversation: at once, or held until the next row of the turn (or its end) so that a repeat is counted.
    fn note(&mut self, said: Said) -> Vec<Line> {
        self.turn_content = true;
        if !self.turn_running {
            return vec![self.note_line(&said, 1)];
        }
        match self.held.iter_mut().find(|h| h.said == said) {
            Some(held) => held.count += 1,
            None => self.held.push(Held { said, count: 1 }),
        }
        Vec::new()
    }

    /// The held notes of the running turn, put in the conversation now, in the order they came.
    fn flush_held(&mut self) -> Vec<Line> {
        let mut lines = Vec::new();
        for held in std::mem::take(&mut self.held) {
            lines.push(self.note_line(&held.said, held.count));
        }
        lines
    }

    /// The notes a turn leaves when it ends: those held, the stop, or the empty answer.
    fn end_of_turn(&mut self) -> Vec<Line> {
        let mut lines = self.flush_held();
        if std::mem::take(&mut self.stopped) {
            lines.push(self.note_line(&Said::new(NoteTone::Warn, STOPPED_WHAT, "", STOPPED_NEXT), 1));
        }
        if !std::mem::take(&mut self.turn_content) && lines.is_empty() {
            lines.push(self.note_line(&Said::new(NoteTone::Warn, EMPTY_WHAT, EMPTY_WHY, EMPTY_NEXT), 1));
        }
        lines
    }

    /// The message that waited for its turn becomes an ordinary one.
    fn dequeue(&mut self) -> Vec<Line> {
        if self.queued.is_empty() {
            return Vec::new();
        }
        let text = self.queued.remove(0);
        let mut lines = Vec::new();
        if !self.last_blank {
            lines.push(Line::new(LineKind::Status, Vec::new()));
        }
        let block = Block::User { text, agent: None, state: UserState::Sent };
        lines.push(self.builder.enable_sink().borrow_mut().put(LineKind::Status, block));
        lines.push(Line::new(LineKind::Status, Vec::new()));
        lines
    }

    /// What a text does in the full screen: the answer of a command is a notice or a note, an error is a note; `None` when the builder takes it.
    // [SOT:cmd:say-rows] a second one-line answer of an open command turns its lines into plain rows
    fn on_text(&mut self, kind: TextKind, whole: &str) -> Option<Vec<Line>> {
        let said = whole.trim();
        if said.is_empty() {
            return Some(Vec::new());
        }
        let tone = if kind == TextKind::Error { NoteTone::Err } else { NoteTone::Ok };
        let parts = trouble::split(said);
        if parts.next.is_none() && !said.contains('\n') && self.command_open && !self.turn_running {
            let held_answer = self.answered.as_ref().is_some_and(|(_, held, _)| *held != NoteTone::Warn);
            if kind == TextKind::Finding && (self.say_rows || held_answer) {
                let mut out = Vec::new();
                let mut rows = Vec::new();
                match self.answered.take() {
                    Some((held, NoteTone::Ok, _)) => rows.push(held),
                    Some((held, NoteTone::Err, _)) => out.extend(self.note(said_of_error(NoteTone::Err, &held))),
                    // a held notice of another tone stays held until the command ends
                    other => self.answered = other,
                }
                rows.push(said.to_owned());
                self.say_rows = true;
                let lines: Vec<Line> = rows
                    .into_iter()
                    .map(|text| Line { slot: Some(0), ..Line::new(LineKind::Finding, vec![Span::plain(text)]) })
                    .collect();
                let block = Block::Lines(lines);
                out.push(self.builder.enable_sink().borrow_mut().put(LineKind::Status, block));
                return Some(out);
            }
            if kind == TextKind::Error && self.say_rows {
                return Some(self.note(said_of_error(tone, said)));
            }
            self.answered = Some((said.to_owned(), tone, Instant::now()));
            return Some(Vec::new());
        }
        if kind == TextKind::Error || parts.next.is_some() {
            return Some(self.note(said_of_error(tone, said)));
        }
        None
    }

    /// The project's name, empty until `SessionStarted`.
    #[allow(dead_code, reason = "read by the prompt box")]
    pub fn project(&self) -> &str {
        &self.project
    }

    /// The git branch, when one is known.
    #[allow(dead_code, reason = "read by the prompt box")]
    pub fn branch(&self) -> Option<&str> {
        self.branch.as_deref()
    }

    /// The question that stands in place of the prompt, when there is one.
    pub fn question(&self) -> Option<Question> {
        if self.asking.is_some() {
            return self.asking.clone();
        }
        let first = self.approvals.front()?;
        let helper = first.action.split_once(": ").filter(|_| first.from_agent);
        let (title, subject) = match helper {
            Some((name, action)) => (format!("{name} asks"), action),
            None => ("Allow this?".to_owned(), first.action.as_str()),
        };
        let due = helper
            .and_then(|(name, _)| self.agents.get(&AgentId(name.to_owned())))
            .and_then(|line| line.pending.as_ref())
            .and_then(|pending| pending.due);
        Some(Question {
            title,
            subject: subject.to_owned(),
            reason: first.reason.clone(),
            buttons: vec![('y', "Once".to_owned()), ('a', "Always".to_owned()), ('n', "No".to_owned())],
            due,
            accent: if helper.is_some() { Token::Agent } else { Token::Warn },
        })
    }

    /// Answers the question with the button of this key; returns what the engine is told.
    pub fn answer(&mut self, button: char) -> Vec<Op> {
        self.ask_choice = None;
        self.ask_since = None;
        if let Some(question) = self.asking.take() {
            // the question of the screen itself: what the pressed button says is what happens
            let word = question.buttons.iter().find(|(key, _)| *key == button).map_or("", |(_, word)| word.as_str());
            return match word {
                "Trust" => {
                    self.trust = Some(true);
                    Vec::new()
                }
                "Not now" => {
                    self.trust = Some(false);
                    Vec::new()
                }
                "Quit" => vec![Op::Shutdown],
                _ => Vec::new(),
            };
        }
        let decision = match button {
            'y' => ApprovalDecision::AllowOnce,
            'a' => ApprovalDecision::AllowAlways,
            _ => ApprovalDecision::Deny,
        };
        let Some(first) = self.approvals.pop_front() else { return Vec::new() };
        self.ask_since = self.approvals.front().map(|_| Instant::now());
        vec![Op::Approval { request: first.request, decision }]
    }

    /// The welcome box printed at the first `SessionStarted` and again for a fresh session.
    pub fn set_welcome(&mut self, welcome: Option<Welcome>) {
        self.welcome_base.clone_from(&welcome);
        self.welcome = welcome;
    }

    /// True once when a fresh session (`/new`, `/clear`) started: the front end clears the
    /// screen before the lines that follow (its welcome box).
    pub fn take_fresh_screen(&mut self) -> bool {
        std::mem::take(&mut self.fresh_screen)
    }

    /// Output tokens of the running turn: those reported, plus an estimate (4 characters a
    /// token) of the text streamed since the last report.
    pub fn turn_tokens(&self) -> u64 {
        self.turn.as_ref().map_or(0, |t| {
            self.builder.totals().output.saturating_sub(t.output_base) + t.streamed as u64 / 4
        })
    }

    /// The terminal width: the next diff is laid out for it, and a live one follows it.
    pub fn set_width(&mut self, width: u16) {
        self.width = width;
        self.builder.set_width(width);
        if let Some(diff) = self.diff.as_mut() {
            diff.resize(width);
        }
    }

    /// Moves the live diff into the scrollback at its current offset.
    pub fn commit_diff(&mut self) -> Vec<Line> {
        self.diff.take().map_or_else(Vec::new, |d| diff_lines(&d))
    }

    /// Takes in one engine event; returns the lines it finished.
    pub fn on_event(&mut self, ev: &Event) -> Vec<Line> {
        self.room.observe(ev);
        let mut lines = self.apply(ev);
        let mut fresh = self.builder.take_diff();
        if let Some(focus) = self.focus.as_mut()
            && !matches!(ev, Event::Agent { .. })
            && let Some(clipped) = fresh.take()
        {
            focus.hold(diff_lines(&clipped));
        }
        if !lines.is_empty() {
            // the next transcript line commits the diff that was waiting
            let mut done = self.commit_diff();
            done.append(&mut lines);
            lines = done;
        }
        if fresh.is_some() {
            self.diff = fresh;
        }
        self.finish(lines)
    }

    /// Lines on their way to the scrollback: an agent message (a finding or question during a
    /// turn; a command's output outside one is not the agent speaking) gets the orb gutter and a
    /// blank line before it, and the last line is remembered for the next blank.
    fn finish(&mut self, lines: Vec<Line>) -> Vec<Line> {
        let in_turn = std::mem::take(&mut self.releasing) || self.turn_running || self.focus.is_some();
        let mut out = Vec::with_capacity(lines.len() + 1);
        for line in lines {
            let message = in_turn
                && matches!(line.kind, LineKind::Finding | LineKind::Question)
                && line.agent.is_none();
            let line = if message {
                if !self.in_message && !self.last_blank {
                    out.push(Line::new(LineKind::Status, Vec::new()));
                }
                agent_line(line, !self.in_message)
            } else {
                line
            };
            self.in_message = message;
            // A block marker has no text of its own but stands for rows.
            self.last_blank = line.slot.is_none() && line.spans.iter().all(|s| s.text.trim().is_empty());
            out.push(line);
        }
        out
    }

    /// Shows the working indicator from now, `thinking` until an `Activity` says otherwise;
    /// one already showing keeps its clock.
    fn start_indicator(&mut self) {
        if self.turn.is_none() {
            self.turn = Some(Turn {
                since: Instant::now(),
                seed: phrases::seed(),
                output_base: self.builder.totals().output,
                streamed: 0,
                phase: phase_word(ActivityPhase::Thinking).to_owned(),
                detail: String::new(),
            });
        }
    }

    /// A new session after `/new` or `/clear`: the screen clears, the welcome box shows again
    /// and the usage and live state start over.
    fn fresh_session(&mut self, style: OutputStyle) {
        self.fresh_screen = true;
        self.last_blank = true;
        self.in_message = false;
        self.welcome.clone_from(&self.welcome_base);
        // The old agent views and held lines go, and their blocks with them.
        if self.builder.has_sink() {
            self.builder.sink().borrow_mut().clear();
        }
        self.builder = Builder::new(style);
        self.builder.set_text_indent(AGENT_GUTTER as u16);
        self.builder.set_width(self.width);
        self.agents.clear();
        self.focus = None;
        self.approvals.clear();
        self.ask_choice = None;
        self.calls.clear();
        self.diff = None;
        self.turn = None;
        self.turn_running = false;
        self.plan = None;
        self.changed.clear();
        if self.full {
            self.turns = 0;
        }
        self.queued.clear();
        self.pause_until = None;
        self.pause_note = None;
        self.held.clear();
        self.command_open = false;
        self.answered = None;
        self.say_rows = false;
    }

    /// The active model's short name (after its provider): the latest `Usage.model`, else
    /// `SessionStarted.model`, else `no model`.
    pub fn model_name(&self) -> String {
        let latest = self.totals().model;
        let session = self.session_model.as_deref().filter(|_| self.focus.is_none());
        let id = Some(latest.as_str())
            .filter(|m| !m.is_empty())
            .or(session.filter(|m| !m.is_empty()));
        match id {
            Some(id) => id.rsplit('/').next().unwrap_or(id).to_owned(),
            None => "no model".to_owned(),
        }
    }

    /// When a running tool call started.
    pub fn call_started(&self, call: &CallId) -> Option<Instant> {
        self.calls.get(call).copied()
    }

    /// The builder whose open line and running tools are on screen: the focused agent's
    /// own, else the session's.
    pub fn shown(&self) -> &Builder {
        self.focus
            .as_ref()
            .and_then(|f| self.builder.agent_view(&f.agent))
            .unwrap_or(&self.builder)
    }

    /// The figures of the mode line: the focused agent's from its wrapped `Usage`, else the
    /// session's.
    pub fn totals(&self) -> Totals {
        match &self.focus {
            Some(f) => self
                .builder
                .agent_view(&f.agent)
                .map(|b| b.totals().clone())
                .unwrap_or_default(),
            None => self.builder.totals().clone(),
        }
    }

    /// The screen follows `agent`: a rule, then what it did so far; its events print live
    /// from here and the orchestrator's are held.
    pub(super) fn focus_on(&mut self, agent: &AgentId) -> Vec<Line> {
        let role = self
            .agents
            .get(agent)
            .map_or_else(|| focus::role_of(agent), |l| l.role);
        let display = self.agents.display_of(agent);
        let rule = match self.focus.as_mut() {
            Some(f) => {
                f.retarget(agent.clone(), role);
                f.set_display(display);
                f.rule()
            }
            None => {
                let mut f = Focus::new(agent.clone(), role);
                f.set_display(display);
                let rule = f.rule();
                self.focus = Some(f);
                rule
            }
        };
        self.agents.deselect();
        self.builder.set_focus(Some(agent));
        let mut lines = self.commit_diff();
        if !self.last_blank || !lines.is_empty() {
            lines.push(Line::new(LineKind::Status, Vec::new()));
        }
        lines.push(rule);
        lines.extend(self.builder.agent_lines(agent).iter().cloned());
        lines
    }

    /// The screen shows the orchestrator again: a rule, then the lines held meanwhile.
    fn unfocus(&mut self) -> Vec<Line> {
        let Some(focus) = self.focus.take() else {
            return Vec::new();
        };
        self.builder.set_focus(None);
        self.releasing = true;
        let mut lines = self.commit_diff();
        lines.extend(focus.back("orchestrator"));
        lines
    }

    fn apply(&mut self, ev: &Event) -> Vec<Line> {
        let mut head = Vec::new();
        self.agents.on_event(ev);
        let asking = self.approvals.front().map(|a| a.request.clone());
        // the answer to a save or a refusal, while an overlay is open, shows in the overlay and not in the transcript
        if self.full
            && !self.turn_running
            && (self.menu.is_some() || self.stats.is_some())
            && let Some((rows, refused)) = menu_answer(ev)
        {
            self.menu_note = Some((rows.first().cloned().unwrap_or_default(), Instant::now()));
            self.select.note = Some(rows.join("\n"));
            self.select.refused = refused;
            return head;
        }
        // the end of a `!` run names its command again, so the start is not drawn
        if self.full && matches!(ev, Event::Text { kind: TextKind::Shell, done: false, .. }) {
            return head;
        }
        // an error is a note, and the answer of a command is a notice, a note or rows of the conversation
        if self.full
            && let Event::Text { kind, text, done } = ev
            && (*kind == TextKind::Error || (self.command_open && !self.turn_running && matches!(kind, TextKind::Finding | TextKind::Question)))
        {
            self.text_buf.push_str(text);
            if !*done {
                return head;
            }
            let whole = std::mem::take(&mut self.text_buf);
            if let Some(lines) = self.on_text(*kind, &whole) {
                return lines;
            }
            return self.builder.push(&Event::Text { kind: *kind, text: whole, done: true });
        }
        // the lines the builder makes of an event that became a note are dropped
        let mut intercepted = false;
        let mut tail: Vec<Line> = Vec::new();
        match ev {
            Event::SessionStarted {
                project,
                branch,
                mode,
                output_style,
                model,
                effort,
                ..
            } => {
                self.in_message = false;
                self.sessions += 1;
                self.notes.remove("session.name");
                if self.sessions > 1 && std::mem::take(&mut self.fresh_pending) {
                    self.fresh_session(*output_style);
                }
                self.project.clone_from(project);
                self.branch.clone_from(branch);
                self.mode = *mode;
                self.builder.set_style(*output_style);
                self.session_model.clone_from(model);
                if let Some(mut info) = self.welcome.take() {
                    info.model.clone_from(model);
                    info.effort.clone_from(effort);
                    self.welcome_info = Some(info.clone());
                    // [SOT:tui:new-session-frame] the first screen is chosen by the screen kind
                    head = if self.full {
                        self.builder.enable_sink();
                        self.builder.welcome_slot(&info)
                    } else {
                        welcome::lines(&info, self.width)
                    };
                }
            }
            Event::TurnStarted { .. } => {
                self.turns = self.turns.saturating_add(1);
                self.turn_running = true;
                self.start_indicator();
                self.held.clear();
                self.turn_content = false;
                self.stopped = false;
                self.pause_note = None;
                self.say_rows = false;
                self.command_open = false;
                if self.full {
                    head.extend(self.dequeue());
                }
            }
            Event::Activity { phase, detail } => {
                if *phase == ActivityPhase::Idle {
                    self.turn = None;
                } else {
                    self.start_indicator();
                    if let Some(t) = self.turn.as_mut() {
                        let word = if self.full && *phase == ActivityPhase::HandingOff { HANDING_OVER } else { phase_word(*phase) };
                        t.phase = word.to_owned();
                        t.detail = detail.clone().unwrap_or_default();
                    }
                }
            }
            Event::Text { text, .. } => {
                if let Some(t) = self.turn.as_mut() {
                    t.streamed += text.len();
                }
            }
            Event::Usage { .. } => {
                if let Some(t) = self.turn.as_mut() {
                    t.streamed = 0;
                }
            }
            Event::TurnEnded { .. } => {
                self.in_message = false;
                self.turn_running = false;
                self.turn = None;
                if self.full {
                    self.queued.retain(|text| !text.starts_with('/'));
                    self.pause_until = None;
                    tail = self.end_of_turn();
                }
            }
            Event::Status { role, verb, target, .. } => {
                self.role = *role;
                if self.full && verb == "compacted" {
                    let said = compaction_said(target);
                    head.extend(self.flush_held());
                    head.push(self.note_line(&said, 1));
                    self.turn_content = true;
                    intercepted = true;
                }
            }
            Event::Error { message } if self.full => {
                head.extend(self.note(said_of_error(NoteTone::Err, message)));
                intercepted = true;
            }
            Event::Denied { action, reason } if self.full => {
                head.extend(self.note(denied_said(action, reason)));
                intercepted = true;
            }
            // [SOT:tui:pause-block] one pause note per turn, rewritten in place
            Event::Paused { reason, until } if self.full => {
                head.extend(self.flush_held());
                self.pause_until = until.as_deref().and_then(|ts| short_pause_left(ts).map(|_| ts.to_owned()));
                let said = paused_said(reason, until.as_deref());
                let mut line = self.note_line(&said, 1);
                line.kind = LineKind::Pause;
                if self.pause_note.is_some() {
                    line.spans.push(Span::plain(""));
                } else {
                    self.pause_note = line.slot.map(|id| id as usize);
                }
                head.push(line);
                self.turn_content = true;
                intercepted = true;
            }
            Event::Resumed if self.full => {
                head.extend(self.flush_held());
                self.pause_until = None;
                let said = Said::new(NoteTone::Info, "Resumed", "", "");
                if self.pause_note.is_some() {
                    let mut line = self.note_line(&said, 1);
                    line.kind = LineKind::Pause;
                    line.spans.push(Span::plain(""));
                    head.push(line);
                } else {
                    head.push(self.note_line(&said, 1));
                }
                self.turn_content = true;
                intercepted = true;
            }
            Event::ToolStarted { call, role, .. } => {
                self.calls.insert(call.clone(), Instant::now());
                self.role = *role;
            }
            Event::SubagentStarted { agent, .. } => {
                if self.started.insert(agent.0.clone()) {
                    self.subagents_running += 1;
                }
            }
            Event::SubagentStopped { agent, .. } => {
                if self.started.remove(&agent.0) {
                    self.subagents_running = self.subagents_running.saturating_sub(1);
                }
            }
            Event::ApprovalRequested {
                request,
                action,
                reason,
                ..
            } => self.approvals.push_back(Approval {
                request: request.clone(),
                action: action.clone(),
                reason: reason.clone(),
                from_agent: false,
            }),
            Event::Agent { agent, event } => {
                if let Event::ApprovalRequested { request, action, reason, .. } = &**event {
                    self.approvals.push_back(Approval {
                        request: request.clone(),
                        action: format!("{}: {action}", agent.0),
                        reason: reason.clone(),
                        from_agent: true,
                    });
                }
            }
            Event::Orchestrators { list, current } => {
                self.orchestrators.clone_from(list);
                self.current_orchestrator = Some(current.clone());
                self.sync_orchestrator_args();
            }
            Event::OrchestratorSwitched { .. } => {
                // the turn the old orchestrator was running is cancelled; the new one is idle
                self.in_message = false;
                self.turn_running = false;
                self.turn = None;
                self.approvals.retain(|a| a.from_agent);
            }
            Event::FocusAgent { agent } => head = self.focus_on(agent),
            Event::StatusNote { key, text } => {
                if text.is_empty() {
                    self.notes.remove(key);
                } else {
                    self.notes.insert(key.clone(), text.clone());
                }
            }
            Event::ModeChanged { mode } => self.mode = *mode,
            Event::CommandList { commands } => {
                self.commands.clone_from(commands);
                self.sync_orchestrator_args();
            }
            Event::Menu { selected, .. } => {
                if let Some(newer) = MenuState::from_event(ev) {
                    let tab = newer.tab;
                    let other_tab = self.menu.as_ref().is_some_and(|open| open.tab != tab);
                    match self.menu.as_mut() {
                        Some(open) if open.id == newer.id => {
                            open.replace_with(newer, selected.is_some());
                        }
                        _ => {
                            // only a change of tab keeps the search and the cursors of the overlay
                            if newer.tabs.is_empty() || newer.tabs != self.select_tabs {
                                let note = self.select.note.take();
                                let refused = self.select.refused;
                                self.select = SelectState { note, refused, ..SelectState::default() };
                            }
                            self.select_tabs.clone_from(&newer.tabs);
                            self.menu = Some(newer);
                        }
                    }
                    if other_tab
                        && selected.is_none()
                        && let Some(open) = self.menu.as_mut().filter(|m| m.tab == tab)
                    {
                        self.select.put_back(open);
                    }
                }
            }
            Event::PromptDraft { text } => {
                self.input.clear();
                self.input.insert_str(text);
            }
            Event::MenuClosed { menu } => {
                if self.menu.as_ref().is_some_and(|m| m.id == *menu) {
                    self.menu = None;
                }
                if self.stats.as_ref().is_some_and(|v| v.menu == *menu) {
                    self.stats = None;
                }
            }
            Event::StatsView { view } => {
                let mut view = view.clone();
                // A screen that names no line keeps the cursor on the line it was on.
                if view.selected.is_none() {
                    view.selected = self
                        .stats
                        .as_ref()
                        .and_then(|old| old.selected.clone())
                        .filter(|key| view.lines.iter().any(|l| &l.key == key));
                }
                self.stats = Some(view);
            }
            Event::ToolFinished { call, .. } => {
                self.calls.remove(call);
            }
            Event::Plan { understanding, steps, .. } => {
                self.plan = Some(PlanNote { understanding: understanding.clone(), steps: steps.clone() });
            }
            Event::Diff { path, .. } => {
                if !self.changed.contains(path) {
                    self.changed.push(path.clone());
                }
            }
            Event::Job { job } => {
                let was_running = self.jobs.iter().any(|j| j.id == job.id && j.state == JobState::Running);
                match self.jobs.iter_mut().find(|j| j.id == job.id) {
                    // an entry that has ended never goes back to running
                    Some(known) if known.state != JobState::Running && job.state == JobState::Running => {}
                    Some(known) => known.clone_from(job),
                    None => self.jobs.push(job.clone()),
                }
                if self.full && was_running && job.background && job.state != JobState::Running {
                    head.extend(self.flush_held());
                    head.push(self.note_line(&job_said(job), 1));
                }
            }
            Event::JobOutput { job, text, end } => self.job_text = Some((*job, text.clone(), *end)),
            Event::SessionEnded => {
                self.ended = true;
                self.agents.clear();
            }
            _ => {}
        }
        if self.approvals.front().map(|a| &a.request) != asking.as_ref() {
            self.ask_choice = None;
            self.ask_since = self.approvals.front().map(|_| Instant::now());
        }
        // the held notes stand before the row that enters now
        let mut before = if self.full && self.turn_running && (is_content(ev) || matches!(ev, Event::ApprovalRequested { .. })) { self.flush_held() } else { Vec::new() };
        let mut pushed = self.builder.push(ev);
        if intercepted && pushed.last().is_some_and(|l| matches!(l.kind, LineKind::Error | LineKind::Denied | LineKind::Pause | LineKind::Status)) {
            pushed.pop();
        }
        if self.full && self.turn_running && (!pushed.is_empty() || is_content(ev)) {
            self.turn_content = true;
        }
        before.extend(pushed);
        let mut pushed = before;
        if let Some(focus) = self.focus.as_mut()
            && !matches!(ev, Event::Agent { .. })
        {
            if matches!(ev, Event::ApprovalRequested { .. } | Event::Error { .. }) {
                // never hidden: printed at once, named
                if let Some(first) = pushed.first_mut() {
                    first.spans.insert(0, Span::new("orchestrator ", Style::Dim));
                }
            } else if self.turn_running || matches!(ev, Event::TurnEnded { .. }) {
                focus.hold(std::mem::take(&mut pushed));
            }
        }
        head.extend(pushed);
        head.extend(tail);
        if let Event::OrchestratorSwitched { to, .. } = ev {
            head.extend(self.replay(to));
        }
        head
    }

    /// `/orchestrator` and `/orchestrator-kill` complete to the numbers of the orchestrators that exist.
    fn sync_orchestrator_args(&mut self) {
        let numbers: Vec<String> = self.orchestrators.iter().map(|o| o.n.to_string()).collect();
        for command in &mut self.commands {
            if matches!(command.name.as_str(), "orchestrator" | "orchestrator-kill") {
                command.args.clone_from(&numbers);
            }
        }
    }

    /// What `agent` said while it was not current and was not shown yet.
    fn replay(&mut self, agent: &AgentId) -> Vec<Line> {
        let lines = self.builder.agent_lines(agent);
        let seen = self.replayed.get(&agent.0).copied().unwrap_or(0).min(lines.len());
        let fresh = lines[seen..].to_vec();
        self.replayed.insert(agent.0.clone(), lines.len());
        fresh
    }

    /// Time-driven state: the quit window. True when the screen should be drawn again: every
    /// tick while a turn runs (the indicator moves), about once a second for the clocks of
    /// agents that outlive the turn, and when the quit notice goes.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self
            .quit_armed
            .is_some_and(|t| now.duration_since(t) > QUIT_WINDOW)
        {
            self.quit_armed = None;
            changed = true;
        }
        if self
            .attach_notice
            .as_ref()
            .is_some_and(|(_, t)| now.duration_since(*t) > NOTICE_WINDOW)
        {
            self.attach_notice = None;
            changed = true;
        }
        if self
            .menu_note
            .as_ref()
            .is_some_and(|(_, t)| now.duration_since(*t) > NOTICE_WINDOW)
        {
            self.menu_note = None;
            self.select.note = None;
            self.select.refused = false;
            changed = true;
        }
        if self.answered.as_ref().is_some_and(|(_, _, at)| now.duration_since(*at) > NOTICE_FOR) {
            self.answered = None;
            changed = true;
        }
        if self.esc_at.is_some_and(|at| now.duration_since(at) > HINT_FOR) {
            self.esc_at = None;
            changed = true;
        }
        self.ticks = self.ticks.wrapping_add(1);
        changed
            || self.turn.is_some()
            || self.pause_until.is_some()
            || ((!self.agents.is_empty() || self.orchestrators.len() > 1) && self.ticks.is_multiple_of(IDLE_TICKS))
    }

    /// Seconds left of the running short pause, while one is on.
    pub fn pause_seconds(&self) -> Option<i64> {
        self.pause_until
            .as_deref()
            .and_then(|until| when::seconds_until(until, when::now_ms()))
            .map(|left| left.max(0))
    }

    /// The one-line notice for the live area.
    pub fn notice(&self, now: Instant) -> Option<&'static str> {
        self.quit_armed
            .filter(|t| now.duration_since(*t) <= QUIT_WINDOW)
            .map(|_| "press ctrl+c again to quit")
    }

    /// The answer to a save once no overlay is left to show it.
    pub fn closed_menu_note(&self) -> Option<&str> {
        self.menu_note
            .as_ref()
            .filter(|_| self.menu.is_none() && self.stats.is_none())
            .map(|(text, _)| text.as_str())
    }

    /// The line an attach error leaves in the live area, until the next key or a few seconds.
    pub fn attach_notice(&self, now: Instant) -> Option<&str> {
        self.attach_notice
            .as_ref()
            .filter(|(_, t)| now.duration_since(*t) <= NOTICE_WINDOW)
            .map(|(text, _)| text.as_str())
    }

    /// A handoff or a compaction runs: the working line shows without a turn.
    fn working_apart(&self) -> bool {
        self.full
            && self.turn.as_ref().is_some_and(|t| {
                t.phase.eq_ignore_ascii_case(HANDING_OVER) || t.phase.eq_ignore_ascii_case(phase_word(ActivityPhase::Compacting))
            })
    }

    pub fn on_paste(&mut self, text: &str) {
        if let Some(menu) = self.menu.as_mut() {
            menu.paste(text);
        } else if self.stats.is_some() {
            // The screen has no input to paste into.
        } else if self.approvals.is_empty() {
            if let Some(path) = attach::looks_like_image_path(text) {
                self.attached(attach::from_path(&path), Instant::now());
            } else {
                prompt::paste(&mut self.input, text);
            }
        }
    }

    /// Puts an image in the prompt, or raises the notice of why it could not be.
    fn attached(&mut self, found: Result<ImageInput, AttachError>, now: Instant) {
        match found {
            Ok(image) => self.input.attach(image),
            Err(e) => self.attach_notice = Some((e.to_string(), now)),
        }
    }

    /// Sends text as if typed and submitted.
    pub fn submit(&mut self, text: String) -> Out {
        let mut out = self.send(text, Vec::new());
        out.lines = self.finish(out.lines);
        out
    }

    fn send(&mut self, text: String, images: Vec<ImageInput>) -> Out {
        let mut out = Out::default();
        let mut notice = None;
        let text = if self.focus.is_some() && !text.starts_with('/') && !images.is_empty() {
            // subagents take text only: the images go back into the prompt box
            for image in images.iter().cloned() {
                self.input.attach(image);
            }
            notice = Some(Line::new(
                LineKind::Status,
                vec![Span::new("subagents take text only; the images stay attached", Style::Dim)],
            ));
            without_image_tokens(&text)
        } else {
            text
        };
        if text.trim().is_empty() {
            out.lines.extend(notice);
            return out;
        }
        if matches!(shell_mode::submit(&text), Some(ShellSubmit::Empty)) {
            out.lines.extend(notice);
            out.lines.push(Line::new(
                LineKind::Status,
                vec![Span::new("type a command after !", Style::Dim)],
            ));
            return out;
        }
        if !text.starts_with(['/', '!']) && let Some(why) = self.room.refusal(&text) {
            self.input.insert_str(&text);
            out.lines.push(Line::new(LineKind::Status, vec![Span::new(why, Style::Dim)]));
            return out;
        }
        out.lines = self.commit_diff();
        self.say_rows = false;
        let command = self.full && text.starts_with('/');
        if command {
            let rest = text.strip_prefix('/').unwrap_or_default();
            let (name, args) = rest.split_once(' ').unwrap_or((rest, ""));
            let target = complete::target(&self.commands, name, args);
            let quits = !commands::refuses_args(name, args)
                && (name.eq_ignore_ascii_case("quit") || target.as_deref() == Some("quit"));
            if quits && let Some(question) = self.quit_question() {
                self.asking = Some(question);
                self.ask_since = Some(Instant::now());
                return out;
            }
            // [SOT:tui:queued-command] a slash command typed while teff works waits for the answer to end
            if self.turn_running && !quits {
                self.queued.push(text.clone());
            }
            self.command_open = true;
            self.answered = None;
            self.text_buf.clear();
        }
        let gap = !out.lines.is_empty() || !self.last_blank;
        if command {
            // a command is never echoed: its answer is a notice, a note, a menu or its rows
        } else if self.full && self.turn_running && self.focus.is_none() && !text.starts_with('!') {
            // a message sent while teff works waits under the answer for its turn
            self.queued.push(text.clone());
        } else if self.full {
            // the full screen keeps the message as a block; the inline screen keeps its echo
            let agent = self.focus.as_ref().filter(|_| !text.starts_with('/')).map(|f| f.agent.0.clone());
            let sink = self.builder.enable_sink();
            if gap {
                out.lines.push(Line::new(LineKind::Status, Vec::new()));
            }
            out.lines.push(sink.borrow_mut().put(LineKind::Status, Block::User { text: text.clone(), agent, state: UserState::Sent }));
            out.lines.push(Line::new(LineKind::Status, Vec::new()));
        } else {
            out.lines.extend(echo(&text, gap));
        }
        out.lines.extend(notice);
        if let Some(ShellSubmit::Run(op)) = shell_mode::submit(&text) {
            out.ops.push(op);
            return out;
        }
        if let Some(focus) = self.focus.as_ref().filter(|_| !text.starts_with('/')) {
            out.ops.push(Op::AgentPrompt {
                agent: focus.agent.clone(),
                text,
            });
            return out;
        }
        out.ops.push(match text.strip_prefix('/') {
            Some(rest) => {
                let (name, args) = rest.split_once(' ').unwrap_or((rest, ""));
                let target = complete::target(&self.commands, name, args);
                if target.as_deref() == Some("new") && !commands::refuses_args(name, args) {
                    self.fresh_pending = true;
                }
                if name == "model" && args.split_whitespace().count() == 2 {
                    self.room.picking();
                }
                if target.as_deref() == Some("reply") || name == "reply" {
                    self.builder.reply_submitted(args);
                }
                Op::SlashCommand {
                    name: name.to_owned(),
                    args: args.to_owned(),
                }
            }
            None => {
                self.agents.on_prompt();
                Op::UserPrompt { images, text }
            }
        });
        out
    }

    /// A key on the question of an agent: `r` starts the reply in the input, `y` and `n` answer a
    /// deviation (any other message takes no answer). The agent list and the activity panel share it.
    pub(super) fn pending_key(&mut self, pending: &Pending, key: char) -> Option<Op> {
        match key {
            'r' => {
                self.agents.deselect();
                self.input.clear();
                self.input.insert_str(&format!("/reply {} ", pending.id));
                None
            }
            'y' | 'n' if pending.kind == MessageKind::Deviation => {
                let decision = if key == 'y' { Decision::Approve } else { Decision::Deny };
                self.builder.reply_sent(pending.id);
                Some(Op::AgentReply { id: pending.id, decision, text: String::new() })
            }
            _ => None,
        }
    }

    /// What a menu's answer to a key does to the app: choosing `new` from the `/session` menu starts a
    /// fresh screen like the typed command, `esc` closes the menu, and the op goes on.
    pub(super) fn menu_reaction(&mut self, reaction: Reaction) -> Vec<Op> {
        if let Some(Op::MenuAction { menu: id, row: Some(row), key, .. }) = &reaction.op
            && key == "enter"
            && complete::target(&self.commands, id, row).as_deref() == Some("new")
        {
            self.fresh_pending = true;
        }
        if let Some(Op::MenuAction { menu: id, key, .. }) = &reaction.op
            && matches!((id.as_str(), key.as_str()), ("models.scope", "enter") | ("models", "s" | "ctrl+s"))
        {
            self.room.picking();
        }
        if reaction.close {
            self.menu = None;
        }
        reaction.op.into_iter().collect()
    }

    /// Whether the input is a command name with matches to offer.
    fn completing(&self) -> bool {
        let typed = self.input.text();
        if self.full {
            complete::choices_full(&self.commands, &typed) > 0
        } else {
            !complete::matches(&self.commands, &typed).is_empty()
        }
    }

    pub fn on_key(&mut self, key: KeyEvent, now: Instant) -> Out {
        let mut out = self.key(key, now);
        out.lines = self.finish(out.lines);
        out
    }

    fn key(&mut self, key: KeyEvent, now: Instant) -> Out {
        let mut out = Out::default();
        if key.kind == KeyEventKind::Release {
            return out;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        // the short answer of a command goes with the next key
        self.answered = None;

        if ctrl && !alt && key.code == KeyCode::Char('o') && prompt::open_chip(self) {
            return out;
        }

        if ctrl && key.code == KeyCode::Char('c') {
            if self.turn_running || self.working_apart() {
                self.quit_armed = None;
                self.stopped |= self.full && self.turn_running;
                out.ops.push(Op::Interrupt);
            } else if self
                .quit_armed
                .is_some_and(|t| now.duration_since(t) <= QUIT_WINDOW)
            {
                self.quit_armed = None;
                match self.quit_question().filter(|_| self.full) {
                    Some(question) => {
                        self.asking = Some(question);
                        self.ask_since = Some(now);
                    }
                    None => out.ops.push(Op::Shutdown),
                }
            } else {
                self.quit_armed = Some(now);
            }
            return out;
        }
        self.quit_armed = None;
        self.attach_notice = None;

        if let Some(front) = self.approvals.front() {
            let decision = match key.code {
                KeyCode::Char('y' | 'Y') => Some(ApprovalDecision::AllowOnce),
                KeyCode::Char('a' | 'A') => Some(ApprovalDecision::AllowAlways),
                KeyCode::Char('n' | 'N') => Some(ApprovalDecision::Deny),
                _ => None,
            };
            if let Some(decision) = decision.filter(|_| !ctrl && !alt) {
                out.ops.push(Op::Approval {
                    request: front.request.clone(),
                    decision,
                });
                self.approvals.pop_front();
                self.ask_choice = None;
            }
            return out;
        }

        if let Some(menu) = self.menu.as_mut() {
            let reaction = menu.on_key(key);
            out.ops.extend(self.menu_reaction(reaction));
            return out;
        }

        if let Some(stats) = self.stats.as_mut() {
            out.ops.extend(stats_view::on_key(stats, key));
            return out;
        }

        if let Some(diff) = self.diff.as_mut().filter(|_| self.input.is_empty())
            && !ctrl
            && !alt
        {
            match key.code {
                KeyCode::Left => {
                    diff.scroll(-DIFF_STEP);
                    return out;
                }
                KeyCode::Right => {
                    diff.scroll(DIFF_STEP);
                    return out;
                }
                KeyCode::Esc => {
                    out.lines = self.commit_diff();
                    return out;
                }
                _ => {}
            }
        }

        if self.agents.is_selected() && !ctrl && !alt && !shift {
            match key.code {
                KeyCode::Char(c @ ('r' | 'y' | 'n')) if self.agents.pending_of_selected().is_some() => {
                    if let Some(pending) = self.agents.pending_of_selected().cloned() {
                        out.ops.extend(self.pending_key(&pending, c));
                    }
                    return out;
                }
                KeyCode::Up => {
                    self.agents.up();
                    return out;
                }
                KeyCode::Down => {
                    self.agents.down();
                    return out;
                }
                KeyCode::Esc => {
                    self.agents.deselect();
                    return out;
                }
                KeyCode::Enter => {
                    if let Some(agent) = self.agents.selected().cloned() {
                        out.lines = self.focus_on(&agent);
                    } else if self.agents.more_selected() {
                        self.agents.deselect();
                        out.ops.push(Op::SlashCommand {
                            name: "agents".to_owned(),
                            args: String::new(),
                        });
                    }
                    return out;
                }
                // any other key goes back to the input and is handled there
                _ => self.agents.deselect(),
            }
        }

        match key.code {
            KeyCode::Tab if self.completing() => {
                let typed = self.input.text();
                let taken = if self.full {
                    complete::completion_full(&self.commands, &typed, self.complete_sel)
                } else {
                    complete::completion(&self.commands, &typed, self.complete_sel)
                };
                if let Some(text) = taken {
                    self.input.clear();
                    self.input.insert_str(&text);
                    self.complete_sel = 0;
                }
            }
            KeyCode::Up if self.completing() => {
                self.complete_sel = self.complete_sel.saturating_sub(1);
            }
            KeyCode::Down if self.completing() => {
                let typed = self.input.text();
                let shown = if self.full {
                    complete::choices_full(&self.commands, &typed)
                } else {
                    complete::choices(&self.commands, &typed)
                };
                self.complete_sel = (self.complete_sel + 1).min(shown.saturating_sub(1));
            }
            KeyCode::Down if !self.agents.is_empty() && self.input.down_is_idle() => {
                self.agents.select_first();
            }
            KeyCode::Char('d') if ctrl => {
                if self.input.is_empty() {
                    out.ops.push(Op::Shutdown);
                } else {
                    self.input.key(key);
                }
            }
            // Alt+1..Alt+9 switch to that orchestrator
            KeyCode::Char(c @ '1'..='9') if alt && !ctrl => {
                let n = u32::from(c) - u32::from('0');
                if self.orchestrators.len() > 1 && self.orchestrators.iter().any(|o| o.n == n) {
                    out.ops.push(Op::SwitchOrchestrator { agent: AgentId(format!("orchestrator-{n}")) });
                }
            }
            // Alt+V reads the clipboard's image; Ctrl+V does too, else it is the terminal's text paste
            KeyCode::Char('v') if alt && !ctrl => {
                let found = (self.clipboard)();
                self.attached(found, now);
            }
            KeyCode::Char('v') if ctrl && !alt => match (self.clipboard)() {
                Err(AttachError::NoImage) => {
                    self.input.key(key);
                }
                found => self.attached(found, now),
            },
            KeyCode::BackTab => {
                let next = match self.mode {
                    PermissionMode::Manual => PermissionMode::Auto,
                    PermissionMode::Auto | PermissionMode::Yolo => PermissionMode::Manual,
                };
                out.ops.push(Op::SetMode { mode: next });
            }
            KeyCode::Enter if alt || shift || ctrl => self.input.newline(),
            KeyCode::Char('j') if ctrl => self.input.newline(),
            // a match chosen with Up/Down runs instead of what is typed
            KeyCode::Enter => {
                let typed = self.input.text();
                let entered = if self.full {
                    complete::enter_full(&self.commands, &typed, self.complete_sel)
                } else {
                    complete::enter(&self.commands, &typed, self.complete_sel)
                };
                match entered {
                    complete::Enter::Send(t) if t == typed => {
                        let images = self.input.images();
                        let text = self.input.take();
                        self.complete_sel = 0;
                        return self.send(text, images);
                    }
                    complete::Enter::Send(t) => {
                        self.input.clear();
                        self.complete_sel = 0;
                        return self.send(t, Vec::new());
                    }
                }
            }
            KeyCode::Esc if self.focus.is_some() && self.input.is_empty() => {
                let running = self
                    .focus
                    .as_ref()
                    .map(|f| &f.agent)
                    .filter(|a| self.agents.get(a).is_some_and(|l| l.state.active()));
                match running {
                    Some(agent) => out.ops.push(Op::AgentInterrupt {
                        agent: agent.clone(),
                    }),
                    None => out.lines = self.unfocus(),
                }
            }
            // esc stops nothing: it says what does
            KeyCode::Esc if self.full && self.turn_running => self.esc_at = Some(now),
            KeyCode::Esc => {
                self.input.clear();
                self.complete_sel = 0;
            }
            KeyCode::Up => self.input.up(),
            KeyCode::Down => self.input.down(),
            _ => {
                self.input.key(key);
                self.complete_sel = 0;
            }
        }
        out
    }
}

/// The rows an overlay shows as the answer of the engine, and whether it is a refusal.
fn menu_answer(ev: &Event) -> Option<(Vec<String>, bool)> {
    match ev {
        Event::Error { message } => error_rows(message),
        Event::Text { kind: TextKind::Error, text, .. } => error_rows(text),
        Event::Text { kind, text, .. } if !matches!(kind, TextKind::Shell | TextKind::ShellMasked) => {
            text.lines().map(str::trim).rfind(|l| !l.is_empty()).map(|last| (vec![last.to_owned()], false))
        }
        _ => None,
    }
}

/// What, why and next of an error text as three rows; only the parts it has.
fn error_rows(text: &str) -> Option<(Vec<String>, bool)> {
    let parts = trouble::split(text.trim());
    if parts.what.is_empty() {
        return None;
    }
    let mut rows = vec![parts.what];
    rows.extend(parts.why);
    rows.extend(parts.next);
    Some((rows, true))
}

/// Whether an event is something the answer of a turn is made of.
fn is_content(ev: &Event) -> bool {
    match ev {
        Event::Text { kind, text, .. } => *kind != TextKind::Reasoning && !text.trim().is_empty(),
        Event::ToolStarted { .. }
        | Event::ToolFinished { .. }
        | Event::SubagentQueued { .. }
        | Event::SubagentStarted { .. }
        | Event::AgentMessage { .. }
        | Event::Plan { .. }
        | Event::Diff { .. }
        | Event::Commit { .. }
        | Event::Agent { .. } => true,
        _ => false,
    }
}

/// The note of an error text; the empty answer is a warning and the others are failures.
fn said_of_error(tone: NoteTone, text: &str) -> Said {
    let mut said = Said::of(tone, text);
    if said.what == EMPTY_WHAT {
        said.tone = NoteTone::Warn;
    }
    said
}

/// The note of a refusal: the engine sends the bare target and a reason that may lack its next step.
fn denied_said(action: &str, reason: &str) -> Said {
    let parts = trouble::split(reason);
    let own = action.starts_with("Not run: ") || action.starts_with("Not changed: ");
    let plan = parts.what.contains("asks for a plan");
    let what = if own {
        action.to_owned()
    } else if plan {
        format!("Not changed: {action}")
    } else {
        format!("Not run: {action}")
    };
    let next = match parts.next {
        Some(next) => next,
        None => refusal_next(&parts.what).to_owned(),
    };
    let why = match parts.why {
        Some(why) => format!("{}: {why}", parts.what),
        None => parts.what,
    };
    Said { tone: NoteTone::Warn, what, why, next }
}

/// The next step of a refusal whose reason came without one.
fn refusal_next(why: &str) -> &'static str {
    if why.starts_with("Your rule ") && why.ends_with("never allows this.") {
        "/permissions shows the rule"
    } else if why.contains("asks for a plan") {
        "nothing to do; the model was told to write the plan first"
    } else if why == "You said no." {
        "tell teff what to do in its place"
    } else {
        ""
    }
}

/// Pauses shorter than this many seconds are told in seconds.
const SHORT_PAUSE_SECS: i64 = 120;

/// How many seconds are left when `until` is a short pause.
fn short_pause_left(until: &str) -> Option<i64> {
    when::seconds_until(until, when::now_ms()).filter(|left| *left < SHORT_PAUSE_SECS).map(|left| left.max(0))
}

/// The note of a pause: by a limit it names the clock the user reads, by the budget it is the whole text.
fn paused_said(reason: &str, until: Option<&str>) -> Said {
    let trouble::Trouble { what, why, next } = trouble::split(reason);
    let next = next.unwrap_or_default();
    if let Some(left) = until.and_then(short_pause_left) {
        let why = match why {
            Some(why) => format!("{what}: {why}"),
            None => what,
        };
        return Said { tone: NoteTone::Wait, what: format!("Paused for {left} s"), why, next };
    }
    match until.and_then(until_clock) {
        Some(clock) => {
            let why = match why {
                Some(why) => format!("{what}: {why}"),
                None => what,
            };
            Said { tone: NoteTone::Wait, what: format!("Paused until {clock}"), why, next }
        }
        None => Said { tone: NoteTone::Wait, what, why: why.unwrap_or_default(), next },
    }
}

/// `HH:MM` of an RFC 3339 timestamp in its own offset; ` UTC` is added for `Z` and `+00:00`.
fn until_clock(ts: &str) -> Option<String> {
    let (_, time) = ts.split_once(['T', 't', ' '])?;
    let hhmm = time.get(..5)?;
    if hhmm.as_bytes().get(2) != Some(&b':') {
        return None;
    }
    let zone = &time[hhmm.len()..];
    let utc = zone.ends_with('Z') || zone.ends_with('z') || zone.ends_with("+00:00");
    Some(if utc { format!("{hhmm} UTC") } else { hhmm.to_owned() })
}

/// The note of a compaction: the context before and after, in percent or in tokens.
fn compaction_said(target: &str) -> Said {
    let why = match target.split_once(" -> ") {
        Some((from, to)) if from.ends_with('%') && to.ends_with('%') => format!("It was {from} full and is now {to} full."),
        Some((from, to)) => {
            let (from, to) = (from.trim_end_matches(" tokens"), to.trim_end_matches(" tokens"));
            format!("It was {from} tokens and is now {to} tokens.")
        }
        None => target.to_owned(),
    };
    Said::new(NoteTone::Ok, "The context is smaller", &why, "")
}

/// The note of a background command that ended: its exit and how long it ran.
fn job_said(job: &JobInfo) -> Said {
    let took = duration_words(job.ended_ms.unwrap_or(job.started_ms).saturating_sub(job.started_ms));
    let (tone, why) = match &job.state {
        JobState::Done { exit } => (if *exit == 0 { NoteTone::Ok } else { NoteTone::Err }, format!("exit {exit} after {took}")),
        JobState::TimedOut => (NoteTone::Err, format!("timed out after {took}")),
        JobState::Killed => (NoteTone::Warn, format!("stopped after {took}")),
        JobState::Failed { reason } => (NoteTone::Err, format!("{reason} after {took}")),
        JobState::Running => (NoteTone::Info, String::new()),
    };
    let what = if job.masked { "Background command ended".to_owned() } else { format!("Background command ended: {}", job.command) };
    Said { tone, what, why, next: "ctrl+t shows its output".to_owned() }
}

/// `4s`, `2m 4s`, `1h 5m`.
fn duration_words(ms: u64) -> String {
    let secs = ms / 1000;
    let (hours, minutes, seconds) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

/// An agent message line with the orb gutter: the still orb on the block's first line, blank
/// columns under it on the others.
pub(super) fn agent_line(line: Line, first: bool) -> Line {
    let mut spans = if first {
        let mut orb = orb::still();
        orb.push(Span::plain(" "));
        orb
    } else {
        vec![Span::plain(" ".repeat(AGENT_GUTTER))]
    };
    spans.extend(line.spans);
    Line {
        spans,
        agent: Some(AGENT_GUTTER),
        ..line
    }
}

/// The user's line as it enters the scrollback: a blank line before it (`gap`, unless the
/// last line was blank already), `› text`, then a blank line.
pub(super) fn echo(text: &str, gap: bool) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    if gap {
        lines.push(Line::new(LineKind::Status, Vec::new()));
    }
    lines.extend(text
        .split('\n')
        .enumerate()
        .map(|(i, l)| {
            let lead = if i == 0 {
                Span::new(MARKER, Style::Primary)
            } else {
                Span::plain("  ")
            };
            Line::new(LineKind::Status, vec![lead, Span::plain(l)])
        }));
    lines.push(Line::new(LineKind::Status, Vec::new()));
    lines
}

/// `text` without its `[image n]` tokens, trimmed.
fn without_image_tokens(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("[image ") {
        let after = &rest[at + "[image ".len()..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && after[digits..].starts_with(']') {
            out.push_str(&rest[..at]);
            rest = &after[digits + 1..];
        } else {
            out.push_str(&rest[..at + 1]);
            rest = &rest[at + 1..];
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

#[cfg(test)]
mod notes_in_place {
    use super::*;
    use teff_core::protocol::TurnId;

    /// A full screen whose conversation is kept in blocks.
    fn screen() -> App {
        let info = ShellInfo { subagents_max: 0, style: OutputStyle::Efficient, initial_prompt: None, clear_on_start: false, resize_settle_ms: 0 };
        let mut app = App::new(&info);
        app.full = true;
        app.builder.enable_sink();
        app
    }

    /// The conversation as one word per block: `note:{what}:{count}`, `shell:{text}` or `row`.
    fn stand(app: &mut App, lines: &[Line]) -> Vec<String> {
        let sink = app.builder.enable_sink();
        let blocks: Vec<Block> = lines.iter().filter_map(|l| l.slot).filter_map(|id| sink.borrow_mut().take(id)).collect();
        blocks
            .iter()
            .map(|b| match b {
                Block::Note { what, count, .. } => format!("note:{what}:{count}"),
                Block::Shell { text, .. } => format!("shell:{text}"),
                _ => "row".to_owned(),
            })
            .collect()
    }

    fn refusal() -> Event {
        Event::Denied { action: "Not changed: notes.txt".into(), reason: trouble::build("You said no.", "", "tell teff what to do in its place") }
    }

    fn answer(words: &str) -> Event {
        Event::Text { kind: TextKind::Finding, text: words.into(), done: true }
    }

    fn started() -> Event {
        Event::TurnStarted { turn: TurnId::from("t1") }
    }

    fn ended() -> Event {
        Event::TurnEnded { turn: TurnId::from("t1") }
    }

    const NOTE: &str = "note:Not changed: notes.txt";

    /// Fails before the unit: the note was held to the end of the turn and stood under the answer.
    #[test]
    fn a_note_stands_before_the_answer_written_after_it() {
        let mut app = screen();
        let mut lines = Vec::new();
        for ev in [started(), refusal(), answer("The file stays as it is."), ended()] {
            lines.extend(app.on_event(&ev));
        }
        assert_eq!(stand(&mut app, &lines), vec![format!("{NOTE}:1"), "row".to_owned()]);
    }

    /// A question does not hide a refusal: the note stands in the conversation before the turn ends.
    #[test]
    fn a_note_stands_before_a_question() {
        let mut app = screen();
        let mut lines = Vec::new();
        let ask = Event::ApprovalRequested { request: "r1".into(), call: None, action: "git push origin main".into(), reason: "pushes outside the machine".into() };
        for ev in [started(), refusal(), ask] {
            lines.extend(app.on_event(&ev));
        }
        assert_eq!(stand(&mut app, &lines), vec![format!("{NOTE}:1")]);
    }

    /// Fails before the unit: the second refusal after an answer joined the first one and raised its count.
    #[test]
    fn the_same_note_twice_in_a_row_counts_and_after_a_row_stands_again() {
        let mut app = screen();
        let mut lines = Vec::new();
        for ev in [started(), refusal(), refusal(), answer("Done."), refusal(), ended()] {
            lines.extend(app.on_event(&ev));
        }
        assert_eq!(stand(&mut app, &lines), vec![format!("{NOTE}:2"), "row".to_owned(), format!("{NOTE}:1")]);
    }

    /// Fails before the unit: the start of the command was joined with its end, `! exit 7! exit 7`.
    #[test]
    fn a_command_the_user_runs_is_named_once() {
        let mut app = screen();
        let mut lines = Vec::new();
        lines.extend(app.on_event(&Event::Text { kind: TextKind::Shell, text: "! exit 7".into(), done: false }));
        lines.extend(app.on_event(&Event::Text { kind: TextKind::Shell, text: "! exit 7\nexit 7".into(), done: true }));
        assert_eq!(stand(&mut app, &lines), vec!["shell:! exit 7\nexit 7".to_owned()]);
    }
}
