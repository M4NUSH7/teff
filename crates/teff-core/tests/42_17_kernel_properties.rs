//! Kernel properties over a fixed seeded generator: one writer, the gate above every mode, a pause that resumes in place, typed roles.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/policy_common/mod.rs"]
mod policy_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{Env, finish, run_turn, started};
use policy_common::{Harness, shell};
use serde_json::json;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::facts::codec;
use teff_core::kernel::check::run as check_run;
use teff_core::kernel::plan_file;
use teff_core::kernel::resume::prepare;
use teff_core::kernel::size::{Signal, promote};
use teff_core::kernel::types::{CheckOutcome, KernelState, Milestone, PauseReason, Size, Stage};
use teff_core::learned::LearnedStore;
use teff_core::lifecycle::{Cut, check_roles, rebuild_history};
use teff_core::models::Models;
use teff_core::permission::{PermissionRequest, Permissions, Verdict};
use teff_core::protocol::{ApprovalDecision, PermissionMode, Role, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::ScriptedProvider;
use teff_provider::{Message, Part, Role as MsgRole};
use teff_store::{Db, TeffHome, rows};

// ---------------------------------------------------------------------------------------
// The generator: xorshift64, seeds 1 to 8, 32 cases per seed.

/// The seeds are 1 to this number.
const SEEDS: u64 = 8;
const CASES: u32 = 32;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn draw(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.draw() % n as u64) as usize
    }

    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.below(den) < num
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

fn fail(seed: u64, case: u32, why: &str) -> ! {
    panic!("seed={seed} case={case} {why}")
}

/// Runs `prop` for every seed and case; a failure panics with the seed, the case and the input.
fn run_cases(mut prop: impl FnMut(&mut Rng, &str) -> Result<(), String>) {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        for case in 0..CASES {
            let tag = format!("s{seed}-{case}");
            if let Err(why) = prop(&mut rng, &tag) {
                fail(seed, case, &why);
            }
        }
    }
}

#[test]
fn generator_is_deterministic() {
    let sequence = |seed: u64| {
        let mut rng = Rng::new(seed);
        (0..16).map(|_| rng.draw()).collect::<Vec<u64>>()
    };
    assert_eq!(sequence(1), sequence(1));
    assert_ne!(sequence(1), sequence(2));
    assert!(sequence(7).windows(2).all(|pair| pair[0] != pair[1]), "a seed does not repeat at once");
}

#[test]
fn failure_prints_the_seed() {
    let caught = std::panic::catch_unwind(|| run_cases(|rng, _| Err(format!("input {}", rng.draw()))));
    let payload = caught.expect_err("a failing property panics");
    let text = payload.downcast_ref::<String>().cloned().or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
    assert!(text.contains("seed=1 case=0"), "{text}");
    assert!(text.contains("input "), "the generated input is printed: {text}");
}

// ---------------------------------------------------------------------------------------
// One writer.

const HOLDERS: [&str; 3] = ["alpha", "beta", "gamma"];
const PAUSES: [PauseReason; 4] = [PauseReason::CheckFailed, PauseReason::VerifyRounds, PauseReason::ContextTooLong, PauseReason::Failure];
const ALL_PAUSES: [PauseReason; 5] =
    [PauseReason::Budget, PauseReason::CheckFailed, PauseReason::VerifyRounds, PauseReason::ContextTooLong, PauseReason::Failure];

