//! `/stats`: the sectioned view; `s` scope and `w` window (tabs and a slider in the full screen), Enter on a line for its calls, `x` export.

use std::sync::Mutex;
use std::time::SystemTime;

use chrono::{DateTime, Local};
use futures_util::future::BoxFuture;

use super::context_cmd;
use super::menu::{close_menu, complain, menu_key, menu_row};
use super::primaries;
use super::registry::{Command, CommandSpec, Registry};
use crate::engine::CommandCx;
use crate::protocol::{
    BarPart, ContextCategory, ContextReport, Control, ControlKind, ControlStop, Event, Menu, MenuAct, MenuKey, StatsSpan,
    StatsTone, StatsView, StatsViewLine,
};
use crate::stats::{self, CallFilter, CallRow, Query, Report, Scope, Tone, Window};
use teff_store::TeffHome;

const MENU: &str = "stats";
const CALLS_MENU: &str = "stats.calls";
/// Calls the drill-down lists.
const CALL_LIMIT: usize = 200;
const FOOTER: &str = "s scope · w window · x export · enter on a line for its calls";
const SCREEN_FOOTER: &str = "x export · enter on a line for its calls";
const EXPORT_FOOTER: &str = "esc back · teff stats --json does the same without the TUI";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Session,
    Project,
    All,
}

impl Level {
    /// The tab of the scope on the screen.
    fn index(self) -> usize {
        match self {
            Level::Session => 0,
            Level::Project => 1,
            Level::All => 2,
        }
    }
}

/// How the numbers are laid out: the tabs and the slider of the full screen, the context section.
struct Look {
    screens: bool,
    level: Level,
    window: Window,
    context: Option<ContextReport>,
    /// The spend lines under the context: this session and the budget of a run.
    spend: Vec<StatsViewLine>,
}

struct State {
    level: Level,
    window: Window,
    /// The export screen is showing.
    export: bool,
    /// The last numbers shown: Enter on a line looks its filter up here.
    report: Option<Report>,
    /// The line Enter opened, selected again when the view returns.
    selected: Option<String>,
}

pub struct StatsCommand {
    spec: CommandSpec,
    home: TeffHome,
    state: Mutex<State>,
}

