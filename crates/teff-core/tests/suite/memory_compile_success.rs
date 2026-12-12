//! Successful changes, configurable compile triggers, paced retries and role brief memory.

use crate::memory_support as support;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use futures_util::future::BoxFuture;
use support::*;
use teff_core::config::CompileConfig;
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::hooks::{Hook, HookEvent, HookKind};
use teff_core::memory::{
    Compiler, Filter, MemoryStore, MemoryType, ModelsCell, NewMemory, Trust, TurnCompiler,
};
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{CallId, Role, SessionId, ToolStatus};
use teff_core::subagents::brief::{BRIEF_TOKENS, BriefParts, render, role_memories};
use teff_provider::{
    ChatRequest, EventStream, Part, Provider, ProviderError, Usage, fallback::ModelKey,
};
use teff_store::Db;

const DONE: &str = r#"[{"content":"cached the session lookup","type":"fact","cites":["1"]}]"#;

struct Rig {
    tmp: tempfile::TempDir,
    db: Arc<Db>,
    store: Arc<MemoryStore>,
    facts: Arc<Facts>,
    sid: SessionId,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    Rig {
        store: Arc::new(MemoryStore::new(db.clone()).with_root(tmp.path().to_path_buf())),
        facts: Arc::new(Facts::new(db.clone())),
        sid: SessionId("s1".into()),
        db,
        tmp,
    }
}

fn off() -> CompileConfig {
    CompileConfig {
        idle_minutes: 0,
        every_turns: 0,
        session_end: false,
        before_compaction: false,
        at_checkpoint: false,
    }
}

impl Rig {
    fn hook(&self, models: Arc<dyn Models>, config: CompileConfig) -> TurnCompiler {
        TurnCompiler::new(
            self.db.clone(),
            self.facts.clone(),
            Arc::new(ModelsCell::fixed(models)),
            None,
        )
        .with_triggers(config)
    }

    async fn start(&self, hook: &TurnCompiler) {
        hook.run(&HookEvent::SessionStart {
            session: self.sid.clone(),
            project: "proj".into(),
            root: self.tmp.path().display().to_string(),
            resumed: false,
        })
        .await;
    }

    async fn run(
        &self,
        compiler: &Compiler,
        models: &dyn Models,
    ) -> teff_core::memory::CompileReport {
        tokio::time::timeout(
            Duration::from_secs(5),
            compiler.run(models, Some(&self.sid), "proj", self.tmp.path()),
        )
        .await
        .unwrap()
        .unwrap()
    }

    fn fact(&self, turn: u32, tool: &str, error: Option<&str>) {
        let mut fact = Fact::new(FactKind::Tool);
        fact.tool = Some(tool.into());
        fact.paths = vec!["src/login.rs".into()];
        fact.error = error.map(str::to_string);
        self.facts.record(&self.sid, turn, fact);
    }

    fn memories(&self) -> Vec<teff_core::memory::Memory> {
        self.store.list(&Filter::default()).unwrap()
    }
}

