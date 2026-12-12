//! Retrieval into the dynamic block: the pipeline's packet text within the token budget when the gate passes;
//! nothing found, no section.

use crate::memory_support as support;

use std::sync::{Arc, Mutex};

use support::*;
use teff_core::context::{DynamicSection, TurnInfo, TurnPart};
use teff_core::memory::ask::{AskAnswer, AskPipeline, AskRequest, Coverage, Packet, PacketItem};
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Retrieval};
use teff_core::protocol::{Role, SessionId};
use teff_gate::ask::Asker;

const PACKET_TEXT: &str =
    "Memory records (searched 4, candidates 1, passed 1):\nmem:abc | 2026-01-01 | memory | cite: current\n> Go files use tabs";

/// A pipeline that finds the packet for a prompt about Go files and no record for any other.
struct Fake {
    answer: AskAnswer,
}

impl AskPipeline for Fake {
    fn ask(&self, req: &AskRequest, _budget_tokens: usize) -> Result<AskAnswer, String> {
        if req.question.contains("Go files") {
            return Ok(self.answer.clone());
        }
        let packet = Packet { items: Vec::new(), coverage: Coverage { searched: 4, candidates: 0, passed: 0 }, no_record: true };
        Ok(AskAnswer { packet, text: "no record".into() })
    }
}

fn fake() -> Arc<Fake> {
    let item = PacketItem {
        id: "mem:abc".into(),
        date: "2026-01-01".into(),
        kind: "memory".into(),
        cite: "current".into(),
        commit: None,
        lines: vec!["Go files use tabs".into()],
    };
    let packet = Packet { items: vec![item], coverage: Coverage { searched: 4, candidates: 1, passed: 1 }, no_record: false };
    Arc::new(Fake { answer: AskAnswer { packet, text: PACKET_TEXT.into() } })
}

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
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    let store = Arc::new(MemoryStore::new(db));
    put(&store, "Go files use tabs -> run gofmt");
    put(&store, "tabs in Makefiles are required");
    put(&store, "prefer short commit messages");
    put(&store, "format of Go files is checked in CI by gofmt");
    Rig { store, _tmp: tmp }
}

/// A judge that calls every prompt relevant.
fn scripted() -> Arc<Asker> {
    asker(|_, _| yes())
}

#[tokio::test]
async fn the_section_stays_within_the_memory_budget() {
    let r = rig();
    let got = Retrieval::new(r.store.clone(), Some(scripted()), 1500).with_pipeline(fake()).build(PROMPT).await.unwrap();
    assert_eq!(got, PACKET_TEXT);
    assert!(teff_core::tokens::count(&got) <= 1500);
    // A budget the packet text does not fit in gives no section.
    assert_eq!(Retrieval::new(r.store.clone(), Some(scripted()), 5).with_pipeline(fake()).build(PROMPT).await, None);
    assert_eq!(Retrieval::new(r.store.clone(), Some(scripted()), 0).with_pipeline(fake()).build(PROMPT).await, None);
}

#[tokio::test]
async fn nothing_found_gives_no_section() {
    let r = rig();
    let unrelated = Retrieval::new(r.store.clone(), Some(scripted()), 1500).with_pipeline(fake());
    assert_eq!(unrelated.build("completely unrelated question").await, None);
    // Keywords found, but the judge calls the prompt not relevant.
    let none = asker(|_, _| no());
    assert_eq!(Retrieval::new(r.store.clone(), Some(none), 1500).with_pipeline(fake()).build(PROMPT).await, None);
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
    let got = Retrieval::new(r.store.clone(), Some(a), 1500).with_pipeline(fake()).build(&long).await.unwrap();
    assert!(got.contains("Go files use tabs"), "the packet text comes back whole");
    let widest = *widest.lock().unwrap();
    assert!(widest > 0 && widest <= 800, "{widest}");
}

#[tokio::test]
async fn it_is_the_memories_section_of_the_dynamic_block() {
    let r = rig();
    let part = Retrieval::new(r.store.clone(), Some(scripted()), 1500).with_pipeline(fake());
    assert_eq!(part.section(), DynamicSection::Memories);
    assert_eq!(part.render(&info(PROMPT)).await.as_deref(), Some(PACKET_TEXT));
    assert_eq!(part.render(&info("nothing here")).await, None);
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
