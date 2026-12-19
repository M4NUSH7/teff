//! Event → transcript lines, shared by the TUI and the headless printer. Pure: no terminal I/O.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use teff_core::protocol::{AgentId, CallId, Event, GateVerdict, OutputStyle, Role, TextKind, ToolStatus};
use teff_core::protocol::{DecidedBy, MessageInfo, MessageKind, MessageStatus, SessionId};
use teff_core::subagents::display::{display_id, initial_of};
use teff_core::subagents::label_of;

use crate::diff::{DiffInput, DiffRow, DiffStyle, DiffView};
use crate::tui::{
    context_grid,
    highlight::{Stream, lexer},
    markdown,
};
use teff_core::protocol::ContextCategory;

use crate::tui::block::SinkRef;

pub mod diff_blocks;
pub mod intro_blocks;
pub mod md_blocks;
pub mod shell_blocks;

/// The code grammars with colouring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Go,
    Json,
    Toml,
    Yaml,
    Bash,
    PowerShell,
    C,
    Cpp,
    CSharp,
    Java,
    Html,
    Css,
    Sql,
    Markdown,
    Lexed(u8),
}

impl Lang {
    /// The grammar named by a fence's info string (first word, case-insensitive).
    pub fn from_info(info: &str) -> Option<Lang> {
        let word = info
            .trim_start()
            .split(|c: char| c.is_whitespace() || c == ',' || c == ':')
            .next()?;
        if word.is_empty() {
            return None;
        }
        match word.to_ascii_lowercase().as_str() {
            "rust" | "rs" => Some(Lang::Rust),
            "ts" | "typescript" => Some(Lang::TypeScript),
            "tsx" => Some(Lang::Tsx),
            "js" | "javascript" | "jsx" => Some(Lang::JavaScript),
            "py" | "python" => Some(Lang::Python),
            "go" | "golang" => Some(Lang::Go),
            "json" | "jsonc" | "json5" => Some(Lang::Json),
            "toml" => Some(Lang::Toml),
            "yaml" | "yml" => Some(Lang::Yaml),
            "bash" | "sh" | "shell" | "zsh" | "console" => Some(Lang::Bash),
            "powershell" | "pwsh" | "ps1" | "ps" => Some(Lang::PowerShell),
            "c" | "h" => Some(Lang::C),
            "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hh" => Some(Lang::Cpp),
            "cs" | "csharp" | "c#" => Some(Lang::CSharp),
            "java" => Some(Lang::Java),
            "html" | "htm" | "xml" | "svg" => Some(Lang::Html),
            "css" => Some(Lang::Css),
            "sql" | "sqlite" | "postgres" | "postgresql" | "mysql" => Some(Lang::Sql),
            "md" | "markdown" => Some(Lang::Markdown),
            other => Some(Lang::Lexed(lexer::lookup(other))),
        }
    }

    /// The grammar of a file, from its extension.
    pub fn from_path(path: &str) -> Option<Lang> {
        let file = path.rsplit(['/', '\\']).next()?;
        if file.eq_ignore_ascii_case("dockerfile") || file.eq_ignore_ascii_case("makefile") {
            return Self::from_info(file);
        }
        let ext = file.rsplit_once('.')?.1.to_ascii_lowercase();
        Self::from_info(match ext.as_str() {
            "mts" | "cts" => "ts",
            "mjs" | "cjs" => "js",
            other => other,
        })
        .filter(|lang| *lang != Lang::Lexed(lexer::GENERIC))
    }
}

/// A syntax class inside a highlighted code block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tok {
    Keyword,
    String,
    Comment,
    Function,
    Type,
    /// Numbers, booleans and constants.
    Number,
    /// Attributes, decorators and macros.
    Attribute,
    /// Fields, properties and object keys.
    Property,
}

/// How a span is drawn. `tui::palette` maps each style to the theme's tokens (ADR 0007);
/// `Plain`, `Bold`, `Reverse`, `CodeText` and `Code(Some(_))` never carry a colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Style {
    Plain,
    Bold,
    Dim,
    /// Rules and the code-block edge.
    Faint,
    Reverse,
    /// The logo, frames, the prompt marker and key hints.
    Primary,
    // [SOT:shell:mode] the shell purple: a `!` input and its output rule.
    Shell,
    Path,
    /// A finished tool, added-line counts.
    Ok,
    /// Denied calls, cancelled tools.
    Warn,
    /// A failed tool, removed-line counts.
    Err,
    /// The word `error` of an error line (bold `err`).
    Error,
    /// A running tool, agent names and the git branch.
    Agent,
    /// The lit centre of the agent orb: `agent`, bold.
    AgentBright,
    /// The phase keyword of the working indicator: `agent`, bold without colour.
    Phase,
    /// Inline code (`None`), or the uncoloured text of a highlighted block (`Some`).
    Code(Option<Lang>),
    /// The uncoloured text of a code block in a language without a grammar.
    CodeText,
    /// A coloured token of a highlighted block.
    Tok(Tok),
    /// One category of the context window.
    Ctx(ContextCategory),
    /// The text of an added or removed diff line, with its syntax token.
    Added(Option<Tok>),
    Removed(Option<Tok>),
    /// The changed words inside an added or removed line.
    AddedSpan(Option<Tok>),
    RemovedSpan(Option<Tok>),
    /// The `+` and `-` of a diff line.
    GutterAdded,
    GutterRemoved,
    /// The line number of an added or removed line.
    LineNoAdded,
    LineNoRemoved,
    /// The permission mode under the input: manual `ok`, auto `warn`, yolo black on `err`.
    ModeManual,
    ModeAuto,
    ModeYolo,
    /// The three rows of the wordmark: `Logo1`, `Logo4` and `Logo6`.
    #[allow(dead_code, reason = "the welcome box draws the wordmark")]
    LogoA,
    #[allow(dead_code, reason = "the welcome box draws the wordmark")]
    LogoB,
    #[allow(dead_code, reason = "the welcome box draws the wordmark")]
    LogoC,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

