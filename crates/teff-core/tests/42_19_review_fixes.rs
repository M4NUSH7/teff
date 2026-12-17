//! Review fixes: bounded search hits, plan file safety, scout line count, the hard compaction share.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use teff_core::commands::settings_index::HAND;
use teff_core::config::{self, Config, ConfigError, HarnessCell, Instructions, Settings, Target, TrustState, Workflow};
use teff_core::kernel::plan_file::{from_plan, parse, render, write};
use teff_core::protocol::{CallId, Role, SessionId, ToolStatus};
use teff_core::subagents::SubRole;
use teff_core::subagents::returns::validate;
use teff_core::tool::{AgentInfo, ToolCx, ToolProvider};
use teff_core::tools::BuiltinTools;
use teff_gate::plan::{Plan, TaskPlan};
use teff_store::{Db, Library, TeffHome};
use tokio::sync::watch;

fn source(rel: &str) -> String {
    std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

#[tokio::test]
async fn search_keeps_at_most_max_hits_per_file_and_the_exact_more_count() {
    const MAX: usize = 5;
    let tmp = tempfile::tempdir().unwrap();
    let base = teff_store::project::canonical(tmp.path()).unwrap();
    let (root, folder, home) = (base.join("proj"), base.join("library").join("proj-x"), base.join("teff-home"));
    for dir in [&root, &folder, &home] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let many: String = (1..=3 * MAX).map(|i| format!("needle {i}\n")).collect();
    std::fs::write(root.join("a.txt"), "needle first\n").unwrap();
    std::fs::write(root.join("b.txt"), many).unwrap();
    std::fs::write(root.join("c.txt"), "needle last\n").unwrap();

    let settings = Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    };
    let (_cancel, cancelled) = watch::channel(false);
    let cx = ToolCx {
        session: SessionId("s1".into()),
        turn: 1,
        call: CallId("c1".into()),
        role: Role::Orchestrator,
        agent: None,
        root,
        folder: folder.clone(),
        db: Arc::new(Db::open(&folder.join("teff.db")).unwrap()),
        settings: Arc::new(settings),
        index: None,
        write_set: None,
        cancel: cancelled,
        harness: HarnessCell::default(),
        access: None,
        jobs: None,
    };
    let provider = BuiltinTools::new(home.clone(), home.join("no-such-rtk"), Vec::new());
    let agent = AgentInfo { role: Role::Orchestrator, depth: 0, writes: true, mcp: Vec::new(), skills: None };
    let tool = provider.tools(&agent).into_iter().find(|t| t.def().name == "search").expect("a search tool");
    let input = json!({"pattern": "needle", "max": MAX});
    tool.actions(&input, &cx).expect("actions");
    let out = tool.call(input, &cx).await;

    assert_eq!(out.status, ToolStatus::Ok);
    let mut want = vec!["a.txt:1: needle first".to_string()];
    want.extend((1..MAX).map(|i| format!("b.txt:{i}: needle {i}")));
    let total = 3 * MAX + 2;
    assert_eq!(out.content, format!("{}\n[{} more hits not shown]", want.join("\n"), total - MAX));
    assert!(source("src/tools/search.rs").contains("found.len() < self.max"), "the per-file vector is not capped");
}

#[test]
fn plan_round_trips_a_multi_line_goal_and_command() {
    let task = TaskPlan {
        id: "T1".into(),
        title: "Add the thing".into(),
        steps: vec!["\nDo X\r\n- [ ] T9 y\n".into()],
        write_set: vec!["src/x.rs\n".into(), "src/y\nz.rs".into()],
        commands: vec!["cargo check\n--all-targets".into()],
        verification: vec!["\ncargo test\r".into()],
        ..TaskPlan::default()
    };
    let milestones = from_plan(&Plan { tasks: vec![task], ..Plan::default() });
    assert_eq!(parse(&render(&milestones)).unwrap(), milestones);
    assert_eq!(milestones[0].goal, "Do X  - [ ] T9 y ");
    assert_eq!(milestones[0].write_set, ["src/x.rs", "src/y z.rs"]);
    assert_eq!(milestones[0].commands, ["cargo check --all-targets", "cargo test "]);
}

/// An explore return with one snippet of `snippet` lines and a one-line summary, both ending in a newline.
fn reply(snippet: usize) -> String {
    let text: String = (1..=snippet).map(|i| format!("line {i}\n")).collect();
    json!({"files": ["src/a.rs"], "snippets": [{"location": "src/a.rs:1", "text": text}], "summary": "found it\n"})
        .to_string()
}

