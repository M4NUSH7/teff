//! The deviation gate over a real store, mailbox and leases (phase 15 unit 02, acceptance 3-8, 10, 12, 13, 14).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use teff_core::config::AgentsCfg;
use teff_core::contract::{Contract, ContractBook, DeviationGate, Outcome};
use teff_core::mailbox::{Mailbox, Message};
use teff_core::protocol::{AgentId, CallId, DecidedBy, Decision, MessageKind, MessageStatus, Role, SessionId};
use teff_core::session::prepare_in;
use teff_core::subagents::{Leases, SpawnRequest, SubRole};
use teff_core::tool::{Action, ActionKind, ToolCx, WriteSet};
use teff_gate::ask::{Asker, Use};
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Tier};
use teff_gate::protocol::{Answer, Decoded};
use teff_store::Db;
use tokio::sync::watch;

fn answer(verdict: Option<bool>, checkpoint: &str) -> Answer {
    match verdict {
        Some(yes) => Answer {
            probabilities: vec![if yes { 0.95 } else { 0.05 }],
            decoded: Decoded::Noul(yes),
            checkpoint: checkpoint.into(),
            cached: false,
        },
        None => Answer { probabilities: vec![0.5], decoded: Decoded::Unknown, checkpoint: checkpoint.into(), cached: false },
    }
}

/// What the judge saw: how many times it was asked and the card texts.
#[derive(Default)]
struct Seen {
    calls: AtomicUsize,
    cards: Mutex<Vec<String>>,
}

impl Seen {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn note(&self, card: &str) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.cards.lock().unwrap().push(card.to_string());
    }
}

// A remote-shaped tier that answers every question with `verdict` under the model name `remote-model`.
struct Remote {
    verdict: Option<bool>,
    seen: Arc<Seen>,
}

impl Judge for Remote {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        true
    }
    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: 6000 }
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        reqs.iter()
            .map(|r| {
                assert_eq!(r.use_, Use::Deviation);
                self.seen.note(&r.card.text);
                Ok(JudgeReply {
                    answers: r.questions.iter().map(|_| answer(self.verdict, "remote-model")).collect(),
                    usage: None,
                    provider: "prov".into(),
                    model: "remote-model".into(),
                    latency_ms: 1,
                })
            })
            .collect()
    }
    fn describe(&self) -> Option<(String, String)> {
        Some(("prov".into(), "remote-model".into()))
    }
}

#[derive(Clone, Copy)]
enum Tiers {
    /// A remote tier answering yes, no or unknown.
    Remote(Option<bool>),
    /// Only the local tier, answering yes, no or unknown.
    Scripted(Option<bool>),
    /// A local tier whose thread panics.
    Panics,
    /// No tier at all.
    Absent,
}

fn asker(tiers: Tiers, seen: &Arc<Seen>) -> Asker {
    let count = || -> teff_gate::card::Counter { Arc::new(|s: &str| s.split_whitespace().count()) };
    match tiers {
        Tiers::Remote(verdict) => {
            let asker = Asker::new(count(), None);
            asker.set_remote(Arc::new(Remote { verdict, seen: seen.clone() }));
            asker
        }
        Tiers::Scripted(verdict) => {
            let seen = seen.clone();
            Asker::scripted(Arc::new(move |_, card, qs| {
                seen.note(&card.text);
                qs.iter().map(|_| answer(verdict, "fixture")).collect()
            }))
        }
        Tiers::Panics => Asker::scripted(Arc::new(|_, _, _| -> Vec<Answer> { panic!("the judge thread panics") })),
        Tiers::Absent => Asker::new(count(), None),
    }
}

struct Opts {
    tiers: Tiers,
    auto_allow: &'static str,
    max_deviations: u32,
    timeout_s: u32,
    interactive: bool,
    message_cap: u32,
}

impl Opts {
    fn new(tiers: Tiers) -> Self {
        Opts { tiers, auto_allow: "remote", max_deviations: 6, timeout_s: 120, interactive: true, message_cap: 12 }
    }
}

struct Kit {
    _dir: tempfile::TempDir,
    root: PathBuf,
    folder: PathBuf,
    db: Arc<Db>,
    settings: Arc<teff_core::config::Settings>,
    mailbox: Mailbox,
    book: Arc<ContractBook>,
    leases: Arc<Leases>,
    gate: Arc<DeviationGate>,
    cancel: watch::Sender<bool>,
    seen: Arc<Seen>,
}

fn s1() -> SessionId {
    SessionId("s1".into())
}