impl Span {
    pub fn new(text: impl Into<String>, style: Style) -> Self {
        Span {
            text: text.into(),
            style,
        }
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Span::new(text, Style::Plain)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "the full kind list of the transcript contract")]
pub enum LineKind {
    Status,
    Finding,
    Question,
    Error,
    Reasoning,
    Denied,
    Plan,
    Gate,
    Commit,
    Subagent,
    Pause,
    Approval,
    Usage,
    Diff,
    /// A section title and the rule after it, between groups of command output.
    Section,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: LineKind,
    pub spans: Vec<Span>,
    /// An agent message row: its first this-many columns are the orb gutter, the text after
    /// them sits on the `msg.agent.bg` shade (ADR 0008 A.3).
    pub agent: Option<usize>,
    /// A marker for a block held by the builder's sink; `None` on every ordinary line.
    pub slot: Option<u32>,
}

impl Line {
    pub fn new(kind: LineKind, spans: Vec<Span>) -> Self {
        Line {
            kind,
            spans,
            agent: None,
            slot: None,
        }
    }

    /// The text of the line without styles.
    #[cfg(test)]
    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
}

/// Usage summed over the session; `context_used` and `model` are the latest values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Totals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost_usd: f64,
    pub context_used: f32,
    pub model: String,
}

impl Totals {
    /// `cache_read / (input + cache_read + cache_write)`, in whole percent.
    pub fn cache_percent(&self) -> u32 {
        let all = self.input + self.cache_read + self.cache_write;
        if all == 0 {
            return 0;
        }
        (self.cache_read as f64 / all as f64 * 100.0).round() as u32
    }

    pub fn context_percent(&self) -> u32 {
        (self.context_used.clamp(0.0, 1.0) * 100.0).round() as u32
    }
}

/// The verb table. Anything not in it runs as `running {tool}`, which the builder spells out.
fn known_verb(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "read" => "reading",
        "search" => "searching",
        "edit" => "editing",
        "write" => "writing",
        "shell" => "running",
        "code" => "looking up",
        "spawn" => "spawning",
        "sot_propose" => "proposing",
        t if t.contains('/') || t.contains("__") => "calling",
        _ => return None,
    })
}

/// The status verb for a tool name; `running` for a tool the table does not know.
pub fn verb(tool: &str) -> &'static str {
    known_verb(tool).unwrap_or("running")
}

/// `{verb} {target}` for a tool call; a tool the table does not know is `running {tool}`.
pub fn tool_action(tool: &str, target: &str) -> String {
    let verb = match known_verb(tool) {
        Some(_) => verb(tool).to_owned(),
        None => format!("running {tool}"),
    };
    join(&[&verb, target])
}

/// `{verb} {target}` of a status line, then ` ({reason})` when there is one.
pub fn status_body(verb: &str, target: &str, reason: Option<&str>) -> String {
    let mut body = join(&[verb, target]);
    if let Some(r) = reason.filter(|r| !r.is_empty()) {
        if body.is_empty() {
            body = format!("({r})");
        } else {
            body.push_str(&format!(" ({r})"));
        }
    }
    body
}

/// The role label used in line prefixes; empty for the orchestrator.
pub fn role_label(role: Role) -> &'static str {
    match role {
        Role::Orchestrator => "",
        Role::Implementor => "impl",
        Role::Worker => "worker",
        Role::Reviewer => "review",
        Role::Utility => "util",
    }
}

/// `T1 worker  `: the task, then the role label, padded to 11 columns. Empty when both are.
pub fn prefix(role: Role, task: Option<&str>) -> String {
    let mut text = String::new();
    if let Some(t) = task.filter(|t| !t.is_empty()) {
        text.push_str(t);
    }
    let label = role_label(role);
    if !label.is_empty() {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(label);
    }
    if text.is_empty() {
        return text;
    }
    let width = text.chars().count();
    let pad = if width >= 11 { 1 } else { 11 - width };
    text.push_str(&" ".repeat(pad));
    text
}

/// Byte ranges of path-like tokens: a token with a `/` or `\` and a file extension,
/// optionally followed by `:line` or `:line:col`. Surrounding punctuation is not included.
pub fn paths(text: &str) -> Vec<Range<usize>> {
    const LEAD: &[char] = &['(', '[', '{', '<', '"', '\'', '`'];
    const TRAIL: &[char] = &[
        ')', ']', '}', '>', '"', '\'', '`', ',', ';', ':', '!', '?', '.',
    ];
    let mut out = Vec::new();
    let mut start = None;
    let mut consider = |from: usize, to: usize| {
        let tok = &text[from..to];
        let lead = tok.len() - tok.trim_start_matches(LEAD).len();
        let core = tok[lead..].trim_end_matches(TRAIL);
        if is_path(core) {
            out.push(from + lead..from + lead + core.len());
        }
    };
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            if let Some(s) = start.take() {
                consider(s, i);
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        consider(s, text.len());
    }
    out
}

fn is_path(tok: &str) -> bool {
    if tok.is_empty() || !(tok.contains('/') || tok.contains('\\')) || tok.contains("://") {
        return false;
    }
    let mut body = tok;
    for _ in 0..2 {
        if let Some(pos) = body.rfind(':') {
            let tail = &body[pos + 1..];
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                body = &body[..pos];
            }
        }
    }
    let last = body.rsplit(['/', '\\']).next().unwrap_or("");
    let Some(dot) = last.rfind('.') else {
        return false;
    };
    let (stem, ext) = (&last[..dot], &last[dot + 1..]);
    !stem.is_empty()
        && (1..=12).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext.bytes().any(|b| b.is_ascii_alphabetic())
}

/// Plain text split into spans, with path-like tokens in the `Path` style.
pub fn styled(text: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let mut at = 0;
    for r in paths(text) {
        if r.start > at {
            out.push(Span::plain(&text[at..r.start]));
        }
        out.push(Span::new(&text[r.clone()], Style::Path));
        at = r.end;
    }
    if at < text.len() {
        out.push(Span::plain(&text[at..]));
    }
    out
}

/// The transcript style of a diff row's span.
fn diff_style(style: DiffStyle) -> Style {
    match style {
        DiffStyle::Plain => Style::Plain,
        DiffStyle::Syntax(t) => Style::Tok(t),
        DiffStyle::Dim | DiffStyle::LineNo => Style::Dim,
        DiffStyle::Separator => Style::Faint,
        DiffStyle::GutterRemoved => Style::GutterRemoved,
        DiffStyle::GutterAdded => Style::GutterAdded,
        DiffStyle::LineNoRemoved => Style::LineNoRemoved,
        DiffStyle::LineNoAdded => Style::LineNoAdded,
        DiffStyle::Removed(t) => Style::Removed(t),
        DiffStyle::Added(t) => Style::Added(t),
        DiffStyle::RemovedSpan(t) => Style::RemovedSpan(t),
        DiffStyle::AddedSpan(t) => Style::AddedSpan(t),
    }
}