#[test]
fn scout_lines_ignore_a_trailing_newline() {
    validate(SubRole::Explore, &reply(14)).expect("14 snippet lines and 1 summary line are 15 in total");
    let err = validate(SubRole::Explore, &reply(15)).unwrap_err();
    assert!(err.contains("return has 16 lines"), "{err}");
}

#[test]
fn compact_hard_is_in_the_defaults_template_and_both_lists() {
    let template: toml::Table = source("src/config/defaults.rs")
        .split_once("DEFAULT_CONFIG_TOML: &str = r#\"")
        .and_then(|(_, rest)| rest.split_once("\"#;"))
        .expect("the template literal")
        .0
        .parse()
        .unwrap();
    let value = template["context"].get("compact_hard").and_then(toml::Value::as_float);
    assert_eq!(value, Some(0.9), "defaults template");
    assert!(HAND.iter().any(|h| h.0 == "context.compact_hard"), "settings index");
    assert!(source("src/commands/harness_cmd.rs").contains("\"context.compact_hard\""), "harness key list");
}

struct Home {
    _tmp: tempfile::TempDir,
    home: TeffHome,
    project: teff_store::ProjectRef,
    library: Library,
}

impl Home {
    fn new() -> Home {
        let tmp = tempfile::tempdir().unwrap();
        let (home_dir, project_dir) = (tmp.path().join("home"), tmp.path().join("project"));
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();
        let home = TeffHome::at(&home_dir);
        let project = teff_store::project::discover(&project_dir).unwrap();
        let library = Library::open(&home).unwrap();
        Home { _tmp: tmp, home, project, library }
    }

    fn set(&self, key: &str, value: &str) -> Result<PathBuf, ConfigError> {
        config::set(&self.home, &self.project, key, value, Target::Global)
    }

    fn load(&self) -> Settings {
        config::load_with_sources(&self.home, &self.project, &self.library, &self.project.root).unwrap().0
    }
}

fn assert_refused(result: Result<PathBuf, ConfigError>) {
    let err = result.unwrap_err();
    assert!(matches!(err, ConfigError::Invalid { .. }), "{err}");
    let text = err.to_string();
    assert!(text.contains("context.compact_hard") && text.contains("context.compact_at"), "{text}");
}

#[test]
fn compact_hard_below_compact_at_is_refused() {
    let env = Home::new();
    // Against the default of the other key.
    assert_refused(env.set("context.compact_hard", "0.3"));
    assert_refused(env.set("context.compact_at", "0.95"));
    // Against the value the same file holds, whichever key is written.
    env.set("context.compact_at", "0.5").unwrap();
    env.set("context.compact_hard", "0.7").unwrap();
    assert_refused(env.set("context.compact_at", "0.8"));
    assert_refused(env.set("context.compact_hard", "0.4"));
    env.set("context.compact_hard", "0.5").expect("equal is not below");

    std::fs::write(env.home.config_toml(), "[context]\ncompact_at = 0.8\ncompact_hard = 0.7\n").unwrap();
    let settings = env.load();
    assert_eq!((settings.config.context.compact_at, settings.config.context.compact_hard), (0.6, 0.9));
    let warnings = settings.warnings.join("\n");
    assert!(warnings.contains("context.compact_hard") && warnings.contains("context.compact_at"), "{warnings}");
}

fn files_under(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries.map(Result::unwrap).map(|e| if e.path().is_dir() { files_under(&e.path()) } else { 1 }).sum()
    })
}

#[test]
fn plan_write_refuses_a_session_with_a_separator_or_dots() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(root.join(".teff").join("plans").join("a")).unwrap();
    for session in ["", "../x", "a/b", "a\\b", ".."] {
        let err = write(&root, session, &[]).expect_err(session);
        assert!(err.contains(&format!("`{session}`")), "{err}");
    }
    assert_eq!(files_under(dir.path()), 0);
}

#[test]
fn plan_write_leaves_no_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let plans = dir.path().join(".teff").join("plans");
    std::fs::create_dir_all(&plans).unwrap();
    // A temp file left by an interrupted write is reused and renamed away.
    std::fs::write(plans.join("s1.md.tmp"), "half").unwrap();
    let path = write(dir.path(), "s1", &[]).unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), render(&[]));
    assert!(!plans.join("s1.md.tmp").exists());
    // A rename that fails removes the temp file.
    std::fs::create_dir(plans.join("s2.md")).unwrap();
    write(dir.path(), "s2", &[]).unwrap_err();
    assert!(!plans.join("s2.md.tmp").exists());
}
