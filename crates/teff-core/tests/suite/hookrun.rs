//! External hook runner: filter, stdin JSON, replies, timeout, last(), untrusted.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use teff_core::config::{self, HookEvent as CfgEvent};
use teff_core::hooks::{Hook, HookDecision, HookEvent, HookKind};
use teff_core::hookrun::HookRunner;
use teff_core::protocol::{CallId, Role, SessionId};
use teff_store::{Db, TeffHome, rows};
use tempfile::TempDir;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/hooks")
        .join(name)
}

fn entry(event: CfgEvent, matcher: Option<&str>, file: &str, timeout_ms: u64) -> config::Hook {
    config::Hook {
        event,
        matcher: matcher.map(str::to_string),
        run: fixture(file).to_string_lossy().into_owned(),
        timeout_ms,
        fail_closed: false,
        agent: None,
    }
}

fn pre_tool(tool: &str) -> HookEvent {
    HookEvent::PreTool {
        session: SessionId("sess".into()),
        turn: 1,
        call: CallId("call".into()),
        role: Role::Orchestrator,
        tool: tool.into(),
        input: json!({"x": 1}),
    }
}

fn runner(hooks: Vec<config::Hook>, db: Option<Arc<Db>>) -> (TempDir, HookRunner) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    (tmp, HookRunner::new(hooks, root, db))
}

#[tokio::test]
async fn event_and_match_filtering() {
    let (_t, r) = runner(
        vec![entry(CfgEvent::PreTool, Some("shell"), &script("deny"), 8000)],
        None,
    );
    assert!(r.wants(HookKind::PreTool, Some("shell")));
    assert!(!r.wants(HookKind::PreTool, Some("read")));
    assert!(!r.wants(HookKind::SessionEnd, Some("shell")));
    let reply = r.run(&pre_tool("read")).await;
    assert!(reply.decision.is_none());
    let reply = r.run(&pre_tool("shell")).await;
    assert_eq!(reply.decision, Some(HookDecision::Deny));
    assert_eq!(reply.reason.as_deref(), Some("x"));
}

fn pre_git(action: &str) -> HookEvent {
    HookEvent::PreGit {
        session: SessionId("sess".into()),
        action: action.into(),
        args: vec![],
        message: None,
    }
}

#[tokio::test]
async fn a_pre_git_match_is_the_git_action() {
    // The `Check before a commit` template: `pre_git` with `match = "commit"`.
    let (_t, r) = runner(
        vec![entry(CfgEvent::PreGit, Some("commit"), &script("deny"), 8000)],
        None,
    );
    assert_eq!(r.run(&pre_git("commit")).await.decision, Some(HookDecision::Deny));
    for action in ["push", "branch", "stash"] {
        assert!(r.run(&pre_git(action)).await.decision.is_none(), "{action}");
    }
    // The pre-filter has no action to compare: the entry stays a candidate.
    assert!(r.wants(HookKind::PreGit, None));
    assert!(!r.wants(HookKind::PreTool, Some("commit")));
    // An entry with no `match` still fires for every action.
    let (_t, all) = runner(vec![entry(CfgEvent::PreGit, None, &script("deny"), 8000)], None);
    for action in ["commit", "push", "branch"] {
        assert_eq!(all.run(&pre_git(action)).await.decision, Some(HookDecision::Deny), "{action}");
    }
}

#[tokio::test]
async fn empty_reply_decision_reply_and_rewrite() {
    let (_t, r) = runner(
        vec![
            entry(CfgEvent::PreTool, Some("shell"), "empty.ps1", 8000),
            entry(CfgEvent::PreTool, Some("read"), "rewrite.ps1", 8000),
            entry(CfgEvent::PreTool, Some("write"), "ask.ps1", 8000),
        ],
        None,
    );
    let empty = r.run(&pre_tool("shell")).await;
    assert!(empty.decision.is_none());
    assert!(empty.input.is_none());
    let rewrite = r.run(&pre_tool("read")).await;
    assert_eq!(rewrite.input, Some(json!({"rewritten": true})));
    let ask = r.run(&pre_tool("write")).await;
    assert_eq!(ask.decision, Some(HookDecision::Ask));
}

#[tokio::test]
async fn invalid_json_logged_and_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&tmp.path().join("t.db")).unwrap());
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let r = HookRunner::new(
        vec![entry(CfgEvent::PreTool, None, &script("invalid"), 8000)],
        root,
        Some(db.clone()),
    );
    let reply = r.run(&pre_tool("shell")).await;
    assert!(reply.decision.is_none());
    db.flush().unwrap();
    let errors = db.read(|c| rows::errors(c, 10)).unwrap();
    assert!(
        errors.iter().any(|e| e.kind == "hook" && e.message.contains("invalid JSON")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn timeout_kills_and_is_ignored() {
    let (_t, r) = runner(vec![entry(CfgEvent::PreTool, None, "slow.ps1", 1000)], None);
    let start = std::time::Instant::now();
    let reply = r.run(&pre_tool("shell")).await;
    assert!(reply.decision.is_none(), "{reply:?}");
    assert!(start.elapsed().as_secs() < 8, "timed out hook must not run 10s");
    let last = r.last();
    assert_eq!(last.len(), 1);
    assert!(!last[0].ok);
    assert!(
        last[0].detail.as_deref().is_some_and(|d| d.contains("timed out")),
        "{last:?}"
    );
}

#[tokio::test]
async fn last_reports_each_entry() {
    let (_t, r) = runner(
        vec![
            entry(CfgEvent::PreTool, Some("shell"), &script("deny"), 8000),
            entry(CfgEvent::PostTool, None, &script("empty"), 8000),
        ],
        None,
    );
    let _ = r.run(&pre_tool("shell")).await;
    let last = r.last();
    assert_eq!(last.len(), 2);
    assert_eq!(last[0].event, HookKind::PreTool);
    assert!(last[0].ok);
    assert_eq!(last[1].at, 0);
}

#[tokio::test]
async fn nonzero_exit_still_parses() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&tmp.path().join("t.db")).unwrap());
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let r = HookRunner::new(
        vec![entry(CfgEvent::PreTool, None, &script("nonzero"), 8000)],
        root,
        Some(db.clone()),
    );
    let reply = r.run(&pre_tool("shell")).await;
    assert_eq!(reply.decision, Some(HookDecision::Ask));
    db.flush().unwrap();
}

