//! The shell job registry: what `!`, `!` with a trailing `&` and the `shell` tool put in it, how a job is
//! stopped and how the output of a job is asked for.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use teff_core::jobs::{Jobs, NewJob};
use teff_core::protocol::{AgentId, Event, FrontEnd, JobId, JobInfo, JobOrigin, JobState, Op, ToolStatus};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with};
use tokio::sync::mpsc;

/// A command that works in PowerShell and in `sh`.
fn pick(windows: &str, unix: &str) -> String {
    (if cfg!(windows) { windows } else { unix }).to_string()
}

fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .stdin(std::process::Stdio::null())
            .output()
            .expect("tasklist runs");
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

async fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A command that starts a child, writes the child's id to `pidfile` and then sleeps itself.
fn tree_command(pidfile: &Path) -> String {
    let file = pidfile.to_string_lossy();
    if cfg!(windows) {
        format!(
            "$p = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 20' -PassThru -WindowStyle Hidden; Set-Content -Path '{file}' -Value $p.Id; Start-Sleep -Seconds 20"
        )
    } else {
        format!("sleep 20 & echo $! > '{file}'; sleep 20")
    }
}

fn read_pid(pidfile: &Path) -> u32 {
    std::fs::read_to_string(pidfile)
        .ok()
        .and_then(|t| t.trim_start_matches('\u{feff}').trim().parse().ok())
        .unwrap_or(0)
}

fn new_job(command: &str) -> NewJob {
    NewJob { origin: JobOrigin::User, command: command.into(), masked: false, background: false }
}

fn registry() -> (Arc<Jobs>, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel(4096);
    (Arc::new(Jobs::new(tx)), rx)
}

fn session(env: &loop_common::Env) -> (FrontEnd, SessionHandle) {
    engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {})
}

/// `/shell args`, then the events up to the first transcript block or error.
async fn shell_events(front: &mut FrontEnd, args: &str) -> Vec<Event> {
    front.ops.send(Op::SlashCommand { name: "shell".into(), args: args.into() }).await.unwrap();
    loop_common::until(front, |e| matches!(e, Event::Text { done: true, .. } | Event::Error { .. })).await
}

/// Reads more events until `done` accepts everything read so far.
async fn read_until(front: &mut FrontEnd, mut seen: Vec<Event>, done: impl Fn(&[Event]) -> bool) -> Vec<Event> {
    while !done(&seen) {
        seen.push(loop_common::next_event(front).await);
    }
    seen
}

fn job_events(events: &[Event]) -> Vec<JobInfo> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Job { job } => Some(job.clone()),
            _ => None,
        })
        .collect()
}

fn first_job_id(events: &[Event]) -> JobId {
    job_events(events).first().map(|j| j.id).unwrap_or_else(|| panic!("no job event in {events:?}"))
}

fn has_ended(events: &[Event], id: JobId) -> bool {
    job_events(events).iter().any(|j| j.id == id && j.state != JobState::Running)
}

fn says_background(events: &[Event]) -> bool {
    events.iter().any(|e| matches!(e, Event::Text { text, .. } if text.contains("running in the background as job")))
}

fn told_end(events: &[Event], id: JobId, exit: i32) -> usize {
    let line = format!("job {} ended: exit {exit}", id.0);
    events.iter().filter(|e| matches!(e, Event::Text { text, .. } if text.contains(&line))).count()
}

async fn job_output(front: &mut FrontEnd, id: JobId) -> (String, bool) {
    front.ops.send(Op::JobOutput { job: id }).await.unwrap();
    let events = loop_common::until(front, |e| matches!(e, Event::JobOutput { job, .. } if *job == id)).await;
    match events.into_iter().last() {
        Some(Event::JobOutput { text, end, .. }) => (text, end),
        other => panic!("no output answer: {other:?}"),
    }
}

