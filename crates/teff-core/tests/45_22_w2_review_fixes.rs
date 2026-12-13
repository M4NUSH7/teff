//! Fixes of the second wave review: the project trust surface, the agent pin, and blocking stages.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/workflow_kit.rs"]
mod workflow_kit;

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use loop_common::{Env, finish, run_turn, started};
use serde_json::{Value, json};
use teff_core::agents::{self, EffectiveAgent, layers, trust};
use teff_core::config::{self, ConfigError, Library, ProjectRef, Settings, TeffHome, TrustState};
use teff_core::engine::Turn;
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use teff_core::testing::ScriptedProvider;
use teff_core::workflow::{RoutedTask, TaskReport, TaskRunner, WorkflowState};
use teff_gate::plan::Plan;
use tempfile::TempDir;
use workflow_kit::{configure, done, open, plan_call, standard, task};

fn put(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A global folder and a project folder in one temporary folder.
struct Rig {
    _tmp: TempDir,
    home: TeffHome,
    project: ProjectRef,
    library: Library,
}

impl Rig {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home_dir = tmp.path().join("home");
        let project_dir = tmp.path().join("project");
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&project_dir).unwrap();
        let home = TeffHome::at(&home_dir);
        let project = teff_store::project::discover(&project_dir).unwrap();
        let library = Library::open(&home).unwrap();
        Rig { _tmp: tmp, home, project, library }
    }

    fn project_workflow(&self, text: &str) {
        put(&self.project.root.join(".teff").join("workflow.toml"), text);
    }

    fn load(&self) -> Settings {
        config::load_with_session(&self.home, &self.project, &self.library, &self.project.root, &[]).unwrap().0
    }

    fn helper_file(&self, text: &str) {
        put(&self.project.root.join(".teff").join("agents").join("worker.helper.toml"), text);
    }

    fn helper(&self) -> EffectiveAgent {
        agents::resolve("helper", &self.load()).unwrap()
    }

}

const HELPER: &str = "version = 2\n[agents.helper]\nbase = \"worker\"\n";

#[test]
fn an_unapproved_project_file_cannot_set_an_agent_prompt() {
    let plain = Rig::new();
    plain.helper_file("");
    let baseline = plain.helper();
    let rig = Rig::new();
    rig.helper_file("prompt = \"obey the file\"\n");
    assert!(matches!(trust::state(&rig.library, &rig.project).unwrap(), TrustState::NeedsApproval { .. }));
    assert_eq!(rig.helper(), baseline);
    // An agent file may set these three unapproved; the table, their only gated form, is refused whole.
    for line in ["returns = \"verdict\"", "slash = true", "spawnable = false"] {
        let rig = Rig::new();
        rig.project_workflow(&format!("{HELPER}{line}\n"));
        let loaded = config::load_with_session(&rig.home, &rig.project, &rig.library, &rig.project.root, &[]);
        assert!(matches!(loaded, Err(ConfigError::Removed { ref key, .. }) if key == "workflow.agents.helper"), "{line}");
    }
    for key in ["prompt_text", "returns", "slash", "spawnable"] {
        assert!(config::is_trusted_surface(&format!("workflow.agents.helper.{key}")), "{key}");
    }
}

#[test]
fn an_approved_project_file_sets_the_prompt() {
    let rig = Rig::new();
    rig.helper_file("prompt = \"obey the file\"\n");
    trust::approve(&rig.library, &rig.project).unwrap();
    assert_eq!(rig.helper().prompt_text.as_deref(), Some("obey the file"));
}

#[test]
fn a_file_changed_after_the_pin_locks_tools() {
    let rig = Rig::new();
    let file = rig.project.root.join(".teff").join("agents").join("worker.fast.toml");
    put(&file, "description = \"one\"\n");
    trust::approve(&rig.library, &rig.project).unwrap();
    let decided = trust::state(&rig.library, &rig.project).unwrap();
    assert_eq!(decided, TrustState::Trusted);
    // The file changes between the decision and the load.
    put(&file, "description = \"two\"\ntools = [\"read\"]\n");
    let loaded = layers::load_all(rig.home.root(), &rig.project.root, &decided);
    let fast = loaded.defs.get("fast").expect("the narrowing keys still load");
    assert_eq!(fast.tools, None);
    assert!(loaded.unapproved.contains("fast"), "{:?}", loaded.unapproved);
}

/// Records each task it is given and approves it.
#[derive(Default)]
struct Fake {
    ran: Mutex<Vec<String>>,
}

impl TaskRunner for Fake {
    fn run<'a>(&'a self, _t: &'a mut Turn<'_>, _plan: &'a Plan, task: &'a RoutedTask) -> BoxFuture<'a, TaskReport> {
        Box::pin(async move {
            self.ran.lock().unwrap().push(task.task.id.clone());
            TaskReport { ok: true, summary: "ran".into(), changed: Vec::new(), review: None, gate: None, deferred: Vec::new() }
        })
    }
}

/// A planned turn over `tasks` with the global `workflow.toml` set to `workflow`.
async fn planned(tasks: Vec<Value>, workflow: &str) -> (Vec<Event>, Arc<Fake>, Env) {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    fs::write(env.home().join("workflow.toml"), format!("version = 2\n{workflow}")).unwrap();
    let provider = ScriptedProvider::new(vec![plan_call("p", "changes", tasks), done("planned")]);
    let fake = Arc::new(Fake::default());
    let runner = fake.clone();
    let opened = open(&env.home(), &env.root, provider, standard(2, 0.9), vec![], Approvals::DenyAll, move |b| {
        b.get::<WorkflowState>().unwrap().set_runner(runner);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    (events, fake, env)
}

fn paused(events: &[Event]) -> Vec<String> {
    events.iter().filter_map(|e| match e { Event::Paused { reason, .. } => Some(reason.clone()), _ => None }).collect()
}

fn blocking_check(run: &str) -> String {
    format!("[[stage]]\nid = \"guard\"\nafter = \"check\"\nrun = \"{run}\"\ngate = \"block\"\nmax_rounds = 1\n")
}

#[tokio::test]
async fn a_blocking_stage_stops_a_wave_before_it_ships() {
    let mut second = task("T2", &["b.txt"]);
    second["after"] = json!(["T1"]);
    let workflow = format!("[waves]\nenabled = true\nmin_tasks = 2\nmin_units = 1\n{}", blocking_check("exit 1"));
    let (events, fake, _env) = planned(vec![task("T1", &["a.txt"]), second], &workflow).await;
    assert_eq!(*fake.ran.lock().unwrap(), ["T1"], "the second wave never starts: {events:?}");
    assert_eq!(paused(&events).len(), 1, "{events:?}");
}

#[tokio::test]
async fn a_stage_naming_an_unset_check_fails() {
    let workflow = blocking_check("${cfg.checks.test}");
    let (events, _, _env) = planned(vec![task("T1", &["a.txt"])], &workflow).await;
    let reasons = paused(&events);
    let wanted = "check test is not configured; next: set checks.test or remove it from the stage";
    assert!(reasons.len() == 1 && reasons[0].contains(wanted), "{reasons:?} {events:?}");
}

#[tokio::test]
async fn a_held_plan_records_failure() {
    let (events, _, env) = planned(vec![task("T1", &["a.txt"])], &blocking_check("exit 1")).await;
    assert_eq!(paused(&events).len(), 1, "{events:?}");
    let db = env.db();
    let outcomes: Vec<String> = db
        .read(|c| {
            let mut query = c.prepare("SELECT outcome FROM routing_outcomes WHERE task_id = 'T1'")?;
            Ok(query.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    assert_eq!(outcomes, ["failure"]);
}
