//! Parallel `decide` calls label their own rows, and a shared short agent id is refused as ambiguous.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::FutureExt;
use serde_json::{Value, json};
use teff_core::decide_tool::{Decide, DecideTools};
use teff_core::gate::DecisionSink;
use teff_core::judge_privacy::RegexRedactor;
use teff_core::links::{self, Link, Origin, Relation};
use teff_core::memory::ledger::Writer;
use teff_core::memory::tools::MemoryTools;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust};
use teff_core::protocol::ToolStatus;
use teff_core::tool::{Tool, ToolProvider};
use teff_gate::ask::Asker;
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Tier};
use teff_gate::protocol::{Answer, Decoded};
use teff_store::rows;
use tools_common::{Env, run, session_agent, tool};

/// A remote source that answers yes and counts the requests it has answered.
struct Wire {
    answered: AtomicUsize,
}

impl Judge for Wire {
    fn tier(&self) -> Tier {
        Tier::Remote
    }

    fn leaves_machine(&self) -> bool {
        true
    }

    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: 800 }
    }

    fn describe(&self) -> Option<(String, String)> {
        Some(("jev".into(), "fixture-model".into()))
    }

    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        reqs.iter()
            .map(|r| {
                let answers = r
                    .questions
                    .iter()
                    .map(|_| Answer {
                        probabilities: vec![0.97],
                        decoded: Decoded::Noul(true),
                        checkpoint: "fixture-model".into(),
                        cached: false,
                    })
                    .collect();
                self.answered.fetch_add(1, Ordering::SeqCst);
                Ok(JudgeReply { answers, usage: None, provider: "jev".into(), model: "fixture-model".into(), latency_ms: 1 })
            })
            .collect()
    }
}

