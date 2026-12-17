//! `/stats`: the sectioned view, `s` scope, `w` window, Enter on a line for its calls, `x` export.

use std::sync::Mutex;
use std::time::SystemTime;

use chrono::{DateTime, Local};
use futures_util::future::BoxFuture;

use super::menu::{close_menu, complain, menu_key, menu_row};
use super::registry::{Command, CommandSpec, Registry};
use crate::engine::CommandCx;
use crate::protocol::{Event, Menu, MenuAct, StatsSpan, StatsTone, StatsView, StatsViewLine};
use crate::stats::{self, CallFilter, CallRow, Query, Report, Scope, Tone, Window};
use teff_store::TeffHome;

const MENU: &str = "stats";
const CALLS_MENU: &str = "stats.calls";
/// Calls the drill-down lists.
const CALL_LIMIT: usize = 200;
const FOOTER: &str = "s scope · w window · x export · enter on a line for its calls";
const EXPORT_FOOTER: &str = "esc back · teff stats --json does the same without the TUI";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Session,
    Project,
    All,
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
        match self.read(cx, q, stats::report).await {
            Ok(report) => {
                let selected = {
                    let mut state = self.state();
                    let selected = state.selected.take();
                    state.report = Some(report.clone());
                    selected
                };
                self.emit(cx, numbers(&report, selected)).await;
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

fn keys() -> Vec<crate::protocol::MenuKey> {
    vec![menu_key("s", "scope"), menu_key("w", "window"), menu_key("x", "export")]
}

fn numbers(r: &Report, selected: Option<String>) -> StatsView {
    let mut lines = Vec::new();
    for section in &r.sections {
        lines.push(StatsViewLine {
            key: section.name.replace(' ', "_"),
            section: true,
            label: section.name.into(),
            value: Vec::new(),
        });
        for l in &section.lines {
            lines.push(StatsViewLine {
                key: l.key.clone(),
                section: false,
                label: l.label.clone(),
                value: l.value.iter().map(|(text, t)| span(text.clone(), tone(*t))).collect(),
            });
        }
    }
    StatsView { menu: MENU.into(), title: r.title.clone(), keys: keys(), lines, footer: FOOTER.into(), selected, ..StatsView::default() }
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

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            {
                let mut state = self.state();
                state.level = Level::Session;
                state.window = Window::Today;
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
