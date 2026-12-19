//! The history reader stops with the engine, so the events channel closes before `wait`.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use teff_core::engine::DirectPipeline;
use teff_core::protocol::{Event, Op};
use teff_core::session::{Approvals, BuilderFn, SessionOptions, open, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels};
use teff_store::TeffHome;

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[tokio::test]
async fn the_events_channel_closes_after_shutdown_without_wait() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    for (key, value) in [
        ("user.name", "t"),
        ("user.email", "t@example.invalid"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git(&root, &["config", key, value]);
    }
    std::fs::write(root.join("value.txt"), "keep this fixture\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "add the fixture"]);

    std::fs::create_dir_all(temp.path().join("home")).unwrap();
    std::fs::write(
        temp.path().join("home/config.toml"),
        "[index.history]\non = ['start']\n[history.reasons]\nmodel = 'off'\n",
    )
    .unwrap();
    let home = TeffHome::at(temp.path().join("home"));
    let mut prepared = prepare_in(home, &root).unwrap();
    prepared.settings.workflow.roles.default = vec!["scripted/scripted-1".parse().unwrap()];
    // No turn runs; the empty script keeps session end off the network.
    let builder: BuilderFn = Box::new(|b| {
        b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(Vec::new())))));
        b.pipeline(Arc::new(DirectPipeline));
    });
    let (mut front, handle) = open(prepared, SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(builder),
        ..Default::default()
    })
    .unwrap();

    tokio::time::timeout(Duration::from_secs(10), async {
        front.ops.send(Op::Shutdown).await.unwrap();
        let mut ended = false;
        while let Some(event) = front.events.recv().await {
            if matches!(event, Event::SessionEnded) {
                ended = true;
            }
        }
        assert!(ended, "SessionEnded must precede channel closure");
    })
    .await
    .expect("the events channel must close within 10 seconds of shutdown");
    tokio::time::timeout(Duration::from_secs(5), handle.wait()).await.unwrap().unwrap();
}