fn remember(env: &Env, id: &str, content: &str) {
    let store = MemoryStore::new(env.db.clone()).with_root(env.root.clone());
    let mut n = NewMemory::new(content, MemoryType::Fact).by(Writer::User);
    n.trust = Trust::User;
    n.id = Some(id.to_string());
    store.insert(&n).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_calls_label_their_own_rows() {
    let env = Env::new();
    remember(&env, "mem-001", "Amounts are in rupees.");
    remember(&env, "mem-002", "Totals are rounded half up.");
    let sink = Arc::new(DecisionSink::new(env.db.clone()));
    sink.session(&env.cx("d").session.0);
    let asker = Asker::new(Arc::new(|t: &str| t.len().div_ceil(4)), Some(sink));
    let wire = Arc::new(Wire { answered: AtomicUsize::new(0) });
    asker.set_remote(wire.clone());
    asker.set_redactor(Arc::new(RegexRedactor::new(&[], &env.root, Vec::new()).unwrap()));
    let decide = Decide { asker: Arc::new(asker), db: env.db.clone(), root: env.root.clone(), settings: env.settings.clone() };
    let decide: Arc<dyn Tool> = tool(&DecideTools::new(decide).tools(&session_agent()), "decide");
    let cx = env.cx("d");
    // One card holds a key, so the stored card is the redacted one.
    let call = |claim: &str, record: &str| {
        run(&decide, json!({"template": "DecideCheck", "vars": {"claim": claim, "records": [record]}}), &cx)
    };
    let mut both = Box::pin(futures_util::future::join(
        call("ALPHA sk-0123456789abcdef0123456789abcdef", "mem:mem-001"),
        call("BETA", "mem:mem-002"),
    ));
    // Start both calls, then let every answer row that can be written land before either call resumes.
    assert!((&mut both).now_or_never().is_none());
    std::thread::sleep(Duration::from_millis(500));
    let (first, second) = both.await;
    assert!(first.content.starts_with("decided: ") && second.content.starts_with("decided: "), "{first:?} {second:?}");
    assert_eq!(wire.answered.load(Ordering::SeqCst), 2);

    env.db.flush().unwrap();
    let labelled: Vec<(String, Option<String>)> = env
        .db
        .read(|c| {
            let mut q = c.prepare("SELECT card, records FROM judge_answers ORDER BY rowid")?;
            let found = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<Vec<_>, _>>()?;
            Ok(found)
        })
        .unwrap();
    assert_eq!(labelled.len(), 2, "{labelled:?}");
    for (claim, record) in [("ALPHA", "mem:mem-001"), ("BETA", "mem:mem-002")] {
        let row = labelled.iter().find(|r| r.0.contains(claim)).unwrap_or_else(|| panic!("no {claim}: {labelled:?}"));
        assert!(row.1.as_deref().is_some_and(|records| records.contains(record)), "{claim}: {labelled:?}");
    }
}

const FIRST: &str = "0199aaaa1000700080000000000000a1";
const SECOND: &str = "0199aaaa2000700080000000000000b2";

/// One finished `worker` helper of `parent`, with the id its spawn recorded.
fn helper(env: &Env, n: u32, session: &str, recorded: &str) {
    let parent = env.cx("m").session.0.clone();
    let row = rows::Session {
        id: session.to_string(),
        parent_id: Some(parent.clone()),
        role: "worker".into(),
        agent_name: None,
        provider: None,
        model: None,
        title: None,
        mode: "manual".into(),
        output_style: "concise".into(),
        created_at: 0,
        updated_at: 0,
        ended_at: None,
        handoff_from: None,
        handoff_doc: None,
    };
    let (session, from) = (session.to_string(), format!("agent:worker:{recorded}"));
    env.db
        .write(move |tx| {
            rows::insert_session(tx, &row)?;
            tx.execute(
                "INSERT INTO subagent_runs (agent_id, session_id, parent_session, turn, role, brief, brief_tokens, ret) VALUES (?1, ?2, ?3, 1, 'worker', ?4, 1, ?5)",
                (format!("worker-{n}"), session, parent.clone(), format!("brief {n}"), format!("answer {n}")),
            )?;
            let spawn = Link {
                from,
                rel: Relation::SpawnedBy,
                to: format!("turn:{parent}:1"),
                origin: Origin::Recorded,
                evidence: Vec::new(),
                at: i64::from(n),
            };
            links::add(tx, &spawn)?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_short_agent_id_is_ambiguous() {
    let env = Env::new();
    helper(&env, 1, FIRST, &FIRST[..8]);
    helper(&env, 2, SECOND, &SECOND[..9]);
    let memory = MemoryTools::new(env.db.clone(), env.root.clone(), env.settings.clone()).tools(&session_agent()).remove(0);
    let cx = env.cx("m");
    let open = async |id: String| {
        let input: Value = json!({"op": "open", "id": id});
        run(&memory, input, &cx).await
    };

    let shared = format!("agent:worker:{}", &FIRST[..8]);
    let refused = open(shared.clone()).await;
    assert_ne!(refused.status, ToolStatus::Ok, "{}", refused.content);
    assert_eq!(refused.content, format!("{shared} names 2 helpers; give more of the id"));

    for (typed, shown, answer) in [
        (format!("agent:worker:{}", &FIRST[..9]), &FIRST[..8], "answer 1"),
        (format!("agent:worker:{}", &SECOND[..9]), &SECOND[..9], "answer 2"),
        ("worker-1".to_string(), &FIRST[..8], "answer 1"),
        ("worker-2".to_string(), &SECOND[..9], "answer 2"),
    ] {
        let card = open(typed.clone()).await;
        assert!(card.content.starts_with(&format!("agent:worker:{shown} | agent |")), "{typed}: {}", card.content);
        assert!(card.content.ends_with(answer) && card.content.contains("spawned-by:"), "{typed}: {}", card.content);
    }
    // The recorded id still reaches its own links from outside.
    let found = links::of(&env.db, &shared).unwrap();
    assert!(found.iter().any(|l| l.rel == Relation::SpawnedBy && l.from == shared), "{found:?}");
}