async fn tool_output(env: &tools_common::Env, jobs: Option<Arc<Jobs>>, call: &str, input: Value) -> teff_core::tool::ToolOutput {
    let sh = tools_common::tool(&tools_common::session_tools(env), "shell");
    let mut cx = env.cx(call);
    cx.jobs = jobs;
    tools_common::run(&sh, input, &cx).await
}

#[tokio::test]
async fn running_then_done_is_two_events() {
    let env = loop_common::Env::new();
    let (mut front, handle) = session(&env);
    loop_common::started(&mut front).await;
    let events = shell_events(&mut front, "echo hi").await;
    let id = first_job_id(&events);
    let all = read_until(&mut front, events, |seen| has_ended(seen, id)).await;
    let jobs = job_events(&all);
    assert_eq!(jobs.len(), 2, "one event at the start and one at the end: {jobs:?}");
    assert!(jobs[0].id == jobs[1].id, "{jobs:?}");
    assert_eq!(jobs[0].state, JobState::Running, "{jobs:?}");
    assert_eq!(jobs[1].state, JobState::Done { exit: 0 }, "{jobs:?}");
    assert!(jobs[0].ended_ms.is_none() && jobs[1].ended_ms.is_some(), "{jobs:?}");
    assert_eq!(jobs[0].origin, JobOrigin::User);
    assert!(!jobs[0].background && !jobs[0].masked, "{jobs:?}");
    assert!(jobs[0].command.contains("echo hi"), "{jobs:?}");
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn ids_grow_and_list_is_kept() {
    let (jobs, _rx) = registry();
    for n in 1..=3u32 {
        let handle = jobs.start(new_job(&format!("job {n}")));
        assert_eq!(handle.id(), JobId(n), "ids start at 1 and grow by one");
        handle.finish(JobState::Done { exit: 0 });
    }
    let ids: Vec<JobId> = jobs.list().iter().map(|j| j.id).collect();
    assert_eq!(ids, [JobId(1), JobId(2), JobId(3)]);
    assert!(jobs.list().iter().all(|j| j.state == JobState::Done { exit: 0 } && j.ended_ms.is_some()));

    for n in 4..=103u32 {
        let handle = jobs.start(new_job(&format!("job {n}")));
        handle.finish(JobState::Done { exit: 0 });
    }
    let kept = jobs.list();
    assert_eq!(kept.len(), 100, "at most 100 ended jobs are kept");
    assert_eq!(kept.first().map(|j| j.id), Some(JobId(4)), "the oldest are dropped first");
    assert_eq!(kept.last().map(|j| j.id), Some(JobId(103)));
}

#[tokio::test]
async fn tail_is_cut_at_a_line() {
    let (jobs, _rx) = registry();
    let handle = jobs.start(new_job("many lines"));
    let id = handle.id();
    let text: String = (0..17_500u32).map(|n| format!("line {n:06}\n")).collect();
    assert!(text.len() > 200 * 1024);
    for chunk in text.as_bytes().chunks(1000) {
        handle.push(chunk);
    }
    let (tail, ended) = jobs.output(id).expect("a running job has an output");
    assert!(!ended);
    assert!(tail.len() <= 64 * 1024, "the tail holds {} bytes", tail.len());
    let lines: Vec<&str> = tail.lines().collect();
    assert!(!lines.is_empty());
    assert_eq!(lines.last().copied(), Some("line 017499"), "the tail ends where the output ends");
    let mut previous: Option<u32> = None;
    for line in &lines {
        let number = line.strip_prefix("line ").and_then(|n| n.parse::<u32>().ok());
        assert!(line.len() == 11 && number.is_some(), "the tail starts and ends on whole lines: {line:?}");
        if let (Some(before), Some(now)) = (previous, number) {
            assert_eq!(before + 1, now, "the tail is one piece");
        }
        previous = number;
    }
}

#[tokio::test]
async fn masked_job_keeps_nothing() {
    let (jobs, mut rx) = registry();
    let handle = jobs.start(NewJob { origin: JobOrigin::User, command: "hidden command".into(), masked: true, background: false });
    let id = handle.id();
    handle.push(b"top secret output\n");
    handle.finish(JobState::Done { exit: 0 });
    let listed = jobs.list();
    assert_eq!(listed.len(), 1, "a masked job is listed");
    assert!(listed[0].masked);
    assert_eq!(listed[0].command, "hidden command");
    assert_eq!(jobs.output(id), None, "a masked job keeps no output");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut seen = String::new();
    while let Ok(event) = rx.try_recv() {
        seen.push_str(&format!("{event:?}"));
    }
    assert!(seen.contains("hidden command"), "the job was announced: {seen}");
    assert!(!seen.contains("secret"), "no event carries the output: {seen}");

    // The same through the engine: `!` runs masked and nothing of the line or its output reaches a job event.
    let env = loop_common::Env::new();
    let (mut front, handle) = session(&env);
    loop_common::started(&mut front).await;
    let events = shell_events(&mut front, "!echo SECRETWORD").await;
    let id = first_job_id(&events);
    let all = read_until(&mut front, events, |seen| has_ended(seen, id)).await;
    let jobs = job_events(&all);
    assert!(!jobs.is_empty() && jobs.iter().all(|j| j.masked && j.command == "hidden command"), "{jobs:?}");
    assert!(!format!("{jobs:?}").contains("SECRETWORD"), "{jobs:?}");
    let (text, end) = job_output(&mut front, id).await;
    assert!(text.is_empty() && end, "a masked job gives no output: {text:?} {end}");
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn tool_call_is_listed_with_its_agent() {
    let env = tools_common::Env::new();
    let (jobs, _rx) = registry();
    let sh = tools_common::tool(&tools_common::session_tools(&env), "shell");

    let mut helper = env.agent_cx("c1", "helper-1");
    helper.jobs = Some(jobs.clone());
    let out = tools_common::run(&sh, json!({"command": "echo hi"}), &helper).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);

    let mut lead = env.cx("c2");
    lead.jobs = Some(jobs.clone());
    let out = tools_common::run(&sh, json!({"command": "echo hi"}), &lead).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);

    let listed = jobs.list();
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed[0].origin, JobOrigin::Agent(Some(AgentId("helper-1".into()))));
    assert_eq!(listed[1].origin, JobOrigin::Agent(None), "None is the lead agent");
    for job in &listed {
        assert!(job.command.contains("echo hi"), "{job:?}");
        assert_eq!(job.state, JobState::Done { exit: 0 }, "{job:?}");
        assert!(!job.background && !job.masked, "{job:?}");
    }
}