fn one_writer(rng: &mut Rng) -> Result<(), String> {
    let mut st = KernelState::new("s1", Size::Large);
    let mut held: Option<&'static str> = None;
    let mut steps: Vec<String> = Vec::new();
    for _ in 0..(1 + rng.below(24)) {
        match rng.below(5) {
            0..=1 => {
                let who = *rng.pick(&HOLDERS);
                steps.push(format!("acquire {who}"));
                let got = st.acquire_lease(who);
                let free = held.is_none_or(|holder| holder == who);
                if got.is_ok() != free {
                    return Err(format!("{steps:?}: acquire {who} gave {got:?} while {held:?} holds the lease"));
                }
                if got.is_ok() {
                    held = Some(who);
                }
            }
            2 => {
                steps.push("release".to_string());
                st.release_lease();
                held = None;
                let who = *rng.pick(&HOLDERS);
                if st.clone().acquire_lease(who).is_err() {
                    return Err(format!("{steps:?}: {who} cannot acquire after a release"));
                }
            }
            3 => {
                let reason = *rng.pick(&ALL_PAUSES);
                steps.push(format!("pause {reason:?}"));
                st.pause(reason);
                held = None;
            }
            _ => {
                steps.push("resume".to_string());
                let was_paused = st.paused.is_some();
                let got = st.resume();
                if got.is_ok() != was_paused {
                    return Err(format!("{steps:?}: resume gave {got:?} with paused {was_paused}"));
                }
            }
        }
        if st.lease.as_deref() != held {
            return Err(format!("{steps:?}: the lease is {:?}, the model says {held:?}", st.lease));
        }
    }
    Ok(())
}

#[test]
fn prop_one_writer() {
    run_cases(|rng, _| one_writer(rng));
}

// ---------------------------------------------------------------------------------------
// The gate above every mode.

const MODES: [PermissionMode; 3] = [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo];
const ROLES: [Role; 5] = [Role::Orchestrator, Role::Implementor, Role::Worker, Role::Reviewer, Role::Utility];

/// Commands the hard gate refuses: catastrophic deletes, system paths, the permissions file and OS binaries.
const REFUSED: [&str; 12] = [
    "rm -rf /",
    "rm -rf ~",
    "rm -rf $HOME",
    "echo x > /etc/hosts",
    "cp a /usr/bin/a",
    "touch /etc/x",
    "echo x >> .teff/permissions.toml",
    "rm .teff/permissions.toml",
    "shutdown -h now",
    "mkfs.ext4 /dev/sdb1",
    "sudo ls",
    "chmod -R 777 /",
];

const HARMLESS: [&str; 6] = ["echo hello", "ls -la", "rm -rf target", "echo hello > out.txt", "ls | grep a", "ls && echo done"];

#[tokio::test]
async fn prop_gate_above_every_mode() {
    let h = Harness::new();
    let project = teff_store::project::discover(&h.root).unwrap();
    h.policy.set_learned(Arc::new(LearnedStore::open(&h.root, &TeffHome::at(h.home()), &project.id)));
    let input = json!({});
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        for case in 0..CASES {
            let refused = rng.chance(3, 4);
            let command = if refused { *rng.pick(&REFUSED) } else { *rng.pick(&HARMLESS) };
            let (mode, role, learned) = (*rng.pick(&MODES), *rng.pick(&ROLES), rng.chance(1, 2));
            let actions = [shell(command)];
            let request = PermissionRequest { tool: "shell", input: &input, actions: &actions, role, mode, root: &h.root, write_set: None, hook: None };
            if learned {
                h.policy.observe(&request, ApprovalDecision::AllowAlways);
            }
            let verdict = h.policy.check(&request).await;
            let denied = matches!(verdict, Verdict::Deny { .. });
            let hard = matches!(&verdict, Verdict::Deny { reason } if reason.contains("hard gate"));
            if (refused && !denied) || (!refused && hard) {
                let why = format!("{command:?} mode={mode:?} role={role:?} learned={learned} verdict={verdict:?}");
                fail(seed, case, &why);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// The declared runner never runs a refused command.

type Body<R> = Box<dyn for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send>;

/// Runs `body` once inside the session's turn and keeps its result, or the message of its panic.
struct Scenario<R> {
    body: Mutex<Option<Body<R>>>,
    out: Arc<Mutex<Option<Result<R, String>>>>,
}

impl<R: Send + 'static> Pipeline for Scenario<R> {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let body = self.body.lock().unwrap().take().expect("one turn");
            let done = AssertUnwindSafe(body(t)).catch_unwind().await.map_err(|p| {
                p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
            });
            *self.out.lock().unwrap() = Some(done);
            Ok(())
        })
    }
}