fn kit(o: Opts) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let home = teff_core::testing::test_home(&project);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[plan]\nenforce=false\n").unwrap();
    let prepared = prepare_in(teff_store::TeffHome::at(&home), &project).unwrap();
    let cfg = AgentsCfg {
        message_timeout_s: o.timeout_s,
        max_messages_per_agent: o.message_cap,
        max_deviations_per_agent: o.max_deviations,
        deviation_auto_allow: o.auto_allow.into(),
        ..AgentsCfg::default()
    };
    let mut settings = prepared.settings.clone();
    settings.workflow.agents = cfg.clone();
    let settings = Arc::new(settings);
    let (root, folder) = (prepared.project.root.clone(), dir.path().join("folder"));
    drop(prepared);

    let db = Arc::new(Db::open(&dir.path().join("mail").join("teff.db")).unwrap());
    db.write(|tx| {
        for (id, parent, role) in [("s1", None, "orchestrator"), ("c1", Some("s1"), "worker"), ("c2", Some("s1"), "worker")] {
            tx.execute(
                "INSERT INTO sessions (id, parent_id, role, mode, output_style, created_at, updated_at) VALUES (?1, ?2, ?3, 'manual', 'efficient', 1, 1)",
                (id, parent, role),
            )?;
        }
        Ok(())
    })
    .unwrap();
    let mailbox = Mailbox::new(db.clone(), cfg);
    mailbox.set_interactive(o.interactive);
    let book = Arc::new(ContractBook::new(db.clone()));
    let leases = Arc::new(Leases::new());
    let seen = Arc::new(Seen::default());
    let gate = Arc::new(DeviationGate::new(
        Arc::new(asker(o.tiers, &seen)),
        mailbox.clone(),
        book.clone(),
        settings.clone(),
        leases.clone(),
    ));
    let (cancel, _) = watch::channel(false);
    Kit { _dir: dir, root, folder, db, settings, mailbox, book, leases, gate, cancel, seen }
}

impl Kit {
    /// Registers a worker with `write_set` and `tools`, holds its lease, and returns it with its call context.
    fn worker(&self, id: &str, write_set: &[&str], tools: &[&str]) -> (AgentId, ToolCx) {
        let agent = AgentId(id.into());
        let req = SpawnRequest {
            role: SubRole::Worker,
            task: Some("t1".into()),
            goal: "Rename the helper in src".into(),
            context: Vec::new(),
            write_set: write_set.iter().map(|s| s.to_string()).collect(),
            checks: vec!["cargo test -p core".into()],
            commands: Vec::new(),
            agent: None,
        };
        let tools: Vec<String> = tools.iter().map(|s| s.to_string()).collect();
        self.book.register(Contract::from_request(&agent, &s1(), &req, &tools));
        assert!(self.leases.try_acquire(&agent, &WriteSet { entries: req.write_set.clone() }));
        let cx = self.cx(Some(&agent), Some(write_set));
        (agent, cx)
    }

    fn cx(&self, agent: Option<&AgentId>, write_set: Option<&[&str]>) -> ToolCx {
        ToolCx {
            session: SessionId("c1".into()),
            turn: 1,
            call: CallId("call-1".into()),
            role: Role::Worker,
            agent: agent.cloned(),
            root: self.root.clone(),
            folder: self.folder.clone(),
            db: self.db.clone(),
            settings: self.settings.clone(),
            index: None,
            write_set: write_set.map(|s| Arc::new(WriteSet { entries: s.iter().map(|e| e.to_string()).collect() })),
            cancel: self.cancel.subscribe(),
            harness: teff_core::config::HarnessCell::default(),
            access: None,
            jobs: None,
        }
    }

    /// The text the write guard refuses with.
    fn refusal(&self, rel: &str) -> String {
        format!("outside write_set: {}", self.root.join(rel).display())
    }

    async fn write(&self, cx: &ToolCx, rel: &str) -> Option<Outcome> {
        self.gate.on_write_refused(cx, "write", &json!({ "path": rel }), &self.refusal(rel), None).await
    }

    /// Every message of the session, oldest first.
    fn rows(&self) -> Vec<Message> {
        let mut rows = self.mailbox.recent(&s1(), 100);
        rows.reverse();
        rows
    }

    fn grants(&self, agent: &AgentId) -> Vec<String> {
        self.book.get(agent).unwrap().grants
    }

    /// Nobody holds `rel` (the lease table has no entry that allows it).
    fn unleased(&self, rel: &str) -> bool {
        use teff_core::gate::LeaseCheck;
        self.leases.holds(None, rel)
    }
}

