//! Retrieval into the dynamic block: the judge-relevant memories only, within the token budget,
//! ordered; the unfiltered top three without the judge; nothing found, no section.

#[path = "memory_support.rs"]
mod support;

use std::sync::{Arc, Mutex};

use support::*;
use teff_core::context::{DynamicSection, TurnInfo, TurnPart};
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Retrieval};
use teff_core::protocol::{Role, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::engine_with;
use teff_gate::ask::Asker;
use teff_provider::Part;

fn put(store: &MemoryStore, content: &str) -> String {
    store.insert(&NewMemory::new(content, MemoryType::Convention)).unwrap().id
}

fn info(prompt: &str) -> TurnInfo {
    TurnInfo {
        write_set: true,
        session: SessionId("s1".into()),
        turn: 1,
        role: Role::Orchestrator,
        prompt: prompt.into(),
        context_used: 0.1,
    }
}

const PROMPT: &str = "how should I format Go files with tabs?";

struct Rig {
    _tmp: tempfile::TempDir,
    store: Arc<MemoryStore>,
    m1: String,
    m2: String,
    m3: String,
    m4: String,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    let store = Arc::new(MemoryStore::new(db));
    Rig {
        m1: put(&store, "Go files use tabs -> run gofmt"),
        m2: put(&store, "tabs in Makefiles are required"),
        m3: put(&store, "prefer short commit messages"),
        m4: put(&store, "format of Go files is checked in CI by gofmt"),
        store,
        _tmp: tmp,
    }
}

/// Relevant when the memory mentions `gofmt`; the CI one is the more probable.
fn scripted() -> Arc<Asker> {
    asker(|card, _| {
        if card.contains("checked in CI") {
            answer(teff_gate::protocol::Decoded::Noul(true), 0.97)
        } else if card.contains("run gofmt") {
            answer(teff_gate::protocol::Decoded::Noul(true), 0.9)
        } else if card.contains("Makefiles") {
            unknown()
        } else {
            no()
        }
    })
}

#[tokio::test]
async fn only_judge_relevant_memories_come_back_most_probable_first() {
    let r = rig();
    let got = Retrieval::new(r.store.clone(), Some(scripted()), 1500).build(PROMPT).await.unwrap();
    assert_eq!(
        got,
        format!(
            "memories:\n- [{}] format of Go files is checked in CI by gofmt\n- [{}] Go files use tabs -> run gofmt",
            r.m4, r.m1
        )
    );
    assert!(!got.contains(&r.m2) && !got.contains(&r.m3), "unknown and no are dropped");
}

#[tokio::test]
async fn the_section_stays_within_the_memory_budget() {
    let r = rig();
    let full = Retrieval::new(r.store.clone(), Some(scripted()), 1500).build(PROMPT).await.unwrap();
    let first_only = full.lines().take(2).collect::<Vec<_>>().join("\n");
    let budget = teff_core::tokens::count(&first_only);
    let got = Retrieval::new(r.store.clone(), Some(scripted()), budget).build(PROMPT).await.unwrap();
    assert_eq!(got, first_only);
    assert!(teff_core::tokens::count(&got) <= budget);
    // A budget the first memory does not fit in gives no section.
    assert_eq!(Retrieval::new(r.store.clone(), Some(scripted()), 5).build(PROMPT).await, None);
    assert_eq!(Retrieval::new(r.store.clone(), Some(scripted()), 0).build(PROMPT).await, None);
}

#[tokio::test]
async fn without_a_judge_the_top_five_by_bm25_are_marked_unfiltered() {
    let r = rig();
    for extra in ["tabs and files and format one", "tabs and files and format two"] {
        put(&r.store, extra);
    }
    let unavailable = Arc::new(Asker::new(Arc::new(teff_core::tokens::count), None));
    for asker in [Some(unavailable), None] {
        let got = Retrieval::new(r.store.clone(), asker, 1500).build(PROMPT).await.unwrap();
        let mut lines = got.lines();
        assert_eq!(lines.next(), Some("memories (unfiltered):"));
        assert_eq!(lines.count(), 5, "{got}");
    }
}

#[tokio::test]
async fn nothing_found_gives_no_section() {
    let r = rig();
    assert_eq!(Retrieval::new(r.store.clone(), Some(scripted()), 1500).build("completely unrelated question").await, None);
    // Found, but the judge calls none relevant.
    let none = asker(|_, _| no());
    assert_eq!(Retrieval::new(r.store.clone(), Some(none), 1500).build(PROMPT).await, None);
}

#[tokio::test]
async fn a_long_prompt_is_cut_so_the_card_fits_800_tokens() {
    let r = rig();
    let widest = Arc::new(Mutex::new(0usize));
    let seen = widest.clone();
    // The engine's own counter, as the installed asker has it.
    let a = Arc::new(
        Asker::scripted(Arc::new(move |_use, card: &teff_gate::protocol::Card, qs: &[teff_gate::protocol::Question]| {
            let mut w = seen.lock().unwrap();
            *w = (*w).max(teff_core::tokens::count(&card.text));
            qs.iter().map(|_| yes()).collect()
        }))
        .with_counter(Arc::new(teff_core::tokens::count)),
    );
    let long = format!("{PROMPT} {}", "padding words about nothing in particular ".repeat(600));
    let got = Retrieval::new(r.store.clone(), Some(a), 1500).build(&long).await.unwrap();
    assert!(got.contains("Go files use tabs"), "the memory still reaches the judge whole");
    let widest = *widest.lock().unwrap();
    assert!(widest > 0 && widest <= 800, "{widest}");
}

#[tokio::test]
async fn it_is_the_memories_section_of_the_dynamic_block() {
    let r = rig();
    let part = Retrieval::new(r.store.clone(), Some(scripted()), 1500);
    assert_eq!(part.section(), DynamicSection::Memories);
    assert!(part.render(&info(PROMPT)).await.unwrap().starts_with("memories:"));
    assert_eq!(part.render(&info("nothing here")).await, None);
}

#[tokio::test]
async fn the_wired_session_puts_memories_into_the_request_within_the_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    // The project's database exists before the session, with a memory in it.
    let prepared = teff_core::session::prepare_in(teff_store::TeffHome::at(teff_core::testing::test_home(&root)), &root).unwrap();
    let id = {
        let db = Arc::new(teff_store::Db::open(&prepared.folder.join("teff.db")).unwrap());
        put(&MemoryStore::new(db), "Go files use tabs -> run gofmt")
    };
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_with(&root, script.clone(), Approvals::Interactive, |_| {});
    front
        .ops
        .send(teff_core::protocol::Op::UserPrompt { text: PROMPT.into(), images: vec![] })
        .await
        .unwrap();
    while !matches!(front.events.recv().await, Some(teff_core::protocol::Event::TurnEnded { .. }) | None) {}
    front.ops.send(teff_core::protocol::Op::Shutdown).await.unwrap();
    while !matches!(front.events.recv().await, Some(teff_core::protocol::Event::SessionEnded) | None) {}
    handle.wait().await.unwrap();

    let req = &script.requests()[0];
    let last = req.messages.last().unwrap();
    let text: String = last.parts.iter().filter_map(|p| if let Part::Text(t) = p { Some(t.as_str()) } else { None }).collect();
    assert!(text.contains(&format!("- [{id}] Go files use tabs -> run gofmt")), "{text}");
    // No judge tier in the test home: unfiltered.
    assert!(text.contains("memories (unfiltered):"), "{text}");
}

