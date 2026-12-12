//! A checkpoint leaves the highest pending turn for a later trigger, also when no turn end was seen (47-28).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use support::*;
use teff_core::config::CompileConfig;
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::hooks::{Hook, HookEvent};
use teff_core::memory::{MemoryStore, ModelsCell, TurnCompiler};
use teff_core::protocol::SessionId;
use teff_provider::{ChatRequest, Part};

const ROW: &str = r#"{"rows": [{"type": "fact", "content": "Login lookups are cached per session", "why": null, "supersedes": null}]}"#;

struct Rig {
    tmp: tempfile::TempDir,
    db: Arc<teff_store::Db>,
    facts: Arc<Facts>,
    sid: SessionId,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    Rig { tmp, facts: Arc::new(Facts::new(db.clone())), db, sid: SessionId::from("s1") }
}

impl Rig {
    /// `n` turns of session s1, each with its messages and a decision `d<turn>`.
    fn turns(&self, n: u32) {
        for t in 1..=n {
            let prompt = format!("prompt number {t}");
            turn(&self.db, "s1", t, &prompt, "done");
            decision(&self.db, &format!("d{t}"), "s1", t, &prompt, &[], i64::from(t));
        }
    }

    fn tool(&self, turn: u32, name: &str) {
        let mut fact = Fact::new(FactKind::Tool);
        fact.tool = Some(name.into());
        fact.paths = vec!["src/login.rs".into()];
        self.facts.record(&self.sid, turn, fact);
    }

    /// A compiler with only the checkpoint trigger on; no turn end is ever sent to it.
    async fn compiler_at_checkpoint(&self, models: StaticModels) -> TurnCompiler {
        let triggers = CompileConfig { idle_minutes: 0, every_turns: 0, session_end: false, before_compaction: false, at_checkpoint: true };
        let c = TurnCompiler::new(self.db.clone(), self.facts.clone(), Arc::new(ModelsCell::fixed(Arc::new(models))), None)
            .with_triggers(triggers)
            .with_root(self.tmp.path().to_path_buf());
        let root = self.tmp.path().display().to_string();
        c.run(&HookEvent::SessionStart { session: self.sid.clone(), project: "proj".into(), root, resumed: false }).await;
        c
    }

    async fn checkpoint(&self, c: &TurnCompiler) {
        c.run(&HookEvent::Checkpoint { session: self.sid.clone(), milestone: 1, commit: None }).await;
        tokio::time::timeout(Duration::from_secs(10), c.idle()).await.expect("the compiler settles");
    }

    fn mark(&self) -> Option<String> {
        MemoryStore::new(self.db.clone()).last_run().unwrap().through_decision
    }
}

fn user_text(request: &ChatRequest) -> String {
    request.messages[0]
        .parts
        .iter()
        .find_map(|p| match p {
            Part::Text(t) => Some(t.clone()),
            _ => None,
        })
        .expect("the request has a text part")
}

#[tokio::test]
async fn a_checkpoint_with_no_turn_end_leaves_the_highest_turn() {
    let r = rig();
    r.turns(2);
    r.tool(1, "read");
    r.tool(2, "shell");
    let (script, models) = models(&[ROW]);
    let c = r.compiler_at_checkpoint(models).await;
    r.checkpoint(&c).await;
    let requests = script.requests();
    assert_eq!(requests.len(), 1, "the checkpoint made one scribe call");
    let text = user_text(&requests[0]);
    assert!(text.contains("prompt number 1") && text.contains("1 read src/login.rs"), "turn 1 is in the span: {text}");
    assert!(!text.contains("prompt number 2") && !text.contains("2 shell"), "the highest turn is not: {text}");
    assert_eq!(r.mark().as_deref(), Some("d1"), "the mark is turn 1's decision");
}

#[tokio::test]
async fn a_checkpoint_in_the_first_turn_writes_nothing() {
    let r = rig();
    r.turns(1);
    r.tool(1, "read");
    let (script, models) = models(&[ROW]);
    let c = r.compiler_at_checkpoint(models).await;
    r.checkpoint(&c).await;
    assert_eq!(script.requests().len(), 0, "no prompt is kept, so no model call");
    assert_eq!(r.mark(), None, "the mark stays unset");
}