fn shell(command: &str) -> Action {
    let mut action = Action::new(ActionKind::Shell, format!("shell: {command}"));
    action.command = Some(command.to_string());
    action
}

async fn open_row(mail: &Mailbox) -> Message {
    for _ in 0..500 {
        if let Some(m) = mail.open(&s1()).into_iter().next() {
            return m;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no message was opened");
}

async fn joined<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), task).await.expect("the call did not end").unwrap()
}

/// Starts a write deviation on its own task so a test can answer the message it opens.
fn spawn_write(k: &Kit, cx: ToolCx, rel: &'static str) -> tokio::task::JoinHandle<Option<Outcome>> {
    let (gate, refusal) = (k.gate.clone(), k.refusal(rel));
    tokio::spawn(async move { gate.on_write_refused(&cx, "write", &json!({ "path": rel }), &refusal, None).await })
}

#[tokio::test]
async fn write_judge_yes_from_the_remote_tier_allows_grants_and_logs() {
    let k = kit(Opts::new(Tiers::Remote(Some(true))));
    let (agent, mut cx) = k.worker("worker-1", &["src/"], &["write", "shell"]);
    assert!(!k.root.join("docs/a.md").exists());

    let out = k.write(&cx, "docs/a.md").await;
    assert_eq!(out, Some(Outcome::Allow { by: DecidedBy::Judge }));
    assert_eq!(k.grants(&agent), ["docs/a.md"]);
    use teff_core::gate::LeaseCheck;
    assert!(k.leases.holds(Some(&agent), "docs/a.md"), "the lease was extended");
    assert_eq!(k.seen.calls(), 1);
    let card = k.seen.cards.lock().unwrap()[0].clone();
    assert!(card.contains("task: Rename the helper in src"), "{card}");
    assert!(card.contains("write_set: src/"), "{card}");
    assert!(card.contains("acceptance: cargo test -p core"), "{card}");
    assert!(card.contains("action: write docs/a.md"), "{card}");
    assert!(card.contains("reason: none"), "{card}");

    let rows = k.rows();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!((row.kind, row.status, row.decision, row.decided_by), (MessageKind::Deviation, MessageStatus::Answered, Some(Decision::Approve), Some(DecidedBy::Judge)));
    assert!(!row.blocking && !row.default_applied);
    assert_eq!((row.from.clone(), row.session.clone()), (agent.clone(), s1()));

    // The widened context passes the guard's own write-set test for exactly that file.
    k.gate.widen(&mut cx);
    let set = cx.write_set.clone().unwrap();
    assert!(set.allows("docs/a.md") && set.allows("src/x.rs") && !set.allows("docs/b.md"));

    // The grant is remembered: asking again neither calls the judge nor writes a row.
    let again = k.write(&cx, "docs/a.md").await;
    assert_eq!(again, Some(Outcome::Allow { by: DecidedBy::Default }));
    assert_eq!((k.seen.calls(), k.rows().len()), (1, 1));
}