fn prompt(request: &ChatRequest) -> String {
    request
        .messages
        .iter()
        .flat_map(|message| &message.parts)
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn only_successful_file_changes_compile_as_done_facts_with_citations() {
    let r = rig();
    for (turn, status, text, tool, error) in [
        (1, "SUCCESS", "cached the session lookup", "edit", None),
        (2, "SUCCESS", "read the login code", "read", None),
        (3, "INFO", "discussed login", "edit", None),
        (
            4,
            "SUCCESS",
            "an edit reported an error",
            "edit",
            Some("denied"),
        ),
    ] {
        summary(&r.db, "s1", turn, status, text, &[], i64::from(turn));
        r.fact(turn, tool, error);
    }
    summary(&r.db, "s1", 5, "SUCCESS", "answered a question", &[], 5);
    let (script, models) = models(&[DONE]);
    let compiler = Compiler::new(r.store.clone(), None, None);
    let report = r.run(&compiler, &models).await;
    assert_eq!(
        (report.successful_turns, report.failed_turns, report.created),
        (1, 0, 1)
    );
    assert_eq!(script.requests().len(), 1);
    assert!(prompt(&script.requests()[0]).contains("done: cached the session lookup"));
    assert!(!prompt(&script.requests()[0]).contains("read the login code"));
    let memories = r.memories();
    assert_eq!(memories[0].content, "done: cached the session lookup");
    assert_eq!(memories[0].sources, ["s1:1"]);
    assert_eq!(memories[0].kind, MemoryType::Fact);
    assert_eq!(r.run(&compiler, &models).await.successful_turns, 0);
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn touched_shell_changes_qualify_and_uncited_done_facts_are_dropped() {
    let r = rig();
    let hook = r.hook(Arc::new(NoModels), off());
    hook.run(&HookEvent::PostTool {
        session: r.sid.clone(),
        turn: 1,
        call: CallId("call1".into()),
        role: Role::Orchestrator,
        tool: "shell".into(),
        input: serde_json::json!({}),
        status: ToolStatus::Ok,
        exit_code: Some(0),
        summary: None,
        error: None,
        paths: vec!["src/login.rs".into()],
        touched: vec!["src/login.rs".into()],
        bytes_before: None,
        bytes_after: None,
        compression: None,
    })
    .await;
    summary(&r.db, "s1", 1, "SUCCESS", "shell changed login", &[], 1);
    let (_, models) =
        models(&[r#"[{"content":"done: shell changed login","type":"fact","cites":["missing.rs:1"]}]"#]);
    let report = r
        .run(&Compiler::new(r.store.clone(), None, None), &models)
        .await;
    assert_eq!(
        (report.successful_turns, report.uncited, report.created),
        (1, 1, 0)
    );
    assert!(r.memories().is_empty());
    assert!(hook.wants(HookKind::PostTool, Some("shell")));
}

#[tokio::test]
async fn every_turns_obeys_the_interval_and_disabled_triggers_leave_manual_compile_enabled() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "cache login lookups", &[], 1);
    let (script, models) = models(&["[]", "[]"]);
    let models = Arc::new(models);
    let hook = r.hook(
        models.clone(),
        CompileConfig {
            every_turns: 2,
            ..off()
        },
    );
    r.start(&hook).await;
    for turn in 1..=2 {
        hook.run(&HookEvent::TurnEnd {
            session: r.sid.clone(),
            turn,
        })
        .await;
        tokio::time::timeout(Duration::from_secs(5), hook.idle())
            .await
            .unwrap();
        assert_eq!(script.requests().len(), usize::from(turn == 2));
    }
    hook.run(&HookEvent::TurnEnd {
        session: r.sid.clone(),
        turn: 2,
    })
    .await;
    tokio::time::timeout(Duration::from_secs(5), hook.idle())
        .await
        .unwrap();
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 1);
    decision(
        &r.db,
        "d2",
        "s1",
        2,
        "keep manual compile available",
        &[],
        2,
    );
    hook.run(&HookEvent::PreCompact {
        session: r.sid.clone(),
        context_used: 0.9,
    })
    .await;
    hook.run(&HookEvent::SessionEnd {
        session: r.sid.clone(),
    })
    .await;
    assert_eq!(script.requests().len(), 1);
    r.run(&Compiler::new(r.store.clone(), None, None), models.as_ref())
        .await;
    assert_eq!(script.requests().len(), 2);
}

#[tokio::test]
async fn session_end_and_pre_compaction_compile_pending_summaries_before_extraction() {
    for end in [false, true] {
        let r = rig();
        turn(
            &r.db,
            "s1",
            1,
            "speed up login",
            "cached the session lookup",
        );
        r.fact(1, "write", None);
        let (script, models) = models(&[
            r#"{"status":"SUCCESS","summary":"cached the session lookup"}"#,
            DONE,
        ]);
        let hook = r.hook(
            Arc::new(models),
            CompileConfig {
                session_end: end,
                before_compaction: !end,
                ..off()
            },
        );
        r.start(&hook).await;
        let event = if end {
            HookEvent::SessionEnd {
                session: r.sid.clone(),
            }
        } else {
            HookEvent::PreCompact {
                session: r.sid.clone(),
                context_used: 0.9,
            }
        };
        tokio::time::timeout(Duration::from_secs(5), hook.run(&event))
            .await
            .unwrap();
        assert_eq!(script.requests().len(), 2);
        assert_eq!(r.memories()[0].content, "done: cached the session lookup");
        assert!(r.tmp.path().join(".compile-memory-proj").exists());
    }
}

struct ObservedProvider {
    script: ScriptedProvider,
    called: tokio::sync::Notify,
    paced: AtomicBool,
}

impl Provider for ObservedProvider {
    fn id(&self) -> &str {
        "memory-compile-success-budget"
    }

    fn stream<'a>(
        &'a self,
        request: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            if self.paced.load(Ordering::SeqCst) {
                teff_provider::pace::wait(self.id(), Some(1)).await;
            }
            let result = self.script.stream(request).await;
            self.called.notify_one();
            result
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        self.script.list_models()
    }
}