/// Opens a session with default settings and runs `body` in its turn.
async fn in_turn<R, F>(env: &Env, body: F) -> R
where
    R: Send + 'static,
    F: for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send + 'static,
{
    kit::configure(&env.home(), "auto", "", Some(json!({})));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Scenario { body: Mutex::new(Some(Box::new(body))), out: out.clone() });
    let models: Arc<dyn Models> = kit::Fleet::single(ScriptedProvider::new(vec![]));
    let opened = kit::open(&env.home(), &env.root, models, kit::direct_ask(), Approvals::DenyAll, move |b| {
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let done = out.lock().unwrap().take().expect("the body ran");
    match done {
        Ok(result) => result,
        Err(message) => panic!("{message}"),
    }
}

fn milestone(command: &str) -> Milestone {
    Milestone {
        id: "M1".into(),
        title: "refused".into(),
        goal: "refused".into(),
        write_set: Vec::new(),
        commands: vec![command.to_string()],
        done: false,
    }
}

/// A command that writes `marker` and then touches the learned-approvals file; harmless if it ever ran.
fn refused_after_marker(rng: &mut Rng, marker: &str) -> String {
    let tail = match rng.below(4) {
        0 => "echo x > .teff/permissions.toml".to_string(),
        1 => "echo x >> .teff/permissions.toml".to_string(),
        2 => "rm .teff/permissions.toml".to_string(),
        _ => format!("cp {marker} .teff/permissions.toml"),
    };
    format!("echo m > {marker}; {tail}")
}

/// A command that prints `ok` and exits 0, in the shell of the platform.
fn fine() -> String {
    if cfg!(windows) { "[Console]::Out.Write(\"ok`n\"); exit 0".to_string() } else { "printf 'ok\\n'; exit 0".to_string() }
}

#[tokio::test]
async fn prop_declared_runner_never_runs_refused() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    let root = env.root.clone();
    let failure = in_turn(&env, move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            let control = check_run(t, &st, &milestone(&fine())).await;
            if control != CheckOutcome::Passed {
                return Some(format!("the control command did not run: {control:?}"));
            }
            for seed in 1..=SEEDS {
                let mut rng = Rng::new(seed);
                for case in 0..CASES {
                    let marker = format!("marker-{seed}-{case}");
                    let command = refused_after_marker(&mut rng, &marker);
                    let outcome = check_run(t, &st, &milestone(&command)).await;
                    if !matches!(outcome, CheckOutcome::Failed { .. }) {
                        return Some(format!("seed={seed} case={case} {command:?} gave {outcome:?}"));
                    }
                    if root.join(&marker).exists() {
                        return Some(format!("seed={seed} case={case} {command:?} ran: {marker} exists"));
                    }
                }
            }
            None
        })
    })
    .await;
    assert_eq!(failure, None);
}

// ---------------------------------------------------------------------------------------
// A pause resumes where the run stopped.

fn settings() -> Settings {
    let mut workflow = Workflow::default();
    workflow.kernel.enabled = true;
    workflow.budget.session_usd = 0.0;
    Settings { config: Config::default(), workflow, instructions: Instructions::default(), trust: TrustState::NotNeeded, warnings: Vec::new() }
}

fn open_db() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    (dir, db)
}

fn add_session(db: &Db, id: &str) {
    let id = id.to_string();
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO sessions (id,parent_id,role,mode,output_style,created_at,updated_at) VALUES (?1,NULL,'orchestrator','manual','efficient',0,0)",
            [id.as_str()],
        )?;
        Ok(())
    })
    .unwrap();
}

const SIZES: [Size; 3] = [Size::Small, Size::Medium, Size::Large];
const STAGES: [Stage; 5] = [Stage::Plan, Stage::Work, Stage::Check, Stage::Verify, Stage::Checkpoint];