#[tokio::test]
async fn tool_result_is_unchanged() {
    let env = tools_common::Env::new();
    let (jobs, _rx) = registry();
    let sleeper = pick("Start-Sleep -Seconds 60", "sleep 60");
    let inputs = [
        json!({"command": "echo hello"}),
        json!({"command": "echo one; exit 3"}),
        json!({"command": sleeper, "timeout_ms": 1500}),
    ];
    for (n, input) in inputs.iter().enumerate() {
        let call = format!("c{n}");
        let without = tool_output(&env, None, &call, input.clone()).await;
        let with = tool_output(&env, Some(jobs.clone()), &call, input.clone()).await;
        assert_eq!(
            (&with.content, with.status, with.exit_code, &with.error, &with.summary),
            (&without.content, without.status, without.exit_code, &without.error, &without.summary),
            "the registry changes nothing the model reads: {input}"
        );
        match n {
            0 => assert_eq!((with.content.as_str(), with.exit_code), ("exit 0\nhello", Some(0))),
            1 => {
                assert!(with.content.starts_with("exit 3\n"), "{}", with.content);
                assert_eq!(with.exit_code, Some(3));
            }
            _ => {
                assert!(with.content.starts_with("timed out after 1.5 s"), "{}", with.content);
                assert_eq!(with.exit_code, None);
            }
        }
    }
    let states: Vec<JobState> = jobs.list().into_iter().map(|j| j.state).collect();
    assert_eq!(states, [JobState::Done { exit: 0 }, JobState::Done { exit: 3 }, JobState::TimedOut]);
}