impl StatsCommand {
    pub fn new(home: TeffHome) -> Self {
        StatsCommand {
            spec: CommandSpec::new("stats", "Spend, cache, calls and speed by scope and window", "/stats"),
            home,
            state: Mutex::new(State {
                level: Level::Session,
                window: Window::Today,
                export: false,
                report: None,
                selected: None,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn scope(level: Level, cx: &CommandCx<'_>) -> Scope {
        match level {
            Level::Session => Scope::Session(cx.session().clone()),
            Level::Project => Scope::Project,
            Level::All => Scope::All,
        }
    }

    fn query(&self, cx: &CommandCx<'_>) -> Query {
        let state = self.state();
        Query { scope: Self::scope(state.level, cx), window: state.window, now: SystemTime::now() }
    }

    /// Reads the sources of `q` and runs `work` on them off the async runtime.
    async fn read<T: Send + 'static>(
        &self,
        cx: &mut CommandCx<'_>,
        q: Query,
        work: impl FnOnce(&[stats::Source], &Query, &crate::config::Settings) -> Result<T, stats::StatsError> + Send + 'static,
    ) -> Result<T, String> {
        let (home, project, db, settings) =
            (self.home.clone(), cx.project().clone(), cx.db().clone(), cx.settings().clone());
        let done = tokio::task::spawn_blocking(move || {
            let src = stats::sources_live(&home, &project, db, &q.scope)?;
            work(&src, &q, &settings)
        })
        .await;
        match done {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(format!("cannot read the statistics: {e}")),
            Err(e) => Err(format!("the statistics task failed: {e}")),
        }
    }

    async fn emit(&self, cx: &mut CommandCx<'_>, view: StatsView) {
        if let Some(registry) = cx.get::<Registry>() {
            registry.set_owner(MENU, "stats");
        }
        let _ = cx.events().send(Event::StatsView { view }).await;
    }

    /// The numbers for the current scope and window.
    async fn show(&self, cx: &mut CommandCx<'_>) {
        let q = self.query(cx);
        let (level, window) = {
            let state = self.state();
            (state.level, state.window)
        };
        let screens = cx.screens();
        let context = (screens && level == Level::Session).then(|| context_cmd::report(cx));
        let window_known = context.as_ref().is_some_and(|c| c.window > 0);
        let spend = if context.is_some() { context_cmd::spend(cx).map(|(spent, limit)| spend_lines(spent, limit, &cache_share(cx), window_known)).unwrap_or_default() } else { Vec::new() };
        let look = Look { screens, level, window, context, spend };
        match self.read(cx, q, stats::report).await {
            Ok(report) => {
                let selected = {
                    let mut state = self.state();
                    let selected = state.selected.take();
                    state.report = Some(report.clone());
                    selected
                };
                self.emit(cx, numbers(&report, selected, &look)).await;
            }
            Err(e) => complain(cx, &e),
        }
    }

    async fn export(&self, cx: &mut CommandCx<'_>) {
        let q = self.query(cx);
        let dir = self.home.root().join("exports");
        let done = self
            .read(cx, q.clone(), move |src, q, settings| {
                let paths = stats::export(src, q, settings, &dir)?;
                let n = stats::calls(src, q, &CallFilter::All, usize::MAX)?.len();
                Ok((paths, n))
            })
            .await;
        match done {
            Ok((paths, n)) => {
                self.state().export = true;
                let title = self.state().report.as_ref().map(|r| r.title.clone());
                self.emit(cx, export_screen(title.as_deref().unwrap_or("stats"), n, &paths)).await;
            }
            Err(e) => complain(cx, &e),
        }
    }

    async fn calls(&self, cx: &mut CommandCx<'_>, row: &str) {
        let (filter, label) = {
            let mut state = self.state();
            let Some(line) = state.report.as_ref().and_then(|r| r.line(row)).cloned() else { return };
            state.selected = Some(row.to_string());
            (line.filter.unwrap_or(CallFilter::All), line.label)
        };
        let q = self.query(cx);
        let done = self.read(cx, q, move |src, q, _| stats::calls(src, q, &filter, usize::MAX)).await;
        match done {
            Ok(all) => {
                let total = all.len();
                let rows: Vec<_> = all.iter().take(CALL_LIMIT).enumerate().map(|(i, c)| call_row(i, c)).collect();
                let menu = Menu {
                    menu: CALLS_MENU.into(),
                    title: format!("calls · {label}"),
                    columns: ["time", "agent", "model", "in", "out", "cached", "cost", "first", "call", "outcome"]
                        .map(String::from)
                        .to_vec(),
                    rows,
                    keys: vec![menu_key("esc", "back")],
                    footer: Some(format!("{} of {total} calls", total.min(CALL_LIMIT))),
                    selected: None,
                    ..Menu::default()
                };
                super::menu::open_menu(cx, "stats", menu);
            }
            Err(e) => complain(cx, &e),
        }
    }
}

fn tone(t: Tone) -> StatsTone {
    match t {
        Tone::Plain => StatsTone::Plain,
        Tone::Dim => StatsTone::Dim,
        Tone::Ok => StatsTone::Ok,
        Tone::Warn => StatsTone::Warn,
        Tone::Path => StatsTone::Path,
    }
}

fn span(text: impl Into<String>, t: StatsTone) -> StatsSpan {
    StatsSpan { text: text.into(), tone: t }
}

fn keys(screens: bool) -> Vec<MenuKey> {
    if screens {
        vec![menu_key("x", "export")]
    } else {
        vec![menu_key("s", "scope"), menu_key("w", "window"), menu_key("x", "export")]
    }
}

/// The period of the numbers as a slider over the windows; a save sends the key `period`.
fn period(window: Window) -> Control {
    Control {
        kind: ControlKind::Slider,
        stops: Window::ALL.iter().map(|w| ControlStop { value: w.slug().into(), label: w.label().into() }).collect(),
        current: Window::ALL.iter().position(|w| *w == window),
        recommended: None,
        typed: false,
        key: "period".into(),
    }
}

fn category_name(category: ContextCategory) -> &'static str {
    match category {
        ContextCategory::System => "system",
        ContextCategory::Tools => "tools",
        ContextCategory::Instructions => "instructions",
        ContextCategory::Vocabulary => "vocabulary",
        ContextCategory::Memory => "memory",
        ContextCategory::Messages => "messages",
        ContextCategory::ToolResults => "tool results",
    }
}

/// A token count as people say it: `812`, `31k`, `1.2M`.
fn tokens_text(n: u64) -> String {
    let scaled = |unit: u64, suffix: &str| {
        if n.is_multiple_of(unit) { format!("{}{suffix}", n / unit) } else { format!("{:.1}{suffix}", n as f64 / unit as f64) }
    };
    match n {
        0..=999 => n.to_string(),
        1000..=999_999 => scaled(1000, "k"),
        _ => scaled(1_000_000, "M"),
    }
}

/// The share of `whole` in thousandths, rounded down.
fn permille(tokens: u64, whole: u64) -> u16 {
    if whole == 0 { 0 } else { (u128::from(tokens) * 1000 / u128::from(whole)) as u16 }
}

// [SOT:tui:context-bar] The parts of the context in the order of the bar, with the free part when the window is known.
fn bar(c: &ContextReport) -> Vec<BarPart> {
    const ORDER: [(ContextCategory, &str, StatsTone); 7] = [
        (ContextCategory::Messages, "Messages", StatsTone::Plain),
        (ContextCategory::ToolResults, "Tool results", StatsTone::Shell),
        (ContextCategory::Instructions, "Files and instructions", StatsTone::Ok),
        (ContextCategory::Tools, "Tools", StatsTone::Agent),
        (ContextCategory::System, "System prompt", StatsTone::Path),
        (ContextCategory::Memory, "Memory", StatsTone::Warn),
        (ContextCategory::Vocabulary, "Vocabulary", StatsTone::Number),
    ];
    let whole = if c.window == 0 { c.used } else { c.window.max(c.used) };
    let mut parts: Vec<BarPart> = ORDER
        .iter()
        .map(|(category, label, tone)| {
            let tokens: u64 = c.rows.iter().filter(|r| r.category == *category).map(|r| r.tokens).sum();
            BarPart { label: (*label).to_string(), tokens, permille: permille(tokens, whole), tone: *tone }
        })
        .collect();
    let taken: u16 = parts.iter().map(|p| p.permille).sum();
    if c.window > 0 {
        let free = c.window.saturating_sub(c.used);
        parts.push(BarPart { label: "Free".into(), tokens: free, permille: 1000u16.saturating_sub(taken), tone: StatsTone::Line });
    } else if c.used > 0
        && let Some(largest) = parts.iter_mut().max_by_key(|p| p.tokens)
    {
        // without a window the parts fill the bar between them
        largest.permille += 1000u16.saturating_sub(taken);
    }
    parts
}

/// The section `context`: each part with its tokens, then the total against the window when it is known.
fn context_lines(c: &ContextReport) -> Vec<StatsViewLine> {
    let line = |key: String, label: &str, value: Vec<StatsSpan>| StatsViewLine { key, section: false, label: label.into(), value };
    let mut lines = vec![StatsViewLine { key: "context".into(), section: true, label: "context".into(), value: Vec::new() }];
    for row in &c.rows {
        let mut value = vec![span(tokens_text(row.tokens), StatsTone::Plain)];
        if c.window > 0 {
            value.push(span(format!("  {:.1}%", row.tokens as f64 * 100.0 / c.window as f64), StatsTone::Dim));
        }
        if let Some(note) = &row.note {
            value.push(span(format!("  {note}"), StatsTone::Dim));
        }
        lines.push(line(format!("context.{}", category_name(row.category).replace(' ', "_")), category_name(row.category), value));
    }
    let total = if c.window == 0 {
        vec![span(format!("{} tokens", tokens_text(c.used)), StatsTone::Plain), span("   the size of this model's window is not known", StatsTone::Dim)]
    } else {
        vec![
            span(format!("{} of {} tokens", tokens_text(c.used), tokens_text(c.window)), StatsTone::Plain),
            span(format!("   shrinks by itself at {:.0}%", f64::from(c.compact_at) * 100.0), StatsTone::Dim),
        ]
    };
    lines.push(line("context.total".into(), "total", total));
    lines
}

/// The share of this session's input tokens that were read from the cache, `0%` when no call was sent.
fn cache_share(cx: &CommandCx<'_>) -> String {
    let report = super::budget_cmd::report(cx.db(), cx.session(), cx.settings(), cx.models().as_ref()).ok();
    let hit = report.as_ref().and_then(|r| r.sections.iter().find(|s| s.title == "Cache")).and_then(|s| s.rows.iter().find(|r| r.item == "hit"));
    hit.map_or_else(|| "0%".to_string(), |row| row.value.clone())
}

/// The spend under the context: this session, the budget of a run (`no limit` when there is none) and the share read from the cache (`none` for `0%` while the window is not known).
fn spend_lines(spent: f64, limit: Option<f64>, cache: &str, window_known: bool) -> Vec<StatsViewLine> {
    let cache = if cache == "0%" && !window_known { "none" } else { cache };
    let line = |key: &str, label: &str, text: String| StatsViewLine {
        key: key.into(),
        section: false,
        label: label.into(),
        value: vec![span(text, StatsTone::Plain)],
    };
    let budget = match limit {
        Some(limit) if limit > 0.0 => super::budget_cmd::money(limit),
        _ => "no limit".to_string(),
    };
    vec![
        StatsViewLine { key: "spend".into(), section: true, label: "spend".into(), value: Vec::new() },
        line("spend.session", "this session", super::budget_cmd::money(spent)),
        line("spend.budget", "budget of a run", budget),
        line("spend.cache", "read from the cache", cache.to_string()),
    ]
}

fn numbers(r: &Report, selected: Option<String>, look: &Look) -> StatsView {
    let mut lines = Vec::new();
    let merged = look.context.is_some() && r.sections.iter().any(|s| s.name == "spend");
    if let Some(context) = &look.context {
        lines.extend(context_lines(context));
        if !merged {
            lines.extend(look.spend.iter().cloned());
        }
    }
    for section in &r.sections {
        lines.push(StatsViewLine {
            key: section.name.replace(' ', "_"),
            section: true,
            label: section.name.into(),
            value: Vec::new(),
        });
        if merged && section.name == "spend" {
            lines.extend(look.spend.iter().filter(|l| !l.section).cloned());
        }
        for l in &section.lines {
            lines.push(StatsViewLine {
                key: l.key.clone(),
                section: false,
                label: l.label.clone(),
                value: l.value.iter().map(|(text, t)| span(text.clone(), tone(*t))).collect(),
            });
        }
    }
    let footer = if look.screens { SCREEN_FOOTER } else { FOOTER };
    let mut view =
        StatsView { menu: MENU.into(), title: r.title.clone(), keys: keys(look.screens), lines, footer: footer.into(), selected, ..StatsView::default() };
    if look.screens {
        view.tabs = primaries::context_tabs();
        view.tab = look.level.index();
        view.period = Some(period(look.window));
        view.bar = look.context.as_ref().map(bar).unwrap_or_default();
    }
    view
}

fn export_screen(title: &str, calls: usize, paths: &[std::path::PathBuf; 2]) -> StatsView {
    let line = |key: &str, value: Vec<StatsSpan>| StatsViewLine { key: key.into(), section: false, label: String::new(), value };
    let mut lines = vec![
        line(
            "export.title",
            vec![span("Export everything", StatsTone::Plain), span(format!(" · {title}"), StatsTone::Dim)],
        ),
        line(
            "export.count",
            vec![span(format!("every section, every agent and model, and each of the {calls} calls"), StatsTone::Dim)],
        ),
    ];
    for (i, path) in paths.iter().enumerate() {
        lines.push(line(
            &format!("export.file{i}"),
            vec![span("✓", StatsTone::Ok), span(" ", StatsTone::Plain), span(path.display().to_string(), StatsTone::Path)],
        ));
    }
    StatsView {
        menu: MENU.into(),
        title: title.into(),
        keys: vec![menu_key("esc", "back")],
        lines,
        footer: EXPORT_FOOTER.into(),
        selected: None,
        ..StatsView::default()
    }
}

fn secs(ms: Option<i64>) -> String {
    ms.map_or_else(|| "-".into(), |ms| format!("{:.1}s", ms as f64 / 1000.0))
}

fn call_row(i: usize, c: &CallRow) -> crate::protocol::MenuRow {
    let at = DateTime::<Local>::from(SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(c.at_ms.max(0) as u64));
    let outcome = match &c.error_kind {
        Some(kind) => format!("{} ({kind})", c.outcome),
        None => c.outcome.clone(),
    };
    menu_row(
        &i.to_string(),
        vec![
            at.format("%m-%d %H:%M:%S").to_string(),
            c.agent.clone().unwrap_or_else(|| "-".into()),
            c.model.clone(),
            c.input.to_string(),
            c.output.to_string(),
            c.cache_read.to_string(),
            c.cost_usd.map_or_else(|| "-".into(), |v| format!("${v:.4}")),
            secs(c.ttft_ms),
            secs(c.latency_ms),
            outcome,
        ],
    )
}

impl Command for StatsCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            {
                let mut state = self.state();
                // A scope word (a tab) keeps the window; a bare `/stats` starts again.
                match args.split_whitespace().next() {
                    Some("session") => state.level = Level::Session,
                    Some("project") => state.level = Level::Project,
                    Some("everything" | "all") => state.level = Level::All,
                    _ => {
                        state.level = Level::Session;
                        state.window = Window::Today;
                    }
                }
                state.export = false;
                state.selected = None;
            }
            self.show(cx).await;
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if act.menu == CALLS_MENU {
                if act.key == "esc" {
                    self.show(cx).await;
                }
                return;
            }
            let exporting = self.state().export;
            match act.key.as_str() {
                "esc" if exporting => {
                    self.state().export = false;
                    self.show(cx).await;
                }
                "esc" => close_menu(cx, MENU),
                _ if exporting => {}
                "s" => {
                    {
                        let mut state = self.state();
                        state.level = match state.level {
                            Level::Session => Level::Project,
                            Level::Project => Level::All,
                            Level::All => Level::Session,
                        };
                    }
                    self.show(cx).await;
                }
                "period" => {
                    if let Some(window) = act.input.as_deref().and_then(Window::parse) {
                        let mut state = self.state();
                        if state.level == Level::Session {
                            state.level = Level::Project;
                        }
                        state.window = window;
                    }
                    self.show(cx).await;
                }
                "w" => {
                    {
                        let mut state = self.state();
                        if state.level == Level::Session {
                            state.level = Level::Project;
                        }
                        state.window = state.window.next();
                    }
                    self.show(cx).await;
                }
                "x" => self.export(cx).await,
                "enter" => {
                    if let Some(row) = act.row.as_deref() {
                        self.calls(cx, row).await;
                    }
                }
                _ => {}
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context_report(window: u64, used: u64) -> ContextReport {
        ContextReport { model: "p/m".into(), window, used, rows: Vec::new(), cached_prefix: 0, prefix: 0, compact_at: 0.6 }
    }

    fn text(line: &StatsViewLine) -> String {
        line.value.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn the_row_under_the_bar_says_when_the_context_shrinks() {
        let lines = context_lines(&context_report(200_000, 124_000));
        let total = lines.iter().find(|l| l.key == "context.total").expect("a total row");
        assert_eq!(text(total), "124k of 200k tokens   shrinks by itself at 60%");
        assert_eq!(total.value[0].tone, StatsTone::Plain);
        assert_eq!(total.value[1].tone, StatsTone::Dim);
        let unknown = context_lines(&context_report(0, 2_400));
        let total = unknown.iter().find(|l| l.key == "context.total").expect("a total row");
        assert_eq!(text(total), "2.4k tokens   the size of this model's window is not known");
    }

    #[test]
    fn the_spend_ends_with_the_share_read_from_the_cache() {
        let lines = spend_lines(0.18, Some(5.0), "0%", true);
        let keys: Vec<&str> = lines.iter().map(|l| l.key.as_str()).collect();
        assert_eq!(keys, ["spend", "spend.session", "spend.budget", "spend.cache"]);
        let cache = lines.last().expect("a cache row");
        assert_eq!((cache.label.as_str(), text(cache).as_str()), ("read from the cache", "0%"));
        let unknown = spend_lines(0.18, Some(5.0), "0%", false);
        assert_eq!(text(unknown.last().expect("a cache row")), "none");
        let some = spend_lines(0.18, Some(5.0), "42%", false);
        assert_eq!(text(some.last().expect("a cache row")), "42%");
    }
}