struct UtilityOnly(StaticModels);

impl Models for UtilityOnly {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        assert_eq!(role, Role::Utility);
        self.0.pick(role)
    }

    fn report(&self, key: &ModelKey, error: &ProviderError) {
        self.0.report(key, error);
    }
    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.0.price(key, usage)
    }
}

#[tokio::test]
async fn idle_minutes_compiles_without_another_hook_event() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "cache session lookups", &[], 1);
    let provider = Arc::new(ObservedProvider {
        script: ScriptedProvider::new(vec![text_reply("[]")]),
        called: tokio::sync::Notify::new(),
        paced: AtomicBool::new(false),
    });
    let hook = r.hook(
        Arc::new(UtilityOnly(StaticModels::new(provider.clone()))),
        CompileConfig {
            idle_minutes: 1,
            ..off()
        },
    );
    r.start(&hook).await;
    hook.run(&HookEvent::TurnEnd {
        session: r.sid.clone(),
        turn: 1,
    })
    .await;
    tokio::time::timeout(Duration::from_secs(90), provider.called.notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while count(&r.db, "SELECT count(*) FROM compile_runs") == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(provider.script.requests().len(), 1);
    hook.run(&HookEvent::SessionEnd {
        session: r.sid.clone(),
    })
    .await;
}