/// The name a tool line shows: `Read`, `Edit`, ...; MCP names as they are.
pub fn tool_name(tool: &str) -> String {
    if tool.contains('/') || tool.contains("__") {
        return tool.to_owned();
    }
    let mut chars = tool.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Tool".to_owned(),
    }
}

/// `{dot} {prefix}Name(target)`: the head of a tool line.
pub fn tool_head(dot: &str, dot_style: Style, pre: &str, tool: &str, target: &str) -> Vec<Span> {
    let mut spans = vec![Span::new(dot, dot_style), Span::plain(" ")];
    if !pre.is_empty() {
        spans.push(Span::new(pre, Style::Dim));
    }
    spans.push(Span::new(tool_name(tool), Style::Bold));
    if !target.is_empty() {
        spans.push(Span::plain("("));
        spans.extend(styled(target));
        spans.push(Span::plain(")"));
    }
    spans
}

/// ` +a −r` in `ok` and `err`.
fn counts_spans(added: usize, removed: usize) -> Vec<Span> {
    vec![
        Span::plain(" "),
        Span::new(format!("+{added}"), Style::Ok),
        Span::plain(" "),
        Span::new(format!("\u{2212}{removed}"), Style::Err),
    ]
}

/// `⎿  text` under a tool line, dim; later lines of the text hang under the first.
fn result_lines(text: &str) -> Vec<Line> {
    text.trim_end()
        .lines()
        .enumerate()
        .map(|(i, l)| {
            let lead = if i == 0 { "  \u{23bf}  " } else { "     " };
            Line::new(
                LineKind::Status,
                vec![Span::new(format!("{lead}{l}"), Style::Dim)],
            )
        })
        .collect()
}

/// One diff row as transcript spans.
pub fn diff_spans(row: &DiffRow) -> Vec<Span> {
    row.spans
        .iter()
        .map(|s| Span::new(s.text.clone(), diff_style(s.style)))
        .collect()
}

/// The diff view's rows at its current offset, as transcript lines.
pub fn diff_lines(view: &DiffView) -> Vec<Line> {
    view.lines()
        .iter()
        .map(|row| Line::new(LineKind::Diff, diff_spans(row)))
        .collect()
}

struct PendingPlan {
    tasks: u32,
    understanding: String,
    steps: Vec<String>,
    revision: u32,
}

/// A tool call between `ToolStarted` and `ToolFinished`, with the diffs it produced.
struct Pending {
    call: CallId,
    pre: String,
    tool: String,
    target: String,
    diffs: Vec<DiffInput>,
}

/// The lines of a subagent's own transcript, kept apart from the session's.
struct AgentView {
    builder: Builder,
    lines: Vec<Line>,
}

/// Rendered lines kept per wrapped agent; the oldest go first.
const AGENT_LINES: usize = 2000;

/// The name the agent-switching units use for [`Builder`].
#[allow(dead_code)]
pub type Transcript = Builder;

/// Turns events into finished lines.
pub struct Builder {
    style: OutputStyle,
    bufs: [String; 7],
    streams: [MarkdownStream; 2],
    last: Option<usize>,
    pending_plan: Option<PendingPlan>,
    calls: Vec<Pending>,
    agents: HashMap<String, String>,
    /// The session of each subagent the engine announced, for display ids.
    sessions: HashMap<String, SessionId>,
    totals: Totals,
    /// Columns the diff view is laid out for.
    width: u16,
    /// A diff too wide for its columns, waiting for the front end to host it.
    diff: Option<DiffView>,
    /// Columns a front end puts before finding text (the TUI's orb gutter).
    text_indent: u16,
    views: HashMap<String, AgentView>,
    /// The agent the front end shows; its events become ordinary lines.
    focus: Option<String>,
    messages: HashMap<i64, MessageInfo>,
    user_replies: HashSet<i64>,
    override_available: bool,
    /// Block mode (the full-frame screen): finished blocks go here and lines stand in for them.
    sink: Option<SinkRef>,
    /// The last rows of a failed tool, held until its `ToolFinished`.
    tails: HashMap<CallId, String>,
}

/// Columns a diff is laid out for until the front end says otherwise.
const DEFAULT_WIDTH: u16 = 80;

fn text_index(kind: TextKind) -> usize {
    match kind {
        TextKind::Finding => 0,
        TextKind::Section => 4,
        TextKind::Question => 1,
        TextKind::Error => 2,
        TextKind::Reasoning => 3,
        TextKind::Shell => 5,
        TextKind::ShellMasked => 6,
    }
}

fn status_line(prefix: &str, body: &str, kind: LineKind) -> Line {
    let mut spans = Vec::new();
    if !prefix.is_empty() {
        spans.push(Span::plain(prefix));
    }
    spans.extend(styled(body));
    Line::new(kind, spans)
}

fn plain_line(kind: LineKind, text: String) -> Line {
    Line::new(kind, vec![Span::plain(text)])
}

impl Builder {
    pub fn new(style: OutputStyle) -> Self {
        Builder {
            style,
            bufs: Default::default(),
            streams: Default::default(),
            last: None,
            pending_plan: None,
            calls: Vec::new(),
            agents: HashMap::new(),
            sessions: HashMap::new(),
            totals: Totals::default(),
            width: DEFAULT_WIDTH,
            diff: None,
            text_indent: 0,
            views: HashMap::new(),
            focus: None,
            messages: HashMap::new(),
            user_replies: HashSet::new(),
            override_available: false,
            sink: None,
            tails: HashMap::new(),
        }
    }

    /// Turns block mode on and returns the sink the front end drains.
    pub fn enable_sink(&mut self) -> SinkRef {
        self.sink.get_or_insert_with(SinkRef::default).clone()
    }

    /// The sink of block mode; call `enable_sink` first.
    pub fn sink(&self) -> SinkRef {
        self.sink.clone().expect("enable_sink first")
    }