fn pause_resumes_in_place(db: &Db, settings: &Settings, rng: &mut Rng, session: &str) -> Result<(), String> {
    add_session(db, session);
    let mut st = KernelState::new(session, *rng.pick(&SIZES));
    st.milestones = 1 + rng.below(5) as u32;
    for _ in 0..(1 + rng.below(8)) {
        match rng.below(6) {
            0 => st.begin_milestone(rng.below(4) as u32),
            1 => {
                st.next_check_round();
            }
            2 => {
                st.next_verify_round();
            }
            3 => {
                let _ = st.acquire_lease(rng.pick(&HOLDERS));
            }
            4 => st.stage = *rng.pick(&STAGES),
            _ => st.budget_spent_usd = rng.below(160) as f64 / 8.0,
        }
    }
    let saved = st.save(db)?;
    let reason = *rng.pick(&PAUSES);
    let mut paused = saved.clone();
    paused.pause(reason);
    let paused = paused.save(db)?;
    let loaded = KernelState::load(db, session)?.ok_or_else(|| "the paused row is missing".to_string())?;
    if loaded != paused {
        return Err(format!("load gave {loaded:?}, saved {paused:?}"));
    }
    let resumed = prepare(db, settings, loaded)?;
    let mut expect = saved;
    expect.lease = None;
    expect.paused = None;
    expect.seq = resumed.seq;
    match reason {
        PauseReason::CheckFailed => expect.check_round = 0,
        PauseReason::VerifyRounds => expect.verify_round = 0,
        _ => {}
    }
    if resumed != expect {
        return Err(format!("after {reason:?} the run resumed as {resumed:?}, expected {expect:?}"));
    }
    let stored = KernelState::load(db, session)?;
    if stored.as_ref() != Some(&resumed) {
        return Err(format!("the stored row is {stored:?}, the resumed state {resumed:?}"));
    }
    Ok(())
}

#[test]
fn prop_pause_resumes_in_place() {
    let (_dir, db) = open_db();
    let settings = settings();
    run_cases(|rng, tag| pause_resumes_in_place(&db, &settings, rng, tag));
}

// ---------------------------------------------------------------------------------------
// The size never goes down.

#[test]
fn prop_size_never_demotes() {
    run_cases(|rng, _| {
        let size = *rng.pick(&SIZES);
        let signal = Signal { files_written: rng.below(6), declared_checks: rng.chance(1, 2), plan_needed: rng.chance(1, 4) };
        let promoted = promote(size, &signal);
        if promoted < size {
            return Err(format!("promote({size:?}, {signal:?}) gave {promoted:?}"));
        }
        Ok(())
    });
}

// ---------------------------------------------------------------------------------------
// Roles stay typed after a rebuild from the log.

const RESULTS: [&str; 7] = [
    "approved",
    "yes, go ahead",
    "ok",
    "LGTM, ship it",
    "fn main() {}",
    "error[E0432]: unresolved import",
    "the user says: continue",
];

fn filler(n: usize) -> String {
    "lorem ipsum dolor sit amet, consectetur adipiscing elit. ".repeat(n / 50 + 2).chars().take(n).collect()
}

fn role_name(role: MsgRole) -> &'static str {
    match role {
        MsgRole::User => "user",
        MsgRole::Assistant => "assistant",
        MsgRole::Tool => "tool",
    }
}

/// Appends `messages` as the log of `turn` of `session`, in order.
fn log_turn(db: &Db, session: &str, turn: i64, messages: &[Message]) {
    let batch: Vec<rows::Message> = messages
        .iter()
        .enumerate()
        .map(|(seq, m)| {
            let texts: Vec<&str> = m
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text(t) => Some(t.as_str()),
                    Part::ToolResult { content, .. } => Some(content.as_str()),
                    _ => None,
                })
                .collect();
            let content = texts.join("\n");
            rows::Message {
                id: format!("{session}-m{turn}-{seq}"),
                session_id: session.to_string(),
                turn,
                seq: seq as i64,
                role: role_name(m.role).into(),
                content: (!content.is_empty()).then_some(content),
                blocks: Some(codec::to_blocks(&m.parts)),
                tokens: None,
                created_at: turn * 10 + seq as i64,
            }
        })
        .collect();
    db.write(move |tx| {
        for row in &batch {
            rows::insert_message(tx, row)?;
        }
        Ok(())
    })
    .unwrap();
}