#[tokio::test]
async fn a_yes_from_the_scripted_tier_escalates_under_remote_and_allows_under_any() {
    let k = kit(Opts::new(Tiers::Scripted(Some(true))));
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let task = spawn_write(&k, cx, "docs/a.md");
    let row = open_row(&k.mailbox).await;
    assert!(row.blocking && row.kind == MessageKind::Deviation);
    let detail: serde_json::Value = serde_json::from_str(row.detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["judge"], json!("yes-not-remote"));
    assert_eq!(detail["paths"], json!(["docs/a.md"]));
    assert!(row.subject.starts_with("wants to write docs/a.md"), "{}", row.subject);
    assert!(k.grants(&agent).is_empty(), "nothing is granted before the answer");
    k.mailbox.answer(row.id, Decision::Approve, "", DecidedBy::Orchestrator).unwrap();
    assert_eq!(joined(task).await, Some(Outcome::Allow { by: DecidedBy::Orchestrator }));
    assert_eq!(k.grants(&agent), ["docs/a.md"]);

    let mut o = Opts::new(Tiers::Scripted(Some(true)));
    o.auto_allow = "any";
    let k = kit(o);
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    assert_eq!(k.write(&cx, "docs/a.md").await, Some(Outcome::Allow { by: DecidedBy::Judge }));
    assert_eq!(k.grants(&agent), ["docs/a.md"]);
    let rows = k.rows();
    assert_eq!((rows.len(), rows[0].decided_by, rows[0].blocking), (1, Some(DecidedBy::Judge), false));

    let mut o = Opts::new(Tiers::Remote(Some(true)));
    o.auto_allow = "never";
    let k = kit(o);
    let (_agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let task = spawn_write(&k, cx, "docs/a.md");
    let row = open_row(&k.mailbox).await;
    assert!(row.blocking, "no yes counts under never");
    k.mailbox.answer(row.id, Decision::Deny, "", DecidedBy::User).unwrap();
    assert!(matches!(joined(task).await, Some(Outcome::Refuse { .. })));
}

#[tokio::test]
async fn write_judge_no_refuses_with_the_reason_and_mentions_appeal_only_with_a_message_tool() {
    let k = kit(Opts::new(Tiers::Remote(Some(false))));
    let (plain, cx_plain) = k.worker("worker-1", &["src/"], &["write"]);
    let (talker, cx_talker) = k.worker("worker-2", &["lib/"], &["write", "message"]);

    let Some(Outcome::Refuse { reason }) = k.write(&cx_plain, "docs/a.md").await else { panic!("not refused") };
    assert!(reason.contains("outside the intent of the task"), "{reason}");
    assert!(!reason.contains("appeal"), "{reason}");
    let Some(Outcome::Refuse { reason }) = k.write(&cx_talker, "docs/b.md").await else { panic!("not refused") };
    assert!(reason.contains("outside the intent of the task") && reason.contains("kind = deviation"), "{reason}");

    assert!(k.grants(&plain).is_empty() && k.grants(&talker).is_empty());
    assert!(!k.root.join("docs/a.md").exists() && !k.root.join("docs/b.md").exists());
    assert!(k.unleased("docs/a.md") && k.unleased("docs/b.md"), "a refused write gives its lease back");
    use teff_core::gate::LeaseCheck;
    assert!(k.leases.holds(Some(&plain), "src/x.rs"), "the original lease stays");
    let rows = k.rows();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.decision == Some(Decision::Deny) && r.decided_by == Some(DecidedBy::Judge) && !r.blocking));
}

#[tokio::test]
async fn write_judge_unknown_opens_a_blocking_row_and_the_answer_decides() {
    for (decision, text) in [(Decision::Approve, ""), (Decision::Adjust, "use docs/b.md instead"), (Decision::Deny, "not now")] {
        let k = kit(Opts::new(Tiers::Remote(None)));
        let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
        let task = spawn_write(&k, cx, "docs/a.md");
        let row = open_row(&k.mailbox).await;
        assert!(row.blocking && row.due_ms.is_some());
        let detail: serde_json::Value = serde_json::from_str(row.detail.as_deref().unwrap()).unwrap();
        assert_eq!(detail["judge"], json!("unknown"));
        k.mailbox.answer(row.id, decision, text, DecidedBy::Orchestrator).unwrap();
        let out = joined(task).await.unwrap();
        match decision {
            Decision::Approve => {
                assert_eq!(out, Outcome::Allow { by: DecidedBy::Orchestrator });
                assert_eq!(k.grants(&agent), ["docs/a.md"]);
            }
            Decision::Adjust => {
                assert_eq!(out, Outcome::Refuse { reason: "orchestrator: use docs/b.md instead".into() });
                assert!(k.grants(&agent).is_empty() && k.unleased("docs/a.md"));
            }
            _ => {
                let Outcome::Refuse { reason } = out else { panic!("not refused") };
                assert!(reason.contains("denied") && reason.contains("not now"), "{reason}");
                assert!(k.grants(&agent).is_empty() && k.unleased("docs/a.md"));
            }
        }
        assert_eq!(k.rows().len(), 1, "the escalated row is the log");
    }
}

#[tokio::test]
async fn no_answer_in_time_refuses_and_records_the_default() {
    let mut o = Opts::new(Tiers::Remote(None));
    o.timeout_s = 1;
    let k = kit(o);
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let out = tokio::time::timeout(Duration::from_secs(10), k.write(&cx, "docs/a.md")).await.expect("the wait ended");
    assert_eq!(out, Some(Outcome::Refuse { reason: "no decision in time; next: do the part your write set allows and say what you could not do".into() }));
    let rows = k.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].status, rows[0].default_applied, rows[0].decided_by), (MessageStatus::Expired, true, Some(DecidedBy::Default)));
    assert!(k.grants(&agent).is_empty() && k.unleased("docs/a.md"));
}