    /// Whether block mode is on.
    pub fn has_sink(&self) -> bool {
        self.sink.is_some()
    }

    /// What `agent` has shown so far, as the session would have drawn it (at most 2,000 lines).
    pub fn agent_lines(&self, agent: &AgentId) -> &[Line] {
        self.views.get(&agent.0).map_or(&[], |v| v.lines.as_slice())
    }

    /// The agent whose events are drawn as ordinary lines; `None` keeps them in their buffers.
    pub fn set_focus(&mut self, agent: Option<&AgentId>) {
        self.focus = agent.map(|a| a.0.clone());
    }

    pub fn reply_sent(&mut self, id: i64) {
        self.user_replies.insert(id);
    }

    pub fn reply_submitted(&mut self, args: &str) {
        let args = args.trim();
        if args.is_empty() { return; }
        let first = args.split_whitespace().next().unwrap_or_default();
        if let Ok(id) = first.parse::<i64>() {
            self.reply_sent(id);
        } else {
            let mut open = self.messages.values().filter(|m| m.status == MessageStatus::Open && m.to == "orchestrator");
            if let Some(message) = open.next() && open.next().is_none() {
                let id = message.id;
                self.reply_sent(id);
            }
        }
    }

    /// `worker-1 W-A12F`, or the bare name while the agent's session is unknown.
    fn named(&self, agent: &AgentId) -> String {
        match self.sessions.get(&agent.0) {
            Some(session) => {
                let peers: Vec<SessionId> = self.sessions.values().cloned().collect();
                format!("{} {}", agent.0, display_id(initial_of(label_of(agent)), session, &peers))
            }
            None => agent.0.clone(),
        }
    }

    fn agent_message(&mut self, message: &MessageInfo) -> Vec<Line> {
        let previous = self.messages.insert(message.id, message.clone());
        if previous.is_some_and(|m| m.status == message.status) { return Vec::new(); }
        let local = self.user_replies.remove(&message.id);
        if local && message.status == MessageStatus::Answered && message.decided_by == Some(DecidedBy::User) {
            return Vec::new();
        }
        let id = message.id;
        let mut lines = match message.status {
            MessageStatus::Open if message.blocking => {
                let verb = match message.kind {
                    MessageKind::Question => "asks",
                    MessageKind::Deviation => "wants to deviate",
                    MessageKind::NeedsOverride => "needs an override",
                    _ => return Vec::new(),
                };
                vec![
                    plain_line(LineKind::Status, format!("{} {verb} (#{id}): {}", self.named(&message.from), message.subject)),
                    Line::new(LineKind::Status, vec![Span::new(format!("reply with /reply {id} <text>"), Style::Dim)]),
                ]
            }
            MessageStatus::Open if message.kind == MessageKind::Progress => vec![Line::new(
                LineKind::Status, vec![Span::new(format!("{}: {}", self.named(&message.from), message.subject), Style::Dim)],
            )],
            MessageStatus::Answered => {
                let (Some(by), Some(decision)) = (message.decided_by, message.decision) else { return Vec::new(); };
                vec![plain_line(LineKind::Status, format!("#{id} answered by {}: {}", by.as_str(), decision.as_str()))]
            }
            MessageStatus::Expired => {
                let Some(decision) = message.decision else { return Vec::new(); };
                vec![plain_line(LineKind::Status, format!("#{id} no answer: default applied ({})", decision.as_str()))]
            }
            _ => Vec::new(),
        };
        if !lines.is_empty() && message.kind == MessageKind::NeedsOverride && self.override_available
            && matches!(message.status, MessageStatus::Open | MessageStatus::Answered)
        {
            lines.push(Line::new(LineKind::Status, vec![Span::new("to allow the action itself, use /override", Style::Dim)]));
        }
        lines
    }

    /// The agent's own builder: its open line, running tools and totals.
    pub fn agent_view(&self, agent: &AgentId) -> Option<&Builder> {
        self.views.get(&agent.0).map(|v| &v.builder)
    }

    /// A subagent's event: into its own buffer, and as ordinary lines while it is focused;
    /// otherwise an approval request or an error reaches the session's lines with the agent's
    /// name in front.
    fn agent_event(&mut self, agent: &AgentId, event: &Event) -> Vec<Line> {
        let (style, width, indent) = (self.style, self.width, self.text_indent);
        let view = self.views.entry(agent.0.clone()).or_insert_with(|| {
            let mut builder = Builder::new(style);
            builder.set_width(width);
            builder.set_text_indent(indent);
            AgentView { builder, lines: Vec::new() }
        });
        view.builder.set_style(style);
        view.builder.sink.clone_from(&self.sink);
        let mut lines = view.builder.push(event);
        if let Some(clipped) = view.builder.take_diff() {
            lines.extend(diff_lines(&clipped));
        }
        let old = view.lines.len();
        view.lines.extend(lines.iter().cloned());
        let extra = view.lines.len().saturating_sub(AGENT_LINES);
        let focused = self.focus.as_deref() == Some(agent.0.as_str());
        if let Some(sink) = &self.sink {
            let mut sink = sink.borrow_mut();
            lines.iter().filter_map(|l| l.slot).for_each(|id| sink.hold(id));
            for (i, line) in view.lines.drain(..extra).enumerate() {
                let Some(id) = line.slot else { continue };
                // A new line of the focused agent is still on its way to the screen.
                if focused && i >= old {
                    sink.release(id);
                } else {
                    sink.discard(id);
                }
            }
        } else {
            view.lines.drain(..extra);
        }
        if let Event::Usage { input, output, cache_read, cache_write, cost_usd, .. } = event {
            let t = &mut self.totals;
            t.input += input;
            t.output += output;
            t.cache_read += cache_read;
            t.cache_write += cache_write;
            t.cost_usd += cost_usd;
        }
        if focused {
            return lines;
        }
        match event {
            Event::ApprovalRequested { .. } | Event::Error { .. } => {
                let mut lines = self.render(event);
                if let Some(first) = lines.first_mut() {
                    first.spans.insert(0, Span::new(format!("{} ", agent.0), Style::Dim));
                }
                lines
            }
            _ => Vec::new(),
        }
    }