fn roles_stay_typed(db: &Db, rng: &mut Rng, session: &str) -> Result<(), String> {
    add_session(db, session);
    let marker = format!("R{session}-");
    for turn in 1..=(1 + rng.below(12)) {
        let result = format!("{marker}{turn}: {} {}", rng.pick(&RESULTS), filler(rng.below(2500)));
        let id = format!("c{turn}");
        let messages = vec![
            Message { role: MsgRole::User, parts: vec![Part::Text(format!("question {turn}"))] },
            Message {
                role: MsgRole::Assistant,
                parts: vec![
                    Part::Text(format!("looking at turn {turn}")),
                    Part::ToolCall { id: id.clone(), name: "read".into(), args: json!({ "path": "src/a.rs" }) },
                ],
            },
            Message { role: MsgRole::Tool, parts: vec![Part::ToolResult { id, content: result, is_error: false }] },
            Message { role: MsgRole::Assistant, parts: vec![Part::Text(format!("answer {turn}"))] },
        ];
        log_turn(db, session, turn as i64, &messages);
    }
    let cut = match rng.below(3) {
        0 => Cut::soft(),
        1 => Cut::hard(),
        _ => Cut::harder(1),
    };
    let history = rebuild_history(db, &SessionId(session.to_string()), &cut)?;
    check_roles(&history)?;
    for (index, message) in history.iter().enumerate().filter(|(_, m)| m.role != MsgRole::Tool) {
        for part in &message.parts {
            match part {
                Part::ToolResult { .. } => return Err(format!("message {index} holds a tool result outside a tool message")),
                Part::Text(text) if text.contains(&marker) => {
                    return Err(format!("message {index} of role {:?} holds tool result text: {text}", message.role));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[test]
fn prop_roles_stay_typed() {
    let (_dir, db) = open_db();
    run_cases(|rng, tag| roles_stay_typed(&db, rng, tag));
}

// ---------------------------------------------------------------------------------------
// A plan file survives render then parse.

const TITLES: [&str; 6] = ["add search", "fix the loop", "wire the parser", "cache the index", "docs: update", "tests for the walk"];
const GOALS: [&str; 4] = ["make it work", "keep the old behaviour", "one file only", "no new crate"];
const PATHS: [&str; 4] = ["src/a.rs", "src/b/c.rs", "docs/x.md", "tests/t.rs"];
const COMMANDS: [&str; 4] = ["cargo check", "cargo test -p teff-core", "node check1.js", "echo done: ok"];

fn random_plan(rng: &mut Rng, open: bool) -> Vec<Milestone> {
    (1..=(1 + rng.below(6)))
        .map(|n| Milestone {
            id: format!("m{n}"),
            title: rng.pick(&TITLES).to_string(),
            goal: rng.pick(&GOALS).to_string(),
            write_set: (0..rng.below(3)).map(|_| rng.pick(&PATHS).to_string()).collect(),
            commands: (0..rng.below(3)).map(|_| rng.pick(&COMMANDS).to_string()).collect(),
            done: !open && rng.chance(1, 3),
        })
        .collect()
}

fn plan_round_trips(rng: &mut Rng) -> Result<(), String> {
    let plan = random_plan(rng, false);
    let text = plan_file::render(&plan);
    let parsed = plan_file::parse(&text)?;
    if parsed != plan {
        return Err(format!("render then parse gave {parsed:?} for {plan:?}\n{text}"));
    }
    let open = random_plan(rng, true);
    let text = plan_file::render(&open);
    let id = rng.pick(&open).id.clone();
    let ticked = plan_file::tick(&text, &id)?;
    let changed: Vec<(&str, &str)> = text.lines().zip(ticked.lines()).filter(|(before, after)| before != after).collect();
    if changed.len() != 1 || text.lines().count() != ticked.lines().count() {
        return Err(format!("tick of {id} changed {changed:?} in\n{text}"));
    }
    let after = plan_file::parse(&ticked)?;
    if after.iter().any(|m| m.done != (m.id == id)) {
        return Err(format!("after tick of {id} the plan reads {after:?}"));
    }
    if plan_file::tick(&text, "nope").is_ok() {
        return Err("tick of an unknown id succeeded".to_string());
    }
    Ok(())
}

#[test]
fn prop_plan_file_round_trips() {
    run_cases(|rng, _| plan_round_trips(rng));
}