#[test]
fn untrusted_project_hooks_never_run() {
    let tmp = tempfile::tempdir().unwrap();
    let home = TeffHome::at(tmp.path().join("home"));
    home.ensure().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(root.join(".teff")).unwrap();
    let hook = fixture("deny.ps1");
    std::fs::write(
        root.join(".teff").join("config.toml"),
        format!(
            "[[hooks]]\nevent = \"pre_tool\"\nmatch = \"shell\"\nrun = \"{}\"\n",
            hook.display().to_string().replace('\\', "/")
        ),
    )
    .unwrap();
    let project = teff_store::project::discover(&root).unwrap();
    let library = teff_store::Library::open(&home).unwrap();
    let settings = teff_core::config::load_with_sources(&home, &project, &library, &root)
        .unwrap()
        .0;
    assert!(
        settings.config.hooks.is_empty(),
        "unpinned project hooks must be stripped: {:?}",
        settings.config.hooks
    );
    let runner = HookRunner::new(settings.config.hooks, root, None);
    assert!(!runner.wants(HookKind::PreTool, Some("shell")));
}

fn script(name: &str) -> String {
    format!("{name}.{}", if cfg!(windows) { "ps1" } else { "sh" })
}

fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .stdin(std::process::Stdio::null())
            .output()
            .expect("tasklist runs");
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

async fn wait_for(what: &str, limit: std::time::Duration, mut done: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn timeout_kills_the_hooks_whole_process_tree() {
    let (t, r) = runner(
        vec![entry(CfgEvent::PreTool, None, &script("grandchild"), 6000)],
        None,
    );
    let pidfile = t.path().join("proj").join("grandchild.pid");
    let mut event = pre_tool("shell");
    // A session of its own, so no other test's sweep touches this hook's owner.
    if let HookEvent::PreTool { session, .. } = &mut event {
        *session = SessionId("hook-tree-kill".into());
    }

    let run = r.run(&event);
    let watch = async {
        let mut pid = 0;
        wait_for("the grandchild to start", std::time::Duration::from_secs(30), || {
            pid = std::fs::read_to_string(&pidfile)
                .ok()
                .and_then(|t| t.trim_start_matches('\u{feff}').trim().parse().ok())
                .unwrap_or(0);
            pid != 0
        })
        .await;
        assert!(alive(pid), "the grandchild runs while the hook sleeps");
        pid
    };
    let (reply, pid) = tokio::join!(run, watch);
    assert!(reply.decision.is_none(), "{reply:?}");
    let last = r.last();
    assert!(!last[0].ok, "{last:?}");
    assert!(last[0].detail.as_deref().is_some_and(|d| d.contains("timed out")), "{last:?}");
    wait_for("the grandchild to die", std::time::Duration::from_secs(10), || !alive(pid)).await;
}

#[tokio::test]
async fn a_hook_that_fills_stderr_still_answers() {
    let (_t, r) = runner(
        vec![entry(CfgEvent::PreTool, None, &script("chatty"), 20_000)],
        None,
    );
    let start = std::time::Instant::now();
    let reply = r.run(&pre_tool("shell")).await;
    assert_eq!(reply.decision, Some(HookDecision::Deny), "{reply:?}");
    assert_eq!(reply.reason.as_deref(), Some("chatty"));
    assert!(start.elapsed().as_secs() < 15, "it did not wait for the timeout");
    assert!(r.last()[0].ok);
}

#[tokio::test]
async fn the_stderr_tail_is_the_detail_of_a_failed_hook() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&tmp.path().join("t.db")).unwrap());
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let r = HookRunner::new(
        vec![entry(CfgEvent::PreTool, None, &script("chatty_fail"), 20_000)],
        root,
        Some(db.clone()),
    );
    let _ = r.run(&pre_tool("shell")).await;
    let last = r.last();
    assert!(!last[0].ok);
    let detail = last[0].detail.clone().unwrap_or_default();
    assert!(detail.contains("last words"), "{detail}");
    assert!(!detail.contains("first-marker"), "only the tail is kept");
    assert!(detail.len() < 4096, "{}", detail.len());
    db.flush().unwrap();
    let errors = db.read(|c| rows::errors(c, 10)).unwrap();
    assert!(
        errors.iter().any(|e| e.kind == "hook"
            && e.context.as_deref().is_some_and(|c| c.contains("last words"))),
        "{errors:?}"
    );
}

#[tokio::test]
async fn the_timeout_message_names_the_effective_timeout() {
    // `timeout_ms = 0` means the 5000 ms default; the message says so rather than 0.
    let (_t, r) = runner(vec![entry(CfgEvent::PreTool, None, "slow.ps1", 0)], None);
    let _ = r.run(&pre_tool("shell")).await;
    let detail = r.last()[0].detail.clone().unwrap_or_default();
    assert!(detail.contains("timed out after 5000 ms"), "{detail}");
}