    /// Findings and questions are laid out `cols` narrower than the terminal.
    pub fn set_text_indent(&mut self, cols: u16) {
        self.text_indent = cols;
    }

    /// The terminal width the next diff is laid out for.
    pub fn set_width(&mut self, width: u16) {
        self.width = width;
    }

    /// The clipped diff the last event produced, if any: its header is already in the lines.
    /// The front end hosts it (the TUI scrolls it, the printer prints it as is).
    pub fn take_diff(&mut self) -> Option<DiffView> {
        self.diff.take()
    }

    pub fn set_style(&mut self, style: OutputStyle) {
        self.style = style;
    }

    /// Text still streaming (the latest block that has not closed).
    pub fn live(&self) -> Option<&str> {
        let i = self.last?;
        if i == 3 && self.style == OutputStyle::Efficient {
            return None;
        }
        if i < 2 {
            return Some(self.streams[i].pending.as_str()).filter(|s| !s.is_empty());
        }
        Some(self.bufs[i].as_str()).filter(|s| !s.is_empty())
    }

    /// Only the unfinished line lives in the viewport; committed lines stay in scrollback.
    pub fn open_line(&self) -> Option<Line> {
        let i = self.last?;
        if i >= 2 {
            return None;
        }
        self.streams[i].open().map(|spans| {
            Line::new(
                if i == 0 {
                    LineKind::Finding
                } else {
                    LineKind::Question
                },
                spans,
            )
        })
    }

    pub fn totals(&self) -> &Totals {
        &self.totals
    }

    /// Lines held back waiting for a gate or a tool's end: call when the event stream ends.
    pub fn flush(&mut self) -> Vec<Line> {
        let mut out = match self.pending_plan.take() {
            Some(p) => self.plan_lines(&p, None),
            None => Vec::new(),
        };
        for p in std::mem::take(&mut self.calls) {
            out.extend(self.tool_lines(p, ToolStatus::Cancelled, Some("interrupted")));
        }
        out
    }

    /// The tool calls still running, oldest first: `◐ Name(target)` in `agent`.
    pub fn running(&self) -> Vec<(CallId, Vec<Span>)> {
        self.calls
            .iter()
            .map(|p| {
                let head = tool_head("\u{25d0}", Style::Agent, &p.pre, &p.tool, &p.target);
                (p.call.clone(), head)
            })
            .collect()
    }

    /// A diff laid out for the current width; a clipped one is held for the front end to
    /// host when `host` is set.
    fn diff_block(&mut self, input: &DiffInput, host: bool) -> Vec<Line> {
        if self.sink.is_some() {
            return self.diff_slot(input);
        }
        let view = DiffView::new(input, self.width);
        if host && view.clipped() {
            self.diff = Some(view);
            Vec::new()
        } else {
            diff_lines(&view)
        }
    }

    /// The finished tool line, its result and its diffs.
    fn tool_lines(&mut self, p: Pending, status: ToolStatus, summary: Option<&str>) -> Vec<Line> {
        if p.tool == "plan" && status == ToolStatus::Ok { return Vec::new(); }
        let summary = summary.map(str::trim).filter(|s| !s.is_empty());
        let dot = match status {
            ToolStatus::Ok => Style::Ok,
            ToolStatus::Failed => Style::Err,
            ToolStatus::Denied | ToolStatus::Cancelled => Style::Warn,
        };
        let mut head = tool_head("\u{25cf}", dot, &p.pre, &p.tool, &p.target);
        if !p.diffs.is_empty() {
            let (mut added, mut removed) = (0, 0);
            for d in &p.diffs {
                let (a, r) = DiffView::counts(d);
                added += a;
                removed += r;
            }
            head.extend(counts_spans(added, removed));
        }
        let mut lines = Vec::new();
        match status {
            ToolStatus::Failed => {
                let why = summary.map_or("failed".to_owned(), |s| s.replace('\n', " "));
                head.push(Span::new(format!(" {why}"), Style::Err));
            }
            ToolStatus::Denied => head.push(Span::new(" denied", Style::Warn)),
            ToolStatus::Cancelled => {
                head.push(Span::new(
                    format!(" {}", summary.unwrap_or("cancelled")),
                    Style::Warn,
                ));
            }
            ToolStatus::Ok => {}
        }
        lines.push(Line::new(LineKind::Status, head));
        let tail = self.tails.remove(&p.call).filter(|_| status == ToolStatus::Failed);
        if let Some(tail) = tail.as_deref().filter(|t| !t.trim().is_empty()) {
            lines.extend(result_lines(tail));
        }
        if status == ToolStatus::Ok
            && let Some(s) = summary
        {
            lines.extend(result_lines(s));
        }
        let several = p.diffs.len() > 1;
        let last = p.diffs.len().saturating_sub(1);
        for (i, d) in p.diffs.iter().enumerate() {
            if several || d.path != p.target {
                lines.push(Line::new(
                    LineKind::Diff,
                    vec![Span::plain("  "), Span::new(d.path.clone(), Style::Path)],
                ));
            }
            lines.extend(self.diff_block(d, i == last));
        }
        lines
    }

    fn plan_lines(&self, p: &PendingPlan, gate: Option<&Event>) -> Vec<Line> {
        if p.tasks == 0 {
            let revised = if p.revision > 0 { "revised  " } else { "" };
            let mut lines = vec![plain_line(LineKind::Plan, format!("plan  {revised}{}", p.understanding))];
            lines.extend(p.steps.iter().enumerate().map(|(i, step)| plain_line(LineKind::Plan, format!("  {}. {step}", i + 1))));
            return lines;
        }
        let mut head = format!("plan  {} tasks", p.tasks);
        let mut extra = Vec::new();
        if let Some(Event::Gate {
            verdict,
            weight,
            missing,
            conflicts,
        }) = gate
        {
            head.push_str(&format!("  gate {} {:.2}", verdict_str(*verdict), weight));
            if self.style == OutputStyle::Descriptive {
                extra.extend(missing.iter().map(|m| format!("  missing {m}")));
                extra.extend(conflicts.iter().map(|c| format!("  conflict {c}")));
            }
        }
        let mut lines = vec![plain_line(LineKind::Plan, head)];
        if self.style == OutputStyle::Descriptive {
            if !p.understanding.is_empty() {
                lines.push(plain_line(LineKind::Plan, format!("  {}", p.understanding)));
            }
            lines.extend(extra.into_iter().map(|e| plain_line(LineKind::Gate, e)));
        }
        lines
    }

