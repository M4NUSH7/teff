//! `teff stats [--scope] [--window] [--project] [--session] [--json]`: the `/stats` numbers.

use std::path::Path;
use std::process::ExitCode;
use std::time::SystemTime;

use teff_core::commands::section_rule;
use teff_core::config::{self, TeffHome};
use teff_core::protocol::SessionId;
use teff_core::stats::{self, CallFilter, Query, Scope, Window};
use rusqlite::OptionalExtension;
use teff_store::{Library, ProjectRef};

/// Columns of the section rule above the text report.
const RULE_WIDTH: usize = 60;

#[derive(Debug, Default)]
pub struct Args {
    /// `session`, `project` (default) or `all`.
    pub scope: Option<String>,
    /// `today`, `7d`, `30d` or `all` (default).
    pub window: Option<String>,
    /// A registered project's name or id; the current project when left out.
    pub project: Option<String>,
    /// For `--scope session`: the session id; the project's most recent one when left out.
    pub session: Option<String>,
    pub json: bool,
}

/// The project named `name`, or the one around `dir`.
fn project(library: &Library, dir: &Path, name: Option<&str>) -> Result<ProjectRef, String> {
    match name {
        Some(name) => {
            let row = library
                .get(name)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("no project named {name}"))?;
            Ok(ProjectRef { id: row.id, name: row.name, root: row.path, is_git: false })
        }
        None => teff_store::project::discover(dir).map_err(|e| e.to_string()),
    }
}

/// The report as printed: a rule and the text lines, or the JSON of the export.
pub fn output(home: &TeffHome, dir: &Path, args: &Args, now: SystemTime) -> Result<Vec<String>, String> {
    let library = Library::open(home).map_err(|e| e.to_string())?;
    let current = project(&library, dir, args.project.as_deref())?;
    let window = match args.window.as_deref() {
        Some(text) => Window::parse(text).ok_or_else(|| format!("unknown window {text}; use today, 7d, 30d or all"))?,
        None => Window::All,
    };
    let kind = args.scope.as_deref().unwrap_or("project");
    let base = match kind {
        "project" | "session" => Scope::Project,
        "all" => Scope::All,
        other => return Err(format!("unknown scope {other}; use session, project or all")),
    };
    if args.session.is_some() && kind != "session" {
        return Err("--session needs --scope session".into());
    }
    let sources = stats::sources(home, &current, &base).map_err(|e| e.to_string())?;
    let scope = if kind == "session" {
        let id = match &args.session {
            Some(id) => id.clone(),
            None => latest_session(&sources)?,
        };
        if !session_exists(&sources, &id)? {
            return Err(format!("no session {id} in project {}", current.name));
        }
        Scope::Session(SessionId(id))
    } else {
        base
    };
    let settings = config::load(home, &current, &library).map_err(|e| e.to_string())?;
    let q = Query { scope, window, now };
    let report = stats::report(&sources, &q, &settings).map_err(|e| e.to_string())?;
    if args.json {
        let calls = stats::calls(&sources, &q, &CallFilter::All, usize::MAX).map_err(|e| e.to_string())?;
        let body = serde_json::to_string_pretty(&stats::json(&report, &calls)).map_err(|e| e.to_string())?;
        return Ok(vec![body]);
    }
    let mut lines = vec![section_rule(&report.title, RULE_WIDTH)];
    lines.extend(stats::text(&report));
    Ok(lines)
}

/// Whether the project's database has a session with this id.
fn session_exists(sources: &[stats::Source], id: &str) -> Result<bool, String> {
    let source = sources.first().ok_or("no recorded sessions")?;
    source
        .db
        .read(|c| {
            Ok(c.query_row("SELECT 1 FROM sessions WHERE id = ?1", [id], |_| Ok(()))
                .optional()?
                .is_some())
        })
        .map_err(|e| e.to_string())
}