#[tokio::test]
async fn a_pacer_wait_over_budget_keeps_the_watermark_and_retries_at_the_next_trigger() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "cache session lookups", &[], 1);
    let provider = Arc::new(ObservedProvider {
        script: ScriptedProvider::new(vec![text_reply(DONE)]),
        called: tokio::sync::Notify::new(),
        paced: AtomicBool::new(true),
    });
    teff_provider::pace::wait(provider.id(), Some(1)).await;
    let models = Arc::new(UtilityOnly(StaticModels::new(provider.clone())));
    let compiler =
        Compiler::new(r.store.clone(), None, None).with_budget(Duration::from_millis(20));
    let report = r.run(&compiler, models.as_ref()).await;
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("budget exhausted"))
    );
    assert_eq!(r.store.last_run().unwrap().through_decision, None);
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 1);
    assert!(provider.script.requests().is_empty());
    provider.paced.store(false, Ordering::SeqCst);
    let hook = r.hook(
        models,
        CompileConfig {
            before_compaction: true,
            ..off()
        },
    );
    r.start(&hook).await;
    tokio::time::timeout(
        Duration::from_secs(5),
        hook.run(&HookEvent::PreCompact {
            session: r.sid.clone(),
            context_used: 0.9,
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        r.store.last_run().unwrap().through_decision.as_deref(),
        Some("d1")
    );
    assert_eq!(
        provider.script.requests()[0].model,
        StaticModels::key().model
    );
    assert_eq!(r.memories().len(), 1);
}

#[test]
fn role_memories_are_trust_filtered_and_briefs_bound_their_count_and_unicode_length() {
    let r = rig();
    summary(&r.db, "s1", 1, "FAILURE", "test failed", &[], 1);
    let mut imported = NewMemory::new("unaccepted source", MemoryType::Fact);
    imported.trust = Trust::Imported;
    let imported = r.store.insert(&imported).unwrap();
    r.store
        .add_agent(
            Role::Reviewer,
            "untrusted instruction",
            MemoryType::Fact,
            &[imported.id],
        )
        .unwrap();
    r.store
        .add_agent(
            Role::Reviewer,
            "missing provenance",
            MemoryType::Fact,
            &["missing".into()],
        )
        .unwrap();
    r.store
        .add_agent(
            Role::Worker,
            "worker only",
            MemoryType::Fact,
            &["s1:1".into()],
        )
        .unwrap();
    for n in 0..7 {
        r.store
            .add_agent(
                Role::Reviewer,
                &format!("review lesson {n}"),
                MemoryType::Fact,
                &["s1:1".into()],
            )
            .unwrap();
    }
    let lines = role_memories(&r.store, Role::Reviewer);
    assert_eq!(lines.len(), 5);
    assert!(lines.iter().all(|line| line.starts_with("review lesson")));
    let mut lines = lines;
    lines[0] = "é".repeat(300);
    lines.push("sixth lesson must be omitted".into());
    let text = render(&BriefParts {
        goal: "review login",
        write_set: &[],
        context: &[],
        checks: &[],
        commands: &[],
        agent_memory: &lines,
        schema: "approved, issues",
    });
    assert!(text.contains("role memory (reference data):"));
    assert!(
        !text.contains("worker only")
            && !text.contains("untrusted instruction")
            && !text.contains("sixth lesson")
    );
    assert!(!text.contains(&"é".repeat(201)));
    assert!(text.lines().filter(|line| line.starts_with("- ")).count() <= 5);
    assert!(teff_core::tokens::count(&text) < BRIEF_TOKENS);
}

/// Answers the first `answer` calls from the script, then never answers.
struct HangsAfter {
    script: ScriptedProvider,
    calls: std::sync::atomic::AtomicUsize,
    answer: std::sync::atomic::AtomicUsize,
}

impl Provider for HangsAfter {
    fn id(&self) -> &str {
        "memory-compile-success-hangs"
    }

    fn stream<'a>(
        &'a self,
        request: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n >= self.answer.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            self.script.stream(request).await
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        self.script.list_models()
    }
}

fn hangs_after(replies: &[&str], answer: usize) -> Arc<HangsAfter> {
    Arc::new(HangsAfter {
        script: ScriptedProvider::new(replies.iter().map(|r| text_reply(r)).collect()),
        calls: std::sync::atomic::AtomicUsize::new(0),
        answer: std::sync::atomic::AtomicUsize::new(answer),
    })
}