    /// Finished lines for this event (often none).
    pub fn push(&mut self, ev: &Event) -> Vec<Line> {
        let mut out = Vec::new();
        if let Some(p) = self.pending_plan.take() {
            match ev {
                Event::Gate { .. } => return self.plan_lines(&p, Some(ev)),
                Event::Usage { .. }
                | Event::SessionStarted { .. }
                | Event::TurnStarted { .. }
                | Event::CommandList { .. }
                | Event::Menu { .. }
                | Event::MenuClosed { .. }
                | Event::PromptDraft { .. }
                | Event::StatsView { .. }
                | Event::Job { .. }
                | Event::JobOutput { .. }
                | Event::ToolTail { .. }
                | Event::ReplyDeadline { .. }
                | Event::ApprovalRequested { .. } => self.pending_plan = Some(p),
                _ => out.extend(self.plan_lines(&p, None)),
            }
        }
        out.extend(self.render(ev));
        out
    }

    fn render(&mut self, ev: &Event) -> Vec<Line> {
        match ev {
            Event::ToolStarted {
                call,
                role,
                task,
                tool,
                target,
            } => {
                let pre = prefix(*role, task.as_ref().map(|t| t.0.as_str()));
                self.calls.push(Pending {
                    call: call.clone(),
                    pre,
                    tool: tool.clone(),
                    target: target.clone(),
                    diffs: Vec::new(),
                });
                Vec::new()
            }
            Event::ToolFinished {
                call,
                status,
                summary,
                ..
            } => {
                let pending = match self.calls.iter().position(|p| p.call == *call) {
                    Some(i) => self.calls.remove(i),
                    // a denial before the call started prints its own line
                    None if *status == ToolStatus::Denied => return Vec::new(),
                    None => Pending {
                        call: call.clone(),
                        pre: String::new(),
                        tool: "tool".to_owned(),
                        target: String::new(),
                        diffs: Vec::new(),
                    },
                };
                self.tool_lines(pending, *status, summary.as_deref())
            }
            Event::Status {
                role,
                task,
                verb,
                target,
                reason,
            } => {
                let pre = prefix(*role, task.as_ref().map(|t| t.0.as_str()));
                let body = status_body(verb, target, reason.as_deref());
                vec![status_line(&pre, &body, LineKind::Status)]
            }
            Event::Text { kind, text, done } => self.text(*kind, text, *done),
            Event::ToolTail { call, text } => {
                self.tails.insert(call.clone(), text.clone());
                Vec::new()
            }
            Event::ContextReport { report } if self.sink.is_some() => self.context_slot(report),
            Event::ContextReport { report } => context_grid::lines(report, self.width),
            Event::Error { message } => vec![error_line(message)],
            Event::Denied { action, reason } => {
                let mut spans = vec![Span::new("\u{25cf}", Style::Warn), Span::plain(" ")];
                spans.extend(styled(action));
                spans.push(Span::new(" denied", Style::Warn));
                if !reason.is_empty() {
                    spans.push(Span::new(format!(" \u{b7} {reason}"), Style::Dim));
                }
                vec![Line::new(LineKind::Denied, spans)]
            }
            Event::Plan {
                tasks,
                understanding,
                steps,
                revision,
            } => {
                self.pending_plan = Some(PendingPlan {
                    tasks: *tasks,
                    understanding: understanding.clone(),
                    steps: steps.clone(),
                    revision: *revision,
                });
                Vec::new()
            }
            Event::Gate {
                verdict,
                weight,
                missing,
                conflicts,
            } => {
                let mut lines = vec![plain_line(
                    LineKind::Gate,
                    format!("gate  {} {:.2}", verdict_str(*verdict), weight),
                )];
                if self.style == OutputStyle::Descriptive {
                    lines.extend(
                        missing
                            .iter()
                            .map(|m| plain_line(LineKind::Gate, format!("  missing {m}"))),
                    );
                    lines.extend(
                        conflicts
                            .iter()
                            .map(|c| plain_line(LineKind::Gate, format!("  conflict {c}"))),
                    );
                }
                lines
            }
            Event::Commit { subject, .. } => {
                vec![plain_line(
                    LineKind::Commit,
                    format!("commit     {subject}"),
                )]
            }
            Event::Agent { agent, event } => self.agent_event(agent, event),
            Event::OrchestratorSwitched { to, .. } => {
                vec![Line::new(LineKind::Status, vec![Span::new(format!("\u{2500}\u{2500} {} \u{2500}\u{2500}", to.0), Style::Dim)])]
            }
            // The strip shows the list; it never reaches the scrollback.
            Event::Orchestrators { .. } => Vec::new(),
            // The status line shows notes; they never reach the scrollback.
            Event::StatusNote { .. } => Vec::new(),
            Event::AgentMessage { message } => self.agent_message(message),
            Event::SubagentQueued { agent, role, task, session } => {
                if let Some(session) = session {
                    self.sessions.insert(agent.0.clone(), session.clone());
                }
                let pre = prefix(*role, task.as_ref().map(|t| t.0.as_str()));
                self.agents.insert(agent.0.clone(), pre.clone());
                vec![status_line(&pre, "queued", LineKind::Subagent)]
            }
            Event::SubagentStarted { agent, role, task, session } => {
                if let Some(session) = session {
                    self.sessions.insert(agent.0.clone(), session.clone());
                }
                let pre = prefix(*role, task.as_ref().map(|t| t.0.as_str()));
                self.agents.insert(agent.0.clone(), pre.clone());
                vec![status_line(&pre, "started", LineKind::Subagent)]
            }
            Event::SubagentStopped { agent, ok, summary } => {
                let pre = self.agents.remove(&agent.0).unwrap_or_default();
                let body = if *ok {
                    "done".to_owned()
                } else if summary.is_empty() {
                    "failed".to_owned()
                } else {
                    format!("failed ({summary})")
                };
                vec![status_line(&pre, &body, LineKind::Subagent)]
            }
            Event::Paused { reason, until } => {
                let when = until.as_deref().and_then(clock).unwrap_or_default();
                let text = if when.is_empty() {
                    format!("paused  ({reason})")
                } else {
                    format!("paused  until {when} ({reason})")
                };
                vec![plain_line(LineKind::Pause, text)]
            }
            Event::Resumed => vec![plain_line(LineKind::Pause, "resumed".into())],
            Event::Diff { path, old, new } => {
                let input = DiffInput {
                    path: path.clone(),
                    old: old.clone(),
                    new: new.clone(),
                };
                // a diff belongs to the running call that edits its file (the engine sends it
                // between that call's start and end), else to the latest running call
                let owner = self
                    .calls
                    .iter()
                    .rposition(|p| {
                        !p.target.is_empty()
                            && (path.ends_with(&p.target) || p.target.ends_with(path.as_str()))
                    })
                    .or_else(|| self.calls.len().checked_sub(1));
                if let Some(i) = owner {
                    self.calls[i].diffs.push(input);
                    return Vec::new();
                }
                let (added, removed) = DiffView::counts(&input);
                let mut head = vec![Span::plain("  "), Span::new(path.clone(), Style::Path)];
                head.extend(counts_spans(added, removed));
                let mut lines = vec![Line::new(LineKind::Diff, head)];
                lines.extend(self.diff_block(&input, true));
                lines
            }
            Event::Usage {
                input,
                output,
                cache_read,
                cache_write,
                cost_usd,
                context_used,
                model,
                ..
            } => {
                let t = &mut self.totals;
                t.input += input;
                t.output += output;
                t.cache_read += cache_read;
                t.cache_write += cache_write;
                t.cost_usd += cost_usd;
                t.context_used = *context_used;
                t.model.clone_from(model);
                Vec::new()
            }
            // Menus and the command list live in the shell's live area, not the transcript.
            Event::CommandList { commands } => {
                self.override_available = commands.iter().any(|c| c.name == "override");
                Vec::new()
            }
            Event::Menu { .. }
            | Event::MenuClosed { .. }
            | Event::StatsView { .. }
            | Event::Job { .. }
            | Event::JobOutput { .. } => Vec::new(),
            _ => Vec::new(),
        }
    }