#[tokio::test]
async fn a_lease_held_by_another_agent_refuses_before_any_judge_call_or_message() {
    let k = kit(Opts::new(Tiers::Remote(Some(true))));
    let (_holder, _) = k.worker("worker-2", &["docs/"], &["write"]);
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let out = k.write(&cx, "docs/a.md").await;
    assert_eq!(out, Some(Outcome::Refuse { reason: "leased by worker-2; next: wait for worker-2 to finish or write another file".into() }));
    assert_eq!((k.seen.calls(), k.rows().len()), (0, 0));
    assert!(k.grants(&agent).is_empty());
    use teff_core::gate::LeaseCheck;
    assert!(!k.leases.holds(Some(&agent), "docs/a.md"), "the other agent's lease was not taken");
}

#[tokio::test]
async fn the_deviation_after_the_budget_is_refused_with_no_judge_call() {
    let mut o = Opts::new(Tiers::Remote(Some(true)));
    o.max_deviations = 2;
    let k = kit(o);
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    for rel in ["docs/a.md", "docs/b.md"] {
        assert_eq!(k.write(&cx, rel).await, Some(Outcome::Allow { by: DecidedBy::Judge }), "{rel}");
    }
    assert_eq!((k.seen.calls(), k.rows().len()), (2, 2));
    let out = k.write(&cx, "docs/c.md").await;
    assert_eq!(out, Some(Outcome::Refuse { reason: "deviation budget used (2); next: finish what your write set allows and say what you could not do".into() }));
    assert_eq!((k.seen.calls(), k.rows().len()), (2, 2));
    assert_eq!(k.grants(&agent), ["docs/a.md", "docs/b.md"]);
    assert!(k.unleased("docs/c.md"));
}

#[tokio::test]
async fn a_repeated_deviation_is_refused_without_the_judge() {
    let k = kit(Opts::new(Tiers::Remote(Some(false))));
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let Some(Outcome::Refuse { reason: first }) = k.write(&cx, "docs/a.md").await else { panic!("not refused") };
    let Some(Outcome::Refuse { reason }) = k.write(&cx, "docs/a.md").await else { panic!("not refused") };
    assert!(reason.starts_with("already refused: "), "{reason}");
    assert_eq!(
        reason,
        format!("already refused: {first}; do not ask again: finish what your write set allows and say in your summary what you could not do")
    );
    assert_eq!((k.seen.calls(), k.rows().len()), (1, 1));
    assert_eq!(k.book.bump_deviations(&agent), 2, "only the first ask used the budget");
}