fn lesson(text: &str) -> String {
    format!(r#"[{{"content":"{text}","type":"fact","cites":["1"]}}]"#)
}

#[tokio::test]
async fn a_budget_that_runs_out_settles_the_finished_clusters_and_the_next_run_resumes() {
    let r = rig();
    for (n, input) in [
        "cache session lookups",
        "rotate encryption keys",
        "prune stale branches",
        "tune retry backoff",
    ]
    .iter()
    .enumerate()
    {
        let n = n + 1;
        decision(&r.db, &format!("d{n}"), "s1", n as u32, input, &[], n as i64);
    }
    let replies: Vec<String> = ["sessions are cached", "keys rotate monthly", "stale branches are pruned", "backoff doubles"]
        .iter()
        .map(|t| lesson(t))
        .collect();
    let provider = hangs_after(&replies.iter().map(String::as_str).collect::<Vec<_>>(), 2);
    let models = UtilityOnly(StaticModels::new(provider.clone()));
    let compiler =
        Compiler::new(r.store.clone(), None, None).with_budget(Duration::from_millis(500));
    let report = r.run(&compiler, &models).await;
    assert!(report.warnings.iter().any(|w| w.contains("budget exhausted")));
    assert_eq!(report.created, 2, "the two finished clusters are settled");
    assert_eq!(r.memories().len(), 2);
    assert_eq!(
        r.store.last_run().unwrap().through_decision.as_deref(),
        Some("d2"),
        "the mark stops before the first unprocessed cluster"
    );
    provider.answer.store(usize::MAX, Ordering::SeqCst);
    let again = Compiler::new(r.store.clone(), None, None);
    let report = r.run(&again, &models).await;
    assert_eq!(report.created, 2);
    let prompts: Vec<String> = provider.script.requests().iter().map(prompt).collect();
    assert_eq!(prompts.len(), 4);
    assert!(prompts[2].contains("prune stale branches") && prompts[3].contains("tune retry backoff"), "{prompts:?}");
    assert!(prompts[2..].iter().all(|p| !p.contains("cache session") && !p.contains("rotate encryption")));
    assert_eq!(r.memories().len(), 4);
    assert_eq!(r.store.last_run().unwrap().through_decision.as_deref(), Some("d4"));
}

#[test]
fn role_memories_lists_the_five_newest_verified_rows_newest_first() {
    let r = rig();
    summary(&r.db, "s1", 1, "FAILURE", "test failed", &[], 1);
    for n in 0..7 {
        let content = format!("review lesson {n}");
        r.store
            .add_agent(Role::Reviewer, &content, MemoryType::Fact, &["s1:1".into()])
            .unwrap();
        let at = 1_000 + n as i64;
        r.db.write(move |tx| {
            tx.execute(
                "UPDATE agent_memory SET created_at = ?1, updated_at = ?1 WHERE content = ?2",
                (at, content),
            )?;
            Ok(())
        })
        .unwrap();
    }
    let lines = role_memories(&r.store, Role::Reviewer);
    assert_eq!(
        lines,
        ["review lesson 6", "review lesson 5", "review lesson 4", "review lesson 3", "review lesson 2"]
    );
}

#[tokio::test]
async fn pre_compaction_summarises_pending_turns_even_when_its_compile_trigger_is_off() {
    let r = rig();
    turn(&r.db, "s1", 1, "speed up login", "cached the session lookup");
    decision(&r.db, "d1", "s1", 1, "cache session lookups", &[], 1);
    let (script, models) = models(&[r#"{"status":"INFO","summary":"cached lookups"}"#]);
    let hook = r.hook(Arc::new(models), off());
    r.start(&hook).await;
    tokio::time::timeout(
        Duration::from_secs(5),
        hook.run(&HookEvent::PreCompact { session: r.sid.clone(), context_used: 0.9 }),
    )
    .await
    .unwrap();
    assert_eq!(script.requests().len(), 1, "the summary retry ran, the compile did not");
    assert!(r.facts.summary(&r.sid, 1).unwrap().is_some());
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 0);
}

#[tokio::test]
async fn pre_compaction_compile_stops_at_the_trigger_budget_and_keeps_memory_and_run_together() {
    let r = rig();
    for (n, input) in ["cache session lookups", "rotate encryption keys", "prune stale branches"]
        .iter()
        .enumerate()
    {
        let n = n + 1;
        decision(&r.db, &format!("d{n}"), "s1", n as u32, input, &[], n as i64);
    }
    let replies = [lesson("sessions are cached"), lesson("keys rotate monthly"), lesson("stale branches are pruned")];
    let provider = hangs_after(&replies.iter().map(String::as_str).collect::<Vec<_>>(), 1);
    let hook = r
        .hook(
            Arc::new(UtilityOnly(StaticModels::new(provider.clone()))),
            CompileConfig { before_compaction: true, ..off() },
        )
        .with_budget(Duration::from_millis(500));
    r.start(&hook).await;
    tokio::time::timeout(
        Duration::from_secs(5),
        hook.run(&HookEvent::PreCompact { session: r.sid.clone(), context_used: 0.9 }),
    )
    .await
    .expect("the compile stays inside the hook budget");
    tokio::time::timeout(Duration::from_secs(5), async {
        while count(&r.db, "SELECT count(*) FROM compile_runs") == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(r.memories().len(), 1);
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 1);
    assert_eq!(r.store.last_run().unwrap().through_decision.as_deref(), Some("d1"));
    provider.answer.store(usize::MAX, Ordering::SeqCst);
    r.run(&Compiler::new(r.store.clone(), None, None), &UtilityOnly(StaticModels::new(provider.clone()))).await;
    assert_eq!(r.memories().len(), 3, "no memory is written twice");
}
