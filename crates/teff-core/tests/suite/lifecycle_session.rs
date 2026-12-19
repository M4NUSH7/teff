use futures_util::future::BoxFuture;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use teff_core::engine::{DirectPipeline, EngineBuilder, EngineError, Pipeline, Shared, Turn};
use teff_core::facts::{Facts, TurnSummary};
use teff_core::hooks::{Hook, HookEvent, HookKind, HookReply};
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{ApprovalDecision, Event, FrontEnd, Op, Role};
use teff_core::session::{Approvals, SessionHandle, SessionOptions, open, prepare_in};
use teff_core::testing::{
    EchoTools, ScriptedProvider, StaticModels, Step, check_pairing, text_reply, tool_reply,
};
use teff_provider::fallback::ModelKey;
use teff_provider::{ProviderError, StreamEvent, Usage};
use teff_store::TeffHome;

struct SummarySource(Arc<Facts>);
impl Hook for SummarySource {
    fn name(&self) -> &str {
        "scripted-summaries"
    }
    fn wants(&self, kind: HookKind, _: Option<&str>) -> bool {
        kind == HookKind::PreCompact
    }
    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if let HookEvent::PreCompact { session, .. } = ev {
                for turn in 1..=30 {
                    self.0
                        .put_summary(&TurnSummary {
                            session: session.clone(),
                            turn,
                            status: "SUCCESS".into(),
                            summary: format!("finished turn {turn}"),
                            sot_tags: vec![],
                            model: None,
                        })
                        .unwrap();
                }
            }
            HookReply::default()
        })
    }
}

struct Capture(Arc<Mutex<Option<Arc<Shared>>>>);
impl Pipeline for Capture {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        *self.0.lock().unwrap() = Some(t.shared().clone());
        DirectPipeline.turn(t, prompt)
    }
}

fn launch(
    provider: ScriptedProvider,
    budget: f64,
    approvals: Approvals,
    extra: impl FnOnce(&mut EngineBuilder) + Send + 'static,
) -> (tempfile::TempDir, FrontEnd, SessionHandle) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let mut p = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    p.settings.workflow.budget.session_usd = budget;
    let (front, handle) = open(
        p,
        SessionOptions {
            approvals,
            builder: Some(Box::new(move |b| {
                b.models(Arc::new(StaticModels::new(Arc::new(provider))));
                b.tools(Arc::new(EchoTools));
                extra(b);
            })),
            ..Default::default()
        },
    )
    .unwrap();
    (temp, front, handle)
}

async fn next(front: &mut FrontEnd) -> Event {
    tokio::time::timeout(Duration::from_secs(10), front.events.recv())
        .await
        .unwrap()
        .unwrap()
}

async fn prompt(front: &mut FrontEnd, text: &str) {
    front
        .ops
        .send(Op::UserPrompt {
            text: text.into(),
            images: vec![],
        })
        .await
        .unwrap();
}