    fn text(&mut self, kind: TextKind, text: &str, done: bool) -> Vec<Line> {
        let i = text_index(kind);
        if self.sink.is_some() {
            match kind {
                TextKind::Finding | TextKind::Question => return self.md_text(kind, text, done),
                TextKind::Shell | TextKind::ShellMasked | TextKind::Section => return self.shell_text(kind, text, done),
                TextKind::Error | TextKind::Reasoning => {}
            }
        }
        if i < 2 {
            self.last = if done { None } else { Some(i) };
            let width = self.width.saturating_sub(self.text_indent);
            let lines = self.streams[i].push(text, done, width);
            if done {
                self.streams[i] = MarkdownStream::default();
            }
            let kind = if i == 0 {
                LineKind::Finding
            } else {
                LineKind::Question
            };
            return lines
                .into_iter()
                .map(|spans| Line::new(kind, spans))
                .collect();
        }
        self.bufs[i].push_str(text);
        self.last = Some(i);
        if !done {
            return Vec::new();
        }
        self.last = None;
        let block = std::mem::take(&mut self.bufs[i]);
        if block.trim().is_empty() {
            return Vec::new();
        }
        let text_width = self.width.saturating_sub(self.text_indent);
        match kind {
            TextKind::Finding => markdown_lines(&block, LineKind::Finding, text_width),
            TextKind::Shell => shell_lines(&block, self.width, false),
            TextKind::ShellMasked => shell_lines(&block, self.width, true),
            TextKind::Question => markdown_lines(&block, LineKind::Question, text_width),
            TextKind::Section => vec![section_line(block.trim(), self.width)],
            TextKind::Error => vec![error_line(block.trim_end())],
            TextKind::Reasoning => {
                if self.style == OutputStyle::Efficient {
                    return Vec::new();
                }
                block
                    .trim_end()
                    .lines()
                    .map(|l| Line::new(LineKind::Reasoning, vec![Span::new(l, Style::Dim)]))
                    .collect()
            }
        }
    }
}

fn markdown_lines(src: &str, kind: LineKind, width: u16) -> Vec<Line> {
    markdown::render_at(src, width)
        .into_iter()
        .map(|spans| Line::new(kind, spans))
        .collect()
}

/// A `!` run: a purple `shell` rule, `! command` bold, the exit header dim, the output as it is,
/// and for a masked run (its kind, never its text) a last dim line `hidden from agent`.
fn shell_lines(block: &str, width: u16, hidden: bool) -> Vec<Line> {
    let rule = section_line("shell", width).spans.into_iter().map(|mut span| {
        span.style = Style::Shell;
        span
    });
    let mut out = vec![Line::new(LineKind::Section, rule.collect())];
    let body: Vec<&str> = block.trim_end().lines().collect();
    let command = body.first().is_some_and(|l| l.starts_with("! "));
    let header = command && body.get(1).is_some_and(|l| l.starts_with("exit ") || l.starts_with("timed out"));
    for (i, text) in body.iter().enumerate() {
        let style = match i {
            0 if command => Style::Shell,
            1 if header => Style::Dim,
            _ => Style::Plain,
        };
        out.push(Line::new(LineKind::Finding, vec![Span::new(*text, style)]));
    }
    if hidden {
        out.push(Line::new(LineKind::Finding, vec![Span::new(teff_core::user_shell::HIDDEN, Style::Shell)]));
    }
    out
}

/// `── {title} ───…` to `width` columns: the title bold, the rules `faint` (ADR 0008 A.4).
pub fn section_line(title: &str, width: u16) -> Line {
    let used = 3 + unicode_width::UnicodeWidthStr::width(title) + 1;
    let rest = usize::from(width).saturating_sub(used);
    let mut spans = vec![
        Span::new("\u{2500}\u{2500} ", Style::Faint),
        Span::new(title, Style::Bold),
    ];
    if rest > 0 {
        spans.push(Span::plain(" "));
        spans.push(Span::new("\u{2500}".repeat(rest), Style::Faint));
    }
    Line::new(LineKind::Section, spans)
}

fn error_line(message: &str) -> Line {
    let message = message.replace('\n', " ");
    Line::new(
        LineKind::Error,
        vec![
            Span::new("error", Style::Error),
            Span::plain(format!("  {message}")),
        ],
    )
}