#[tokio::test]
async fn kill_stops_the_tree() {
    let env = loop_common::Env::new();
    let pidfile = env.root.join("child.pid");
    let (mut front, handle) = session(&env);
    loop_common::started(&mut front).await;
    let events = shell_events(&mut front, &format!("{} &", tree_command(&pidfile))).await;
    let id = first_job_id(&events);
    let mut pid = 0u32;
    wait_for("the child to start", Duration::from_secs(30), || {
        pid = read_pid(&pidfile);
        pid != 0
    })
    .await;
    assert!(alive(pid), "the child runs while the command sleeps");

    front.ops.send(Op::JobKill { job: id }).await.unwrap();
    let all = read_until(&mut front, events, |seen| has_ended(seen, id)).await;
    let last = job_events(&all).into_iter().rev().find(|j| j.id == id).expect("a job event");
    assert_eq!(last.state, JobState::Killed, "{last:?}");
    wait_for("the child to die with its parent", Duration::from_secs(15), || !alive(pid)).await;
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn killed_tool_call_tells_the_model() {
    let env = tools_common::Env::new();
    let (jobs, _rx) = registry();
    let input = json!({"command": pick("Start-Sleep -Seconds 60", "sleep 60")});
    let sh = tools_common::tool(&tools_common::session_tools(&env), "shell");
    let mut cx = env.cx("c1");
    cx.jobs = Some(jobs.clone());
    let run = tools_common::run(&sh, input, &cx);
    let killer = async {
        let mut id = None;
        wait_for("the tool call to be listed", Duration::from_secs(30), || {
            id = jobs.list().iter().find(|j| j.state == JobState::Running).map(|j| j.id);
            id.is_some()
        })
        .await;
        assert!(jobs.kill(id.expect("a running job")), "kill answers true for a running job");
    };
    let (out, ()) = tokio::join!(run, killer);
    assert_eq!(out.status, ToolStatus::Failed, "{}", out.content);
    let said = format!("{} {:?}", out.content, out.error);
    assert!(said.contains("stopped by the user"), "{said}");
    assert_eq!(jobs.list().first().map(|j| j.state.clone()), Some(JobState::Killed));
}

#[tokio::test]
async fn background_returns_at_once() {
    let env = loop_common::Env::new();
    let (mut front, handle) = session(&env);
    loop_common::started(&mut front).await;
    let sleeper = pick("Start-Sleep -Seconds 5", "sleep 5");
    let begun = Instant::now();
    let events = shell_events(&mut front, &format!("{sleeper} &")).await;
    assert!(begun.elapsed() < Duration::from_secs(1), "the call took {:?}", begun.elapsed());
    assert!(says_background(&events), "{events:?}");
    let id = first_job_id(&events);
    assert!(job_events(&events).iter().all(|j| j.background), "{events:?}");

    let all = read_until(&mut front, events, |seen| has_ended(seen, id) && told_end(seen, id, 0) > 0).await;
    let last = job_events(&all).into_iter().rev().find(|j| j.id == id).expect("a job event");
    assert_eq!(last.state, JobState::Done { exit: 0 }, "{last:?}");
    assert_eq!(told_end(&all, id, 0), 1, "the end is told once");
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn ampersand_rules() {
    let env = loop_common::Env::new();
    let (mut front, handle) = session(&env);
    loop_common::started(&mut front).await;
    let cases = [
        ("echo a && echo b", false),
        ("echo \"x &\"", false),
        ("echo a&", false),
        ("echo a &", true),
    ];
    for (command, background) in cases {
        let events = shell_events(&mut front, command).await;
        assert_eq!(says_background(&events), background, "`{command}`: {events:?}");
    }
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn background_needs_the_same_permission() {
    let env = loop_common::Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[permissions]\ndeny = [\"shell(echo*)\"]\n").unwrap();
    let (mut front, handle) = session(&env);
    loop_common::started(&mut front).await;

    let allowed = shell_events(&mut front, "hostname &").await;
    assert!(says_background(&allowed), "a permitted command starts in the background: {allowed:?}");
    // its end line must not arrive in place of the answer to the next command
    let id = first_job_id(&allowed);
    read_until(&mut front, allowed, |seen| has_ended(seen, id) && told_end(seen, id, 0) > 0).await;

    let denied = shell_events(&mut front, "echo hi > marker.txt &").await;
    let text = match denied.last() {
        Some(Event::Text { text, .. }) => text.clone(),
        other => panic!("expected a text block, got {other:?}"),
    };
    assert!(text.starts_with("refused:"), "{text}");
    assert!(!says_background(&denied), "{denied:?}");
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(!env.root.join("marker.txt").exists(), "a denied command does not start");
    assert!(job_events(&denied).is_empty(), "no job was registered for it: {denied:?}");
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn end_all_leaves_no_process() {
    let env = loop_common::Env::new();
    let pidfile = env.root.join("child.pid");
    let (mut front, handle) = session(&env);
    loop_common::started(&mut front).await;
    let events = shell_events(&mut front, &format!("{} &", tree_command(&pidfile))).await;
    assert!(says_background(&events), "{events:?}");
    let mut pid = 0u32;
    wait_for("the child to start", Duration::from_secs(30), || {
        pid = read_pid(&pidfile);
        pid != 0
    })
    .await;
    assert!(alive(pid), "the child runs while the session is open");

    loop_common::finish(front, handle).await;
    wait_for("the child to be gone after the session ended", Duration::from_secs(15), || !alive(pid)).await;
}

#[tokio::test]
async fn ninth_background_job_is_refused() {
    const REFUSAL: &str = "8 background commands are running; stop one with ctrl+t";
    let env = loop_common::Env::new();
    let (mut front, handle) = session(&env);
    loop_common::started(&mut front).await;
    let sleeper = pick("Start-Sleep -Seconds 30", "sleep 30");
    for n in 0..8 {
        let events = shell_events(&mut front, &format!("{sleeper} &")).await;
        assert!(says_background(&events), "background command {n} starts: {events:?}");
    }
    let marker = env.root.join("ninth.txt");
    let file = marker.to_string_lossy();
    let ninth = pick(
        &format!("Set-Content -Path '{file}' -Value x; Start-Sleep -Seconds 30"),
        &format!("echo x > '{file}'; sleep 30"),
    );
    let events = shell_events(&mut front, &format!("{ninth} &")).await;
    assert!(format!("{events:?}").contains(REFUSAL), "{events:?}");
    assert!(!says_background(&events), "{events:?}");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!marker.exists(), "the refused command did not start");
    assert!(job_events(&events).is_empty(), "{events:?}");
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn output_op_answers() {
    let env = loop_common::Env::new();
    let (mut front, handle) = session(&env);
    loop_common::started(&mut front).await;

    // A running job answers with what it printed so far, and `end` false.
    let printing = pick("Write-Output 'tail-line'; Start-Sleep -Seconds 30", "echo tail-line; sleep 30");
    let events = shell_events(&mut front, &format!("{printing} &")).await;
    let running = first_job_id(&events);
    let mut answer = (String::new(), true);
    for _ in 0..60 {
        answer = job_output(&mut front, running).await;
        if answer.0.contains("tail-line") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(answer.0.contains("tail-line"), "{answer:?}");
    assert!(!answer.1, "a running job is not at its end");

    // An ended job answers with all of its output and `end` true.
    let events = shell_events(&mut front, "echo done-line").await;
    let ended = first_job_id(&events);
    read_until(&mut front, events, |seen| has_ended(seen, ended)).await;
    let (text, end) = job_output(&mut front, ended).await;
    assert!(text.contains("done-line") && end, "{text:?} {end}");

    // An unknown id answers with nothing and `end` true.
    let (text, end) = job_output(&mut front, JobId(9999)).await;
    assert!(text.is_empty() && end, "{text:?} {end}");
    loop_common::finish(front, handle).await;
}