#[tokio::test]
async fn prompt_words_never_match_a_memory_through_metadata_alone() {
    let r = rig();
    let year = 1970 + teff_store::now_ms() / 31_556_952_000;
    let retrieval = Retrieval::new(r.store.clone(), None, 1500);
    for prompt in [
        "update the user settings memory cache".to_string(),
        "memory status fresh convention".to_string(),
        format!("what happened in {year}"),
    ] {
        assert_eq!(retrieval.build(&prompt).await, None, "{prompt}");
    }
    assert!(retrieval.build("gofmt tabs").await.is_some(), "content words still match");
}

#[tokio::test]
async fn a_prompt_without_keywords_injects_nothing() {
    let r = rig();
    // Two-letter words and stopwords only: the index must not answer with its newest rows.
    let unavailable = Arc::new(Asker::new(Arc::new(teff_core::tokens::count), None));
    for asker in [None, Some(unavailable), Some(scripted())] {
        assert_eq!(Retrieval::new(r.store.clone(), asker, 1500).build("ok, go on").await, None);
    }
}

#[tokio::test]
async fn a_session_started_in_a_subfolder_checks_citations_against_the_project_root() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("proj");
    let sub = project.join("crates/foo");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(project.join("src/a.rs"), "fn one() {}\n").unwrap();
    let home = teff_store::TeffHome::at(teff_core::testing::test_home(&sub));
    let prepared = teff_core::session::prepare_in(home, &sub).unwrap();
    assert_eq!(prepared.project.root, teff_store::project::canonical(&project).unwrap());
    let id = {
        let db = Arc::new(teff_store::Db::open(&prepared.folder.join("teff.db")).unwrap());
        let mut n = NewMemory::new("Go files use tabs -> run gofmt", MemoryType::Convention);
        n.sources = vec!["src/a.rs".into()];
        MemoryStore::new(db).with_root(prepared.project.root.clone()).insert(&n).unwrap().id
    };
    drop(prepared);
    let script = teff_core::testing::ScriptedProvider::new(vec![teff_core::testing::text_reply("ok")]);
    let (mut front, handle) = engine_with(&sub, script.clone(), Approvals::Interactive, |_| {});
    front
        .ops
        .send(teff_core::protocol::Op::UserPrompt { text: PROMPT.into(), images: vec![] })
        .await
        .unwrap();
    while !matches!(front.events.recv().await, Some(teff_core::protocol::Event::TurnEnded { .. }) | None) {}
    front.ops.send(teff_core::protocol::Op::Shutdown).await.unwrap();
    while !matches!(front.events.recv().await, Some(teff_core::protocol::Event::SessionEnded) | None) {}
    handle.wait().await.unwrap();

    let req = &script.requests()[0];
    let last = req.messages.last().unwrap();
    let text: String = last.parts.iter().filter_map(|p| if let Part::Text(t) = p { Some(t.as_str()) } else { None }).collect();
    assert!(text.contains(&format!("- [{id}] Go files use tabs -> run gofmt")), "{text}");
}