#[tokio::test]
async fn a_different_target_still_asks_the_judge() {
    let k = kit(Opts::new(Tiers::Remote(Some(false))));
    let (_agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    for rel in ["docs/a.md", "docs/b.md"] {
        let Some(Outcome::Refuse { reason }) = k.write(&cx, rel).await else { panic!("not refused: {rel}") };
        assert!(!reason.starts_with("already refused: "), "{reason}");
    }
    assert_eq!(k.seen.calls(), 2);
}

#[tokio::test]
async fn a_budget_refusal_is_not_remembered() {
    let mut o = Opts::new(Tiers::Remote(Some(true)));
    o.max_deviations = 0;
    let k = kit(o);
    let (_agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    for _ in 0..2 {
        let Some(Outcome::Refuse { reason }) = k.write(&cx, "docs/a.md").await else { panic!("not refused") };
        assert!(reason.contains("deviation budget used") && !reason.starts_with("already refused: "), "{reason}");
    }
    assert_eq!(k.seen.calls(), 0);
}

#[tokio::test]
async fn an_adjust_answer_is_not_remembered() {
    let k = kit(Opts::new(Tiers::Remote(None)));
    let (_agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    for _ in 0..2 {
        let task = spawn_write(&k, cx.clone(), "docs/a.md");
        let row = open_row(&k.mailbox).await;
        k.mailbox.answer(row.id, Decision::Adjust, "only add the import line", DecidedBy::Orchestrator).unwrap();
        assert_eq!(joined(task).await, Some(Outcome::Refuse { reason: "orchestrator: only add the import line".into() }));
    }
    assert_eq!(k.rows().len(), 2, "the retry reached the orchestrator again");
}

#[tokio::test]
async fn no_decision_in_time_is_not_remembered() {
    let mut o = Opts::new(Tiers::Remote(None));
    o.timeout_s = 1;
    let k = kit(o);
    let (_agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let out = tokio::time::timeout(Duration::from_secs(10), k.write(&cx, "docs/a.md")).await.expect("the wait ended");
    assert_eq!(out, Some(Outcome::Refuse { reason: "no decision in time; next: do the part your write set allows and say what you could not do".into() }));
    let task = spawn_write(&k, cx.clone(), "docs/a.md");
    let row = open_row(&k.mailbox).await;
    k.mailbox.answer(row.id, Decision::Approve, "", DecidedBy::Orchestrator).unwrap();
    assert_eq!(joined(task).await, Some(Outcome::Allow { by: DecidedBy::Orchestrator }));
    assert_eq!(k.rows().len(), 2, "the retry reached the orchestrator again");
}

#[tokio::test]
async fn an_orchestrator_deny_is_remembered() {
    let k = kit(Opts::new(Tiers::Remote(None)));
    let (_agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let task = spawn_write(&k, cx.clone(), "docs/a.md");
    let row = open_row(&k.mailbox).await;
    k.mailbox.answer(row.id, Decision::Deny, "", DecidedBy::Orchestrator).unwrap();
    assert!(matches!(joined(task).await, Some(Outcome::Refuse { .. })));
    let out = tokio::time::timeout(Duration::from_secs(10), k.write(&cx, "docs/a.md")).await.expect("no second ask");
    let Some(Outcome::Refuse { reason }) = out else { panic!("not refused") };
    assert!(reason.starts_with("already refused: denied by the"), "{reason}");
    assert_eq!(k.rows().len(), 1);
}

#[tokio::test]
async fn a_repeat_reply_has_no_appeal_hint() {
    let k = kit(Opts::new(Tiers::Remote(Some(false))));
    let (_agent, cx) = k.worker("worker-1", &["src/"], &["write", "message"]);
    let Some(Outcome::Refuse { reason: first }) = k.write(&cx, "docs/a.md").await else { panic!("not refused") };
    assert!(first.contains("to appeal"), "{first}");
    let Some(Outcome::Refuse { reason }) = k.write(&cx, "docs/a.md").await else { panic!("not refused") };
    assert_eq!(
        reason,
        "already refused: the judge found this outside the intent of the task; do not ask again: finish what your write set allows and say in your summary what you could not do"
    );
}

#[tokio::test]
async fn a_lease_refusal_is_not_remembered() {
    let k = kit(Opts::new(Tiers::Remote(Some(false))));
    let (holder, _) = k.worker("worker-2", &["docs/"], &["write"]);
    let (_agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    assert_eq!(k.write(&cx, "docs/a.md").await, Some(Outcome::Refuse { reason: "leased by worker-2; next: wait for worker-2 to finish or write another file".into() }));
    k.leases.release(&holder);
    let Some(Outcome::Refuse { reason }) = k.write(&cx, "docs/a.md").await else { panic!("not refused") };
    assert!(reason.contains("outside the intent of the task") && !reason.starts_with("already refused: "), "{reason}");
    assert_eq!(k.seen.calls(), 1, "the retry reached the judge");
}

#[tokio::test]
async fn shell_and_tool_deviations_use_the_judge_and_in_contract_calls_do_not() {
    let k = kit(Opts::new(Tiers::Remote(Some(false))));
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write", "shell"]);

    for command in ["cargo test -p core --lib", "ls -la", "git status", "cat src/a.rs | head -n 3"] {
        let out = k.gate.on_call(&cx, "shell", &[shell(command)], None).await;
        assert_eq!(out, Some(Outcome::Allow { by: DecidedBy::Default }), "{command}");
    }
    let read_only = Action::new(ActionKind::Read, "read src/a.rs");
    assert_eq!(k.gate.on_call(&cx, "write", &[read_only], None).await, Some(Outcome::Allow { by: DecidedBy::Default }));
    assert_eq!((k.seen.calls(), k.rows().len()), (0, 0), "in-contract calls ask nobody");

    let out = k.gate.on_call(&cx, "shell", &[shell("ls"), shell("rm -rf docs")], None).await;
    let Some(Outcome::Refuse { reason }) = out else { panic!("not refused: {out:?}") };
    assert!(reason.contains("outside the intent of the task"), "{reason}");
    assert_eq!(k.seen.calls(), 1);
    assert!(k.seen.cards.lock().unwrap()[0].contains("action: run rm -rf docs"));
    let out = k.gate.on_call(&cx, "webfetch", &[Action::new(ActionKind::Other, "fetch")], None).await;
    assert!(matches!(out, Some(Outcome::Refuse { .. })), "{out:?}");
    assert!(k.seen.cards.lock().unwrap()[1].contains("action: use tool webfetch"));
    let rows = k.rows();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.decision == Some(Decision::Deny) && r.decided_by == Some(DecidedBy::Judge)));
    assert!(rows[0].subject.starts_with("wants to run rm -rf docs") && rows[1].subject.starts_with("wants to use webfetch"));
    assert!(k.grants(&agent).is_empty());

    // A yes allows the command once and grants nothing.
    let k = kit(Opts::new(Tiers::Remote(Some(true))));
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write", "shell"]);
    let out = k.gate.on_call(&cx, "shell", &[shell("rm -rf docs")], None).await;
    assert_eq!(out, Some(Outcome::Allow { by: DecidedBy::Judge }));
    assert!(k.grants(&agent).is_empty());
    assert_eq!(k.rows().len(), 1);
}

#[tokio::test]
async fn a_rewritten_declared_command_stays_in_contract() {
    let k = kit(Opts::new(Tiers::Remote(Some(false))));
    let (_agent, cx) = k.worker("worker-1", &["src/"], &["write", "shell"]);
    let mut rewritten = shell("rtk cargo test -p core");
    rewritten.source_command = Some("cargo test -p core".into());
    assert_eq!(k.gate.on_call(&cx, "shell", &[rewritten], None).await, Some(Outcome::Allow { by: DecidedBy::Default }));
    assert_eq!((k.seen.calls(), k.rows().len()), (0, 0), "the original command is in contract and asks nobody");

    // The rewrite alone does not count: the model's command decides.
    let mut other = shell("rtk cargo test -p core");
    other.source_command = Some("cargo publish".into());
    let out = k.gate.on_call(&cx, "shell", &[other], None).await;
    assert!(matches!(out, Some(Outcome::Refuse { .. })), "{out:?}");
    assert_eq!(k.rows().len(), 1);
}

#[tokio::test]
async fn an_agent_without_a_contract_and_the_orchestrator_are_not_checked() {
    let k = kit(Opts::new(Tiers::Remote(Some(false))));
    let (_agent, _) = k.worker("worker-1", &["src/"], &["write"]);
    let orchestrator = k.cx(None, None);
    let stranger = k.cx(Some(&AgentId("worker-7".into())), Some(&["src/"]));
    for cx in [&orchestrator, &stranger] {
        assert_eq!(k.write(cx, "docs/a.md").await, None);
        assert_eq!(k.gate.on_call(cx, "shell", &[shell("rm -rf docs")], None).await, None);
    }
    assert_eq!((k.seen.calls(), k.rows().len()), (0, 0));
}

#[tokio::test]
async fn a_failing_mailbox_refuses_and_never_allows() {
    // The judge says yes but the log row cannot be written.
    let mut o = Opts::new(Tiers::Remote(Some(true)));
    o.message_cap = 0;
    let k = kit(o);
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let Some(Outcome::Refuse { reason }) = k.write(&cx, "docs/a.md").await else { panic!("allowed") };
    assert!(reason.starts_with("deviation log:"), "{reason}");
    assert!(k.grants(&agent).is_empty() && k.unleased("docs/a.md"));

    // The judge is unsure and the question cannot be posted.
    let mut o = Opts::new(Tiers::Remote(None));
    o.message_cap = 0;
    let k = kit(o);
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let Some(Outcome::Refuse { reason }) = k.write(&cx, "docs/a.md").await else { panic!("allowed") };
    assert!(reason.starts_with("mailbox:"), "{reason}");
    assert!(k.grants(&agent).is_empty() && k.unleased("docs/a.md"));

    // The store itself is gone.
    let k = kit(Opts::new(Tiers::Remote(None)));
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    k.db.write(|tx| {
        tx.execute("DROP TABLE agent_messages", [])?;
        Ok(())
    })
    .unwrap();
    let Some(Outcome::Refuse { reason }) = k.write(&cx, "docs/a.md").await else { panic!("allowed") };
    assert!(reason.starts_with("mailbox:"), "{reason}");
    assert!(k.grants(&agent).is_empty());
}

#[tokio::test]
async fn a_judge_that_panics_escalates_and_a_missing_judge_escalates() {
    for tiers in [Tiers::Panics, Tiers::Absent] {
        let k = kit(Opts::new(tiers));
        let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
        let task = spawn_write(&k, cx, "docs/a.md");
        let row = open_row(&k.mailbox).await;
        assert!(row.blocking);
        k.mailbox.answer(row.id, Decision::Deny, "", DecidedBy::User).unwrap();
        assert!(matches!(joined(task).await, Some(Outcome::Refuse { .. })));
        assert!(k.grants(&agent).is_empty());
    }
}

#[tokio::test]
async fn cancel_while_waiting_refuses_and_releases_the_waiter() {
    let k = kit(Opts::new(Tiers::Remote(None)));
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let task = spawn_write(&k, cx, "docs/a.md");
    let row = open_row(&k.mailbox).await;
    k.cancel.send(true).unwrap();
    assert_eq!(joined(task).await, Some(Outcome::Refuse { reason: "cancelled; next: retry the call when you are ready".into() }));
    assert_eq!(k.mailbox.get(row.id).unwrap().status, MessageStatus::Cancelled);
    assert!(k.mailbox.open(&s1()).is_empty());
    assert!(k.grants(&agent).is_empty() && k.unleased("docs/a.md"));
}

#[tokio::test]
async fn two_agents_deviating_on_one_path_at_once_get_one_lease() {
    let k = kit(Opts::new(Tiers::Remote(Some(true))));
    let (a, cx_a) = k.worker("worker-1", &["src/"], &["write"]);
    let (b, cx_b) = k.worker("worker-2", &["lib/"], &["write"]);
    let (one, two) = tokio::join!(k.write(&cx_a, "docs/a.md"), k.write(&cx_b, "docs/a.md"));
    let outcomes = [one.unwrap(), two.unwrap()];
    let allowed: Vec<_> = outcomes.iter().filter(|o| matches!(o, Outcome::Allow { .. })).collect();
    let refused: Vec<_> = outcomes.iter().filter_map(|o| if let Outcome::Refuse { reason } = o { Some(reason.clone()) } else { None }).collect();
    assert_eq!((allowed.len(), refused.len()), (1, 1), "{outcomes:?}");
    assert!(refused[0].starts_with("leased by worker-1; next: ") || refused[0].starts_with("leased by worker-2; next: "), "{refused:?}");
    let winner = if k.grants(&a).is_empty() { &b } else { &a };
    assert_eq!(k.grants(winner), ["docs/a.md"]);
    assert_eq!(refused[0], format!("leased by {0}; next: wait for {0} to finish or write another file", winner.0));
    assert_eq!(k.seen.calls(), 1, "the loser never reached the judge");
}

#[tokio::test]
async fn headless_with_no_responder_defaults_to_deny_at_once() {
    let mut o = Opts::new(Tiers::Remote(None));
    o.interactive = false;
    let k = kit(o);
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write"]);
    let started = std::time::Instant::now();
    let out = tokio::time::timeout(Duration::from_secs(5), k.write(&cx, "docs/a.md")).await.expect("no wait for a responder");
    assert_eq!(out, Some(Outcome::Refuse { reason: "no decision in time; next: do the part your write set allows and say what you could not do".into() }));
    assert!(started.elapsed() < Duration::from_secs(5));
    let rows = k.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].status, rows[0].default_applied, rows[0].decided_by), (MessageStatus::Expired, true, Some(DecidedBy::Default)));
    assert!(k.grants(&agent).is_empty() && k.unleased("docs/a.md"));
}

#[tokio::test]
async fn an_appeal_posts_directly_and_an_approval_grants_the_files() {
    let k = kit(Opts::new(Tiers::Remote(Some(false))));
    let (agent, cx) = k.worker("worker-1", &["src/"], &["write", "message"]);
    let (gate, cx2) = (k.gate.clone(), cx.clone());
    let task = tokio::spawn(async move {
        gate.appeal(&cx2, "need the docs file", "the task also edits it", &["docs/a.md".to_string(), "docs/a.md".to_string()]).await
    });
    let row = open_row(&k.mailbox).await;
    assert_eq!((row.kind, row.blocking, row.subject.as_str()), (MessageKind::Deviation, true, "need the docs file"));
    assert_eq!(k.seen.calls(), 0, "an appeal skips the judge");
    k.mailbox.answer(row.id, Decision::Approve, "", DecidedBy::Orchestrator).unwrap();
    assert_eq!(joined(task).await, Outcome::Allow { by: DecidedBy::Orchestrator });
    assert_eq!(k.grants(&agent), ["docs/a.md"]);

    // A folder, a path outside the project and a leased file are refused before any message.
    let before = k.rows().len();
    for path in ["docs/", "../elsewhere.txt"] {
        let out = k.gate.appeal(&cx, "s", "b", &[path.to_string()]).await;
        assert!(matches!(out, Outcome::Refuse { .. }), "{path}: {out:?}");
    }
    let (_other, _) = k.worker("worker-2", &["lib/"], &["write"]);
    let out = k.gate.appeal(&cx, "s", "b", &["lib/x.rs".to_string()]).await;
    assert_eq!(out, Outcome::Refuse { reason: "leased by worker-2; next: wait for worker-2 to finish or write another file".into() });
    assert_eq!(k.rows().len(), before);
    let orchestrator = k.cx(None, None);
    assert!(matches!(k.gate.appeal(&orchestrator, "s", "b", &[]).await, Outcome::Refuse { .. }));
}