async fn shutdown(front: FrontEnd, handle: SessionHandle) {
    front.ops.send(Op::Shutdown).await.unwrap();
    drop(front);
    tokio::time::timeout(Duration::from_secs(10), handle.wait())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn thirty_turns_compact_once_and_keep_stable_requests() {
    let mut script = Vec::new();
    for turn in 1..=30 {
        script.push(tool_reply(
            "",
            &[(
                &format!("call{turn}"),
                "echo",
                json!({"text":format!("turn {turn}")}),
            )],
        ));
        let mut reply = text_reply("complete");
        if turn == 20 {
            reply[1] = StreamEvent::Usage(Usage {
                input: 65_000,
                ..Default::default()
            });
        }
        script.push(reply);
    }
    let provider = ScriptedProvider::new(script);
    let (_temp, mut front, handle) = launch(provider.clone(), 0.0, Approvals::DenyAll, |b| {
        b.hook(Arc::new(SummarySource(b.facts().unwrap().clone())));
    });
    let mut compactions = 0;
    for turn in 1..=30 {
        prompt(&mut front, &format!("question {turn}")).await;
        let mut ended = false;
        loop {
            match next(&mut front).await {
                Event::Error { message } => panic!("{message}"),
                Event::Status { verb, .. } if verb == "compacted" => {
                    compactions += 1;
                    if ended {
                        break;
                    }
                }
                Event::TurnEnded { .. } => {
                    ended = true;
                    if turn != 20 {
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    assert_eq!(compactions, 1);
    let requests = provider.requests();
    assert_eq!(requests.len(), 60);
    for r in &requests {
        check_pairing(&r.messages).unwrap();
        assert_eq!(r.system, requests[0].system);
        assert_eq!(r.tools, requests[0].tools);
    }
    let stable = &requests[40].messages[..9];
    for r in &requests[41..] {
        assert_eq!(&r.messages[..stable.len()], stable);
    }
    assert!(
        matches!(&requests[40].messages[0].parts[0], teff_provider::Part::Text(t) if t.contains("finished turn 18") && !t.contains("finished turn 19"))
    );
    shutdown(front, handle).await;
}

#[tokio::test]
async fn budget_extension_denial_and_interrupt() {
    for response in [
        Some(ApprovalDecision::AllowOnce),
        Some(ApprovalDecision::Deny),
        None,
    ] {
        let mut reply = text_reply("paid");
        reply[1] = StreamEvent::Usage(Usage {
            cost_usd: Some(1.0),
            ..Default::default()
        });
        let provider = ScriptedProvider::new(vec![reply, text_reply("continued")]);
        let shared = Arc::new(Mutex::new(None));
        let capture = shared.clone();
        let (_temp, mut front, handle) =
            launch(provider.clone(), 1.0, Approvals::Interactive, move |b| {
                b.pipeline(Arc::new(Capture(capture)));
            });
        prompt(&mut front, "first").await;
        loop {
            if matches!(next(&mut front).await, Event::TurnEnded { .. }) {
                break;
            }
        }
        prompt(&mut front, "second").await;
        let mut paused = false;
        let mut resumed = false;
        let mut error = false;
        loop {
            match next(&mut front).await {
                Event::Paused { until: None, .. } => paused = true,
                Event::ApprovalRequested {
                    request,
                    action,
                    reason,
                    ..
                } => {
                    assert_eq!(action, "continue for another $1.00");
                    assert_eq!(reason, "budget reached");
                    if let Some(decision) = &response {
                        front
                            .ops
                            .send(Op::Approval {
                                request,
                                decision: *decision,
                            })
                            .await
                            .unwrap();
                    } else {
                        front.ops.send(Op::Interrupt).await.unwrap();
                    }
                }
                Event::Resumed => resumed = true,
                Event::Error { message } => {
                    assert!(message.contains("budget reached"));
                    error = true;
                }
                Event::TurnEnded { .. } => break,
                _ => {}
            }
        }
        assert!(paused);
        let allow = response == Some(ApprovalDecision::AllowOnce);
        assert_eq!(resumed, allow);
        assert_eq!(error, !allow);
        assert_eq!(provider.requests().len(), if allow { 2 } else { 1 });
        let shared = shared.lock().unwrap().clone().unwrap();
        shared.db.flush().unwrap();
        let ledger = shared
            .db
            .read(|c| {
                Ok(
                    c.prepare("SELECT kind,amount_usd FROM budget_ledger ORDER BY rowid")?
                        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?,
                )
            })
            .unwrap();
        let kinds: Vec<_> = ledger.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(
            kinds,
            if allow {
                vec!["limit", "pause", "extend", "resume"]
            } else {
                vec!["limit", "pause"]
            }
        );
        if allow {
            assert_eq!(ledger[2].1, 2.0);
        }
        shutdown(front, handle).await;
    }
}

struct QuotaModels {
    base: StaticModels,
    failed: Mutex<Vec<String>>,
    reset: SystemTime,
}
impl Models for QuotaModels {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        let failed = self.failed.lock().unwrap();
        if failed.len() == 2 && SystemTime::now() < self.reset {
            return Err(PickError::Exhausted { until: self.reset });
        }
        let mut picked = self.base.pick(role)?;
        picked.key.model = if failed.is_empty() || SystemTime::now() >= self.reset {
            "first"
        } else {
            "second"
        }
        .into();
        Ok(picked)
    }
    fn report(&self, key: &ModelKey, _: &ProviderError) {
        self.failed.lock().unwrap().push(key.model.clone());
    }
    fn price(&self, _: &ModelKey, _: &Usage) -> Option<f64> {
        None
    }
}

#[tokio::test]
async fn every_model_quota_pauses_until_reset_and_retries() {
    let reset = SystemTime::now() + Duration::from_secs(8);
    let provider = ScriptedProvider::steps(vec![
        Step::Fail(ProviderError::QuotaExhausted { reset: Some(reset) }),
        Step::Fail(ProviderError::QuotaExhausted { reset: Some(reset) }),
        Step::Respond(text_reply("after reset")),
    ]);
    let models = Arc::new(QuotaModels {
        base: StaticModels::new(Arc::new(provider.clone())),
        failed: Mutex::new(vec![]),
        reset,
    });
    let capture = models.clone();
    let (_temp, mut front, handle) = launch(provider.clone(), 0.0, Approvals::DenyAll, move |b| {
        b.models(capture);
    });
    let started = Instant::now();
    prompt(&mut front, "retry after quota").await;
    let mut paused = false;
    let mut resumed = false;
    let mut completed = false;
    loop {
        match next(&mut front).await {
            Event::Paused {
                until: Some(until), ..
            } => {
                let parsed = chrono::DateTime::parse_from_rfc3339(&until).unwrap_or_else(|e| panic!("{until}: {e}"));
                let wanted = i64::try_from(reset.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs()).unwrap();
                assert!((parsed.timestamp() - wanted).abs() <= 1, "{until}");
                paused = true;
            }
            Event::Resumed => {
                assert!(paused);
                resumed = true;
            }
            Event::Text { text, .. } if text.contains("after reset") => completed = true,
            Event::Error { message } => panic!("{message}"),
            Event::TurnEnded { .. } => break,
            _ => {}
        }
    }
    assert!(paused && resumed && completed);
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(*models.failed.lock().unwrap(), ["first", "second"]);
    assert_eq!(provider.requests().len(), 3);
    shutdown(front, handle).await;
}

/// Answers for every role but the utility one, so the handoff keeps its own hint.
struct NoUtility(StaticModels);
impl Models for NoUtility {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        if role == Role::Utility {
            return Err(PickError::NoModel { role, hint: "set the utility role".into() });
        }
        self.0.pick(role)
    }
    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.0.report(key, err);
    }
    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.0.price(key, usage)
    }
}

#[tokio::test]
async fn handoff_command_prints_the_library_file() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    let folder = prepared.folder.clone();
    let models = NoUtility(StaticModels::new(Arc::new(ScriptedProvider::new(vec![text_reply("Tokens are in.")]))));
    let (mut front, handle) = open(
        prepared,
        SessionOptions {
            approvals: Approvals::DenyAll,
            builder: Some(Box::new(move |b: &mut EngineBuilder| {
                b.models(Arc::new(models));
            })),
            ..Default::default()
        },
    )
    .unwrap();
    // one answered message first: a session with none has nothing to hand over
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: "add tokens".into() }).await.unwrap();
    while !matches!(next(&mut front).await, Event::TurnEnded { .. }) {}
    front
        .ops
        .send(Op::SlashCommand {
            name: "handoff".into(),
            args: String::new(),
        })
        .await
        .unwrap();
    loop {
        match next(&mut front).await {
            Event::Error { message } => panic!("{message}"),
            Event::Text { text, .. } if text.starts_with("The notes for the next session are written") => {
                let files: Vec<_> = std::fs::read_dir(folder.join("handoffs")).unwrap().map(|f| f.unwrap().path()).collect();
                assert_eq!(files.len(), 1, "{files:?}");
                let file = &files[0];
                let name = file.file_name().unwrap().to_string_lossy().into_owned();
                assert!(text.contains(&name), "the result names the file {name}: {text}");
                assert!(
                    std::fs::read_to_string(file)
                        .unwrap()
                        .contains("set the utility role to generate this")
                );
                break;
            }
            _ => {}
        }
    }
    shutdown(front, handle).await;
}
