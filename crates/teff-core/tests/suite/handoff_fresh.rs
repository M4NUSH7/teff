use crate::subagents_kit as kit;
use crate::loop_common;
use crate::orchestrators_kit as okit;

use std::time::Duration;
use teff_core::protocol::Event;
use teff_core::session::Approvals;

const WAIT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn promote_probes_the_full_fresh_document() {
    tokio::time::timeout(WAIT, async {
        let env = loop_common::Env::new();
        kit::configure(&env.home(), "manual", "", None);
        let router = okit::Router::standard().holding(|req| okit::system_text(req).contains("Write one paragraph"));
        let o = kit::open(&env.home(), &env.root, kit::Fleet::single(router.clone()), kit::direct_ask(), Approvals::DenyAll, |_| {});
        let (mut front, handle) = (o.front, o.handle);
        let (old, _) = loop_common::started(&mut front).await;
        assert!(kit::errors(&loop_common::run_turn(&mut front, "first").await).is_empty());
        okit::command(&mut front, "handoff-next", "preserve the note").await;
        let mut rendered = false;
        for _ in 0..200 {
            if router.requests().iter().any(|r| okit::system_text(r).contains("Write one paragraph")) {
                rendered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(rendered, "the renderer reached its utility call");
        let db = env.db();
        let id = old.0.clone();
        db.write(move |tx| {
            tx.execute("INSERT INTO tool_calls(id,session_id,turn,tool,input,status,created_at) VALUES('after-render',?1,8,'late-edit','{}','ok',?2)", rusqlite::params![id, teff_store::now_ms() + 1])?;
            Ok(())
        }).unwrap();
        router.release(1);
        let events = loop_common::until(&mut front, |e| matches!(e, Event::OrchestratorSwitched { .. })).await;
        assert!(kit::errors(&events).is_empty(), "{events:?}");
        let probe = router.orchestrator_requests().into_iter().find(|r| okit::request_text(r).contains(okit::PROBE)).unwrap();
        let history = okit::request_text(&probe);
        assert!(history.contains("Tool call after-render: late-edit") && history.contains("## Live state") && history.contains("preserve the note"), "{history}");
        let path: String = db.read(|c| Ok(c.query_row("SELECT handoff_doc FROM sessions WHERE handoff_from=?1", [&old.0], |r| r.get(0))?)).unwrap();
        let document = std::fs::read_to_string(path).unwrap();
        assert!(history.contains(&document), "the probe sees the complete saved document");
        loop_common::finish(front, handle).await;
    }).await.expect("handoff and all waits finish within the timeout");
}

#[tokio::test]
async fn a_failed_handoff_leaves_the_document_without_the_fresh_sections() {
    tokio::time::timeout(WAIT, async {
        let env = loop_common::Env::new();
        kit::configure(&env.home(), "manual", "", None);
        let router = okit::Router::standard();
        let o = kit::open(&env.home(), &env.root, kit::Fleet::single(router.clone()), kit::direct_ask(), Approvals::DenyAll, |_| {});
        let (mut front, handle) = (o.front, o.handle);
        let _ = loop_common::started(&mut front).await;
        assert!(kit::errors(&loop_common::run_turn(&mut front, "first").await).is_empty());
        // The link step after the session began fails, so the handoff is abandoned.
        env.db()
            .write(|tx| {
                tx.execute_batch("CREATE TRIGGER block_link BEFORE UPDATE OF handoff_doc ON sessions BEGIN SELECT RAISE(ABORT, 'blocked'); END;")?;
                Ok(())
            })
            .unwrap();
        okit::command(&mut front, "handoff-next", "keep the note").await;
        let events = loop_common::until(&mut front, |e| matches!(e, Event::Error { message } if message.contains("handoff to"))).await;
        assert!(!events.is_empty());
        let folder = env.db_path().parent().unwrap().join("handoffs");
        let docs: Vec<_> = std::fs::read_dir(&folder).unwrap().filter_map(Result::ok).collect();
        assert_eq!(docs.len(), 1, "the renderer wrote one document");
        let text = std::fs::read_to_string(docs[0].path()).unwrap();
        assert!(!text.contains("## Since written") && !text.contains("## Live state"), "{text}");
        loop_common::finish(front, handle).await;
    }).await.expect("handoff failure finishes within the timeout");
}