fn verdict_str(v: GateVerdict) -> &'static str {
    match v {
        GateVerdict::Yes => "yes",
        GateVerdict::No => "no",
    }
}

/// The non-empty parts joined by single spaces.
fn join(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `HH:MM` of an RFC 3339 timestamp, in the timestamp's own offset; ` UTC` is added for `Z`
/// and `+00:00`. The standard library has no local time zone, so a timestamp in UTC is
/// shown as UTC.
fn clock(ts: &str) -> Option<String> {
    let (_, time) = ts.split_once(['T', 't', ' '])?;
    let hhmm = time.get(..5)?;
    if hhmm.as_bytes().get(2) != Some(&b':') {
        return None;
    }
    let zone = &time[hhmm.len()..];
    let utc = zone.ends_with('Z') || zone.ends_with('z') || zone.ends_with("+00:00");
    Some(if utc {
        format!("{hhmm} UTC")
    } else {
        hhmm.to_owned()
    })
}

#[derive(Default)]
struct MarkdownStream {
    pending: String,
    prose: String,
    fence: Option<CodeFence>,
    printed: bool,
}

struct CodeFence {
    marker: char,
    count: usize,
    stream: Option<Stream>,
    fed: usize,
    started: bool,
}

fn fence_start(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|c| *c == marker).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    if marker == '`' && info.contains('`') {
        return None;
    }
    Some((marker, count, info))
}

fn closing(line: &str, fence: &CodeFence) -> bool {
    let Some((marker, count, info)) = fence_start(line) else {
        return false;
    };
    marker == fence.marker && count >= fence.count && info.is_empty()
}

/// A possible closing delimiter stays out of the parser until its line is decided.
fn may_close(line: &str, fence: &CodeFence) -> bool {
    let trimmed = line.trim_start_matches(' ');
    line.len() - trimmed.len() <= 3 && trimmed.trim_start_matches(fence.marker).trim().is_empty()
}

impl MarkdownStream {
    fn begin(&mut self, out: &mut Vec<Vec<Span>>) {
        if self.printed {
            out.push(Vec::new());
        }
        self.printed = true;
    }

    fn prose(&mut self, width: u16, out: &mut Vec<Vec<Span>>) {
        let source = std::mem::take(&mut self.prose);
        let lines = markdown::render_at(&source, width);
        if !lines.is_empty() {
            self.begin(out);
            out.extend(lines);
        }
    }

    fn line(&mut self, line: &str, width: u16, out: &mut Vec<Vec<Span>>) {
        if let Some(mut fence) = self.fence.take() {
            if closing(line, &fence) {
                if let Some(last) = fence.stream.and_then(Stream::finish) {
                    out.push(markdown::code_line(last));
                }
            } else {
                if !fence.started {
                    self.begin(out);
                    fence.started = true;
                }
                if let Some(stream) = &mut fence.stream {
                    out.extend(
                        stream
                            .push(&line[fence.fed..])
                            .into_iter()
                            .map(markdown::code_line),
                    );
                } else {
                    let text = line.strip_suffix('\n').unwrap_or(line);
                    let text = text.strip_suffix('\r').unwrap_or(text);
                    out.push(markdown::code_line(if text.is_empty() {
                        Vec::new()
                    } else {
                        vec![Span::new(text, Style::CodeText)]
                    }));
                }
                fence.fed = 0;
                self.fence = Some(fence);
            }
        } else if let Some((marker, count, info)) = fence_start(line) {
            self.prose(width, out);
            let header = markdown::code_header(info, width);
            let started = header.is_some();
            if let Some(header) = header {
                self.begin(out);
                out.push(header);
            }
            self.fence = Some(CodeFence {
                marker,
                count,
                stream: Lang::from_info(info).map(Stream::new),
                fed: 0,
                started,
            });
        } else if line.trim().is_empty() {
            self.prose(width, out);
        } else {
            self.prose.push_str(line);
        }
    }

    fn push(&mut self, delta: &str, done: bool, width: u16) -> Vec<Vec<Span>> {
        let mut out = Vec::new();
        for part in delta.split_inclusive('\n') {
            self.pending.push_str(part);
            if part.ends_with('\n') {
                let line = std::mem::take(&mut self.pending);
                self.line(&line, width, &mut out);
            }
        }
        if done {
            if !self.pending.is_empty() {
                let mut line = std::mem::take(&mut self.pending);
                // The final source line has no newline. Stream::finish owns that line.
                if self
                    .fence
                    .as_ref()
                    .is_some_and(|fence| !closing(&line, fence))
                {
                    let mut fence = self.fence.take().expect("open fence");
                    if !fence.started {
                        self.begin(&mut out);
                        fence.started = true;
                    }
                    if let Some(stream) = &mut fence.stream {
                        out.extend(
                            stream
                                .push(&line[fence.fed..])
                                .into_iter()
                                .map(markdown::code_line),
                        );
                    } else {
                        out.push(markdown::code_line(vec![Span::new(
                            std::mem::take(&mut line),
                            Style::CodeText,
                        )]));
                    }
                    self.fence = Some(fence);
                } else {
                    self.line(&line, width, &mut out);
                }
            }
            if let Some(fence) = self.fence.take()
                && let Some(last) = fence.stream.and_then(Stream::finish)
            {
                out.push(markdown::code_line(last));
            }
            self.prose(width, &mut out);
        } else if let Some(fence) = &mut self.fence
            && !may_close(&self.pending, fence)
        {
            if let Some(stream) = &mut fence.stream {
                out.extend(
                    stream
                        .push(&self.pending[fence.fed..])
                        .into_iter()
                        .map(markdown::code_line),
                );
            }
            fence.fed = self.pending.len();
        }
        out
    }

    fn open(&self) -> Option<Vec<Span>> {
        if let Some(fence) = &self.fence {
            if self.pending.is_empty() || may_close(&self.pending, fence) {
                return None;
            }
            let spans = fence.stream.as_ref().map_or_else(
                || vec![Span::new(&self.pending, Style::CodeText)],
                Stream::open,
            );
            Some(markdown::code_line(spans))
        } else {
            (!self.pending.is_empty()).then(|| vec![Span::plain(&self.pending)])
        }
    }
}