/// The most recent top-level session of the project.
fn latest_session(sources: &[stats::Source]) -> Result<String, String> {
    let source = sources.first().ok_or("no recorded sessions")?;
    source
        .db
        .read(|c| {
            Ok(c.query_row(
                "SELECT id FROM sessions WHERE parent_id IS NULL ORDER BY created_at DESC, id DESC LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{} has no recorded sessions", source.project))
}

pub fn run(args: &Args) -> ExitCode {
    let result = TeffHome::resolve().map_err(|e| e.to_string()).and_then(|home| {
        let dir = std::env::current_dir().map_err(|e| e.to_string())?;
        output(&home, &dir, args, SystemTime::now())
    });
    match result {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error  {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teff_store::{Db, now_ms};

    struct Fixture {
        _tmp: tempfile::TempDir,
        home: TeffHome,
        root: std::path::PathBuf,
    }

    /// Project `shop`: session `old` with one call long ago, session `new` with one call now.
    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("shop");
        std::fs::create_dir_all(&root).unwrap();
        let home = TeffHome::at(tmp.path().join("home"));
        home.ensure().unwrap();
        let library = Library::open(&home).unwrap();
        let folder = library.touch(&teff_store::project::discover(&root).unwrap()).unwrap();
        let db = Db::open(&folder.join("teff.db")).unwrap();
        let now = now_ms();
        db.write(move |tx| {
            for (id, at) in [("old", 1000), ("new", now)] {
                tx.execute(
                    "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES (?1, 'orchestrator', 'manual', 'efficient', ?2, ?2)",
                    rusqlite::params![id, at],
                )?;
                tx.execute(
                    "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, output, cost_usd, agent_type, created_at)
                     VALUES (?1, ?2, 1, 'p', 'm', 100, 10, 0.5, 'orchestrator', ?3)",
                    rusqlite::params![format!("u-{id}"), id, at],
                )?;
            }
            Ok(())
        })
        .unwrap();
        db.flush().unwrap();
        Fixture { _tmp: tmp, home, root }
    }

    fn args(scope: Option<&str>, window: Option<&str>) -> Args {
        Args { scope: scope.map(Into::into), window: window.map(Into::into), ..Args::default() }
    }

    fn run(f: &Fixture, a: &Args) -> Result<Vec<String>, String> {
        output(&f.home, &f.root, a, SystemTime::now())
    }

    #[test]
    fn the_defaults_are_the_project_over_all_time() {
        let f = fixture();
        let lines = run(&f, &args(None, None)).unwrap();
        assert!(lines[0].starts_with("── project shop · all time ─"), "{}", lines[0]);
        assert!(lines.contains(&"total  $1.00".to_string()), "{lines:?}");
        assert!(lines.contains(&"model calls  2".to_string()));
    }

    #[test]
    fn window_narrows_the_numbers_and_scope_all_spans_projects() {
        let f = fixture();
        let today = run(&f, &args(Some("project"), Some("today"))).unwrap();
        assert!(today[0].starts_with("── project shop · today ─"), "{}", today[0]);
        assert!(today.contains(&"model calls  1".to_string()), "{today:?}");
        let all = run(&f, &args(Some("all"), Some("today"))).unwrap();
        assert!(all[0].starts_with("── all projects · today ─"), "{}", all[0]);
        assert!(all.contains(&"model calls  1".to_string()));
    }

    #[test]
    fn a_session_scope_takes_the_given_session_or_the_latest() {
        let f = fixture();
        let given = Args { session: Some("old".into()), ..args(Some("session"), None) };
        let old = run(&f, &given).unwrap();
        assert!(old[0].contains("this session"), "{}", old[0]);
        assert!(old.contains(&"model calls  1".to_string()));
        // `new` is the latest: its call is today's
        let latest = run(&f, &args(Some("session"), None)).unwrap();
        assert!(latest[0].contains("this session · since "), "{}", latest[0]);
        assert!(latest.contains(&"model calls  1".to_string()));
        assert_ne!(old[0], latest[0], "the start times differ");
    }

    #[test]
    fn an_unknown_session_or_a_session_without_its_scope_is_an_error() {
        let f = fixture();
        let unknown = Args { session: Some("nosuch".into()), ..args(Some("session"), None) };
        assert_eq!(run(&f, &unknown).unwrap_err(), "no session nosuch in project shop");
        let unscoped = Args { session: Some("old".into()), ..args(Some("project"), None) };
        assert!(run(&f, &unscoped).unwrap_err().contains("--session needs --scope session"));
    }

    #[test]
    fn a_database_error_is_reported_not_read_as_no_sessions() {
        let f = fixture();
        let library = Library::open(&f.home).unwrap();
        let folder = library.folder(&library.get("shop").unwrap().unwrap());
        let db = Db::open(&folder.join("teff.db")).unwrap();
        db.write(|tx| {
            tx.execute_batch("DELETE FROM usage_log; DROP TABLE sessions;")?;
            Ok(())
        })
        .unwrap();
        db.flush().unwrap();
        let err = run(&f, &args(Some("session"), None)).unwrap_err();
        assert!(err.contains("no such table"), "{err}");
    }

    #[test]
    fn project_names_a_project_from_anywhere_and_bad_flags_are_errors() {
        let f = fixture();
        let elsewhere = f.root.parent().unwrap().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let named = Args { project: Some("shop".into()), ..Args::default() };
        assert!(output(&f.home, &elsewhere, &named, SystemTime::now()).unwrap()[0].contains("project shop"));
        let missing = Args { project: Some("nosuch".into()), ..Args::default() };
        assert_eq!(output(&f.home, &elsewhere, &missing, SystemTime::now()).unwrap_err(), "no project named nosuch");
        assert!(run(&f, &args(Some("galaxy"), None)).unwrap_err().contains("unknown scope galaxy"));
        assert!(run(&f, &args(None, Some("1y"))).unwrap_err().contains("unknown window 1y"));
    }

    #[test]
    fn json_is_the_export_with_every_call() {
        let f = fixture();
        let out = run(&f, &Args { json: true, ..args(Some("project"), Some("30d")) }).unwrap();
        assert_eq!(out.len(), 1);
        let v: serde_json::Value = serde_json::from_str(&out[0]).unwrap();
        assert_eq!((v["scope"].as_str(), v["window"].as_str()), (Some("project"), Some("30d")));
        assert_eq!(v["calls"].as_array().unwrap().len(), 1, "only the call inside 30 days");
        assert_eq!(v["sections"]["spend"]["total"], "$0.50");
        assert!(v["by_agent"].is_array() && v["by_model"].is_array() && v["generated_at"].is_string());
        let all = run(&f, &Args { json: true, ..args(None, None) }).unwrap();
        let v: serde_json::Value = serde_json::from_str(&all[0]).unwrap();
        assert_eq!(v["calls"].as_array().unwrap().len(), 2);
    }
}
