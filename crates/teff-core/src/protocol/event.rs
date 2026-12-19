//! `Event`: what the engine sends to a front end.

use serde::{Deserialize, Serialize};

use super::{
    ActivityPhase, AgentId, CallId, GateVerdict, MessageInfo, OutputStyle, PermissionMode, RequestId, Role,
    SessionId, TaskId, TextKind, ToolStatus, TurnId,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Event {
    SessionStarted {
        session: SessionId,
        /// Project name.
        project: String,
        branch: Option<String>,
        mode: PermissionMode,
        output_style: OutputStyle,
        /// `provider/model` the orchestrator role would pick now; `None` when there is none.
        #[serde(default)]
        model: Option<String>,
        /// `low|medium|high`, only when the model takes an effort level.
        #[serde(default)]
        effort: Option<String>,
    },
    TurnStarted {
        turn: TurnId,
    },
    TurnEnded {
        turn: TurnId,
    },
    /// The `{role} {verb} {target}` status line.
    Status {
        role: Role,
        task: Option<TaskId>,
        verb: String,
        target: String,
        reason: Option<String>,
    },
    ToolStarted {
        call: CallId,
        role: Role,
        task: Option<TaskId>,
        tool: String,
        target: String,
    },
    ToolFinished {
        call: CallId,
        status: ToolStatus,
        duration_ms: u64,
        summary: Option<String>,
    },
    /// Streamed in pieces; `done` closes the block.
    Text {
        kind: TextKind,
        text: String,
        done: bool,
    },
    /// Full before and after text; rendering is the front end's job.
    Diff {
        path: String,
        old: String,
        new: String,
    },
    ApprovalRequested {
        request: RequestId,
        call: Option<CallId>,
        /// One-line description.
        action: String,
        reason: String,
    },
    Denied {
        action: String,
        reason: String,
    },
    Plan {
        tasks: u32,
        understanding: String,
        #[serde(default)]
        steps: Vec<String>,
        #[serde(default)]
        revision: u32,
    },
    Gate {
        verdict: GateVerdict,
        weight: f32,
        missing: Vec<String>,
        conflicts: Vec<String>,
    },
    SubagentQueued {
        agent: AgentId,
        role: Role,
        task: Option<TaskId>,
        /// The agent's session, for its display id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<SessionId>,
    },
    SubagentStarted {
        agent: AgentId,
        role: Role,
        task: Option<TaskId>,
        /// The agent's session, for its display id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<SessionId>,
    },
    SubagentStopped {
        agent: AgentId,
        ok: bool,
        summary: String,
    },
    Commit {
        subject: String,
        branch: String,
        sha: String,
    },
    Usage {
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        reasoning: u64,
        cost_usd: f64,
        /// Fraction of the context window in use, 0 to 1.
        context_used: f32,
        model: String,
    },
    Paused {
        reason: String,
        /// RFC 3339 timestamp.
        until: Option<String>,
    },
    Resumed,
    Error {
        message: String,
    },
    SessionEnded,
    ContextReport {
        report: ContextReport,
    },
    CommandList {
        commands: Vec<CommandInfo>,
    },
    Menu {
        menu: String,
        title: String,
        columns: Vec<String>,
        rows: Vec<MenuRow>,
        keys: Vec<MenuKey>,
        footer: Option<String>,
        selected: Option<String>,
        #[serde(default)]
        search: Option<MenuSearch>,
        #[serde(default)]
        empty: Option<MenuEmpty>,
        #[serde(default)]
        tabs: Vec<MenuTab>,
        #[serde(default)]
        tab: usize,
    },
    MenuClosed {
        menu: String,
    },
    /// Text the engine puts into the prompt for the user to complete and send.
    PromptDraft {
        text: String,
    },
    /// The `/stats` screen; a newer one with the same `menu` replaces it in place.
    StatsView {
        view: StatsView,
    },
    /// The permission mode actually changed (Shift+Tab, `/mode`, an approved yolo switch).
    ModeChanged {
        mode: PermissionMode,
    },
    /// The agent's phase changed (never sent twice in a row with the same phase and detail).
    Activity {
        phase: ActivityPhase,
        /// The tool's target for `Reading`, `Editing` and `Working`.
        #[serde(default)]
        detail: Option<String>,
    },
    /// An event of a subagent, wrapped so a front end can tell whose it is.
    Agent {
        agent: AgentId,
        event: Box<Event>,
    },
    /// Every orchestrator of this run and which one is current; sent at session start and
    /// after every change.
    Orchestrators {
        list: Vec<OrchestratorInfo>,
        current: AgentId,
    },
    /// The current orchestrator changed; the front end takes `to` as its session.
    OrchestratorSwitched {
        from: AgentId,
        to: AgentId,
    },
    /// The engine asks the front end to focus an agent (from `/agents`).
    FocusAgent {
        agent: AgentId,
    },
    /// A mailbox message was posted or changed state.
    AgentMessage {
        message: MessageInfo,
    },
    // [SOT:tui:status-note] A keyed note on the status line (`harness: 2 off`, `wave W2 3/5`, `ci: ...`); empty text removes it.
    StatusNote {
        key: String,
        text: String,
    },
    /// A command of the shell jobs list started, changed or ended; a newer one with the same id replaces it.
    Job {
        job: JobInfo,
    },
    /// A piece of the output of a job, in answer to `Op::JobOutput`; `end` closes it.
    JobOutput {
        job: JobId,
        text: String,
        end: bool,
    },
    // [SOT:protocol:tool-tail] The last rows of a failed tool, sent right before its `ToolFinished`.
    ToolTail {
        call: CallId,
        text: String,
    },
    /// Until when the question of a helper waits for an answer; `id` is the id of its `AgentMessage`.
    ReplyDeadline {
        id: String,
        /// Milliseconds since 1970 in UTC.
        until_ms: i64,
    },
}

/// One orchestrator session of the run, for the session strip.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrchestratorInfo {
    /// `orchestrator-{n}`.
    pub agent: AgentId,
    pub n: u32,
    pub session: SessionId,
    pub state: OrchestratorState,
    /// RFC 3339.
    pub started: String,
    pub stopped: Option<String>,
    pub expires: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestratorState {
    Working,
    Verifying,
    HandingOff,
    Stopped,
    Expired,
}

/// What a row of the `/` list is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandKind {
    #[default]
    Command,
    Child,
    Skill,
    Setting,
    Agent,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInfo {
    pub name: String,
    pub summary: String,
    /// The first-argument options the command takes (`/model` -> the roles).
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub kind: CommandKind,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub canonical: Option<String>,
    #[serde(default)]
    pub hidden: bool,
    /// One note per entry of `args`; may be empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arg_notes: Vec<String>,
}

impl CommandInfo {
    /// One command row: name and summary, every other field at its default.
    pub fn new(name: &str, summary: &str) -> Self {
        Self { name: name.into(), summary: summary.into(), ..Self::default() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuRow {
    pub key: String,
    pub cells: Vec<String>,
    pub dim: bool,
    /// Enter on the row opens this editor.
    #[serde(default)]
    pub prompt: Option<MenuPrompt>,
    /// The group heading the row sits under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// A short note at the right of the row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "RowMark::is_none")]
    pub mark: RowMark,
    /// The row is changed with the arrow keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<Control>,
    /// The value differs from the default.
    #[serde(default, skip_serializing_if = "is_false")]
    pub changed: bool,
    /// One line of help for the row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A mark in front of a row: the model in use, a setting that is on or off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowMark {
    #[default]
    None,
    On,
    Off,
    /// Works, with something to look at.
    Warn,
    /// Does not work.
    Fail,
}

impl RowMark {
    fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlKind {
    Toggle,
    Slider,
}

/// One position of a control: the text a save sends and the words shown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlStop {
    pub value: String,
    pub label: String,
}

/// A value changed with the arrow keys: a toggle or a slider over `stops`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Control {
    pub kind: ControlKind,
    pub stops: Vec<ControlStop>,
    /// `None`: the value in use is not a stop.
    #[serde(default)]
    pub current: Option<usize>,
    #[serde(default)]
    pub recommended: Option<usize>,
    /// A value can also be typed.
    #[serde(default)]
    pub typed: bool,
    /// The menu key a save sends; `enter` unless the row says otherwise.
    pub key: String,
}

/// One tab of a menu; `run` is the command line that opens it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuTab {
    pub label: String,
    pub run: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobOrigin {
    User,
    /// `None`: the lead agent.
    Agent(Option<AgentId>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Running,
    Done { exit: i32 },
    TimedOut,
    Killed,
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobInfo {
    pub id: JobId,
    pub origin: JobOrigin,
    pub command: String,
    pub masked: bool,
    pub background: bool,
    pub state: JobState,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuPrompt {
    pub label: String,
    pub initial: String,
    pub secret: bool,
    /// A short list the editor cycles with Left and Right.
    #[serde(default)]
    pub choices: Vec<String>,
}

/// A search box over a menu: the typed query and the hint shown when it is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuSearch {
    pub query: String,
    pub hint: String,
}

/// The empty branch of a menu: one status line, one action key and the CLI equivalent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuEmpty {
    pub status: String,
    pub key: Option<String>,
    pub action: Option<String>,
    pub cli: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuKey {
    pub key: String,
    pub label: String,
    pub prompt: Option<MenuPrompt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuAct {
    pub menu: String,
    pub row: Option<String>,
    pub key: String,
    pub input: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Menu {
    pub menu: String,
    pub title: String,
    pub columns: Vec<String>,
    pub rows: Vec<MenuRow>,
    pub keys: Vec<MenuKey>,
    pub footer: Option<String>,
    pub selected: Option<String>,
    #[serde(default)]
    pub search: Option<MenuSearch>,
    #[serde(default)]
    pub empty: Option<MenuEmpty>,
    #[serde(default)]
    pub tabs: Vec<MenuTab>,
    #[serde(default)]
    pub tab: usize,
}

impl From<Menu> for Event {
    fn from(m: Menu) -> Self {
        Event::Menu {
            menu: m.menu,
            title: m.title,
            columns: m.columns,
            rows: m.rows,
            keys: m.keys,
            footer: m.footer,
            selected: m.selected,
            search: m.search,
            empty: m.empty,
            tabs: m.tabs,
            tab: m.tab,
        }
    }
}

/// How a span of a `/stats` line is coloured; plain numbers carry no colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatsTone {
    Plain,
    Dim,
    Ok,
    Warn,
    Path,
    Err,
    Agent,
    Shell,
    Number,
    Line,
}

/// One part of the context bar: its name, its tokens, its share of the window in thousandths and its colour.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BarPart {
    pub label: String,
    pub tokens: u64,
    pub permille: u16,
    pub tone: StatsTone,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsSpan {
    pub text: String,
    pub tone: StatsTone,
}

/// A section title (`section`), or a label with its value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsViewLine {
    pub key: String,
    pub section: bool,
    pub label: String,
    pub value: Vec<StatsSpan>,
}

/// The `/stats` screen: values only, one per line, under section titles. Keys arrive as
/// `Op::MenuAction { menu, row, key }`; `row` is the key of the selected line.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsView {
    pub menu: String,
    pub title: String,
    pub keys: Vec<MenuKey>,
    pub lines: Vec<StatsViewLine>,
    pub footer: String,
    pub selected: Option<String>,
    #[serde(default)]
    pub tabs: Vec<MenuTab>,
    #[serde(default)]
    pub tab: usize,
    /// The period of the numbers, as a slider.
    #[serde(default)]
    pub period: Option<Control>,
    /// The parts of the context, in the order of the bar; empty when the screen has no bar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bar: Vec<BarPart>,
}

/// The seven non-overlapping sources of context, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextCategory {
    System,
    Tools,
    Instructions,
    Vocabulary,
    Memory,
    Messages,
    ToolResults,
}

impl ContextCategory {
    pub const ALL: [Self; 7] = [
        Self::System,
        Self::Tools,
        Self::Instructions,
        Self::Vocabulary,
        Self::Memory,
        Self::Messages,
        Self::ToolResults,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextRow {
    pub category: ContextCategory,
    pub tokens: u64,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextReport {
    pub model: String,
    pub window: u64,
    pub used: u64,
    pub rows: Vec<ContextRow>,
    pub cached_prefix: u64,
    pub prefix: u64,
    pub compact_at: f32,
}
