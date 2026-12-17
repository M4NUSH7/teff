//! `!<command>`: the user's own shell line, run after a refusal-only policy check and shown to the next turn once.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use serde_json::json;
use teff_store::now_ms;
use tokio::sync::mpsc::Sender;

use crate::commands::{Command, CommandSpec, Registry, complain};
use crate::context::{DynamicSection, TurnInfo, TurnPart};
use crate::engine::{CommandCx, EngineBuilder};
use crate::facts::{Fact, FactKind};
use crate::jobs::{Jobs, MAX_BACKGROUND, NewJob};
use crate::permission::{PermissionRequest, Verdict};
use crate::policy::Policy;
use crate::protocol::{Event, JobId, JobOrigin, JobState, Role, SessionId, TextKind};
use crate::session::Prepared;
use crate::tool::{Action, ActionKind};
use crate::tools::cut::cut;
use crate::tools::rtk;
use crate::workflow::DirectTurns;

pub mod run;

/// The label the client draws on a `TextKind::ShellMasked` block; never part of the text sent.
pub const HIDDEN: &str = "hidden from agent";

/// What `!` or `/shell` was given: the command to run and whether its output stays away from the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellInput {
    pub command: String,
    pub masked: bool,
}

// [SOT:shell:parse] `!`, `!!`, `--mask` and `-- --mask` in one parser, shared by the TUI and `/shell`
/// Parses what follows the first `!` the user typed (or what `/shell` got).
pub fn parse_input(args: &str) -> Result<ShellInput, String> {
    let mut rest = args.trim();
    let mut masked = false;
    if let Some(after) = rest.strip_prefix('!') {
        masked = true;
        rest = after.trim_start();
    }
    let mut command = rest.to_string();
    if let Some(head) = token_before(rest, "--mask") {
        if let Some(inner) = token_before(head, "--") {
            command = format!("{inner} --mask");
        } else {
            command = head.to_string();
            masked = true;
        }
    }
    if command.is_empty() {
        return Err("type a command after !".into());
    }
    Ok(ShellInput { command, masked })
}

/// What stands before a trailing `token` that follows whitespace, trimmed; `None` when the token is the whole text.
fn token_before<'a>(text: &'a str, token: &str) -> Option<&'a str> {
    let head = text.strip_suffix(token)?;
    if !head.ends_with(char::is_whitespace) {
        return None;
    }
    let head = head.trim_end();
    (!head.is_empty()).then_some(head)
}

/// What the user sees when the ninth background command is asked for.
const BACKGROUND_FULL: &str = "8 background commands are running; stop one with ctrl+t";

/// The command without its trailing ` &`: one `&` at the end, after a space, outside quotes.
fn split_background(command: &str) -> Option<&str> {
    let head = command.trim_end().strip_suffix('&')?;
    if !head.ends_with(char::is_whitespace) {
        return None;
    }
    let head = head.trim_end();
    if head.is_empty() {
        return None;
    }
    let (mut single, mut double) = (false, false);
    for c in head.chars() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            _ => {}
        }
    }
    (!single && !double).then_some(head)
}

/// The line the transcript and the next turn get when a background command ends.
fn ended_line(id: JobId, state: &JobState) -> String {
    match state {
        JobState::Done { exit } => format!("job {} ended: exit {exit}", id.0),
        JobState::Killed => format!("job {} ended: stopped", id.0),
        JobState::TimedOut => format!("job {} ended: timed out", id.0),
        JobState::Failed { reason } => format!("job {} ended: {reason}", id.0),
        JobState::Running => format!("job {} is running", id.0),
    }
}

/// `turn_facts.tool` of a `!` run.
pub const FACT_TOOL: &str = "user_shell";
/// Records one turn shows.
const MAX_RECORDS: usize = 3;
/// Characters of one record's output in the turn.
const RECORD_CHARS: usize = 1_500;
/// Records kept per session while no turn drains them.
const KEPT: usize = 8;

// [SOT:shell:user] one `!` run and the log the next turn drains
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellRecord {
    pub command: String,
    /// `None`: timed out.
    pub exit: Option<i32>,
    pub output: String,
    pub ms: u64,
    pub at_ms: i64,
    /// Said in place of the exit line: a stop, or the start or end of a background command.
    pub note: Option<String>,
}

#[derive(Default)]
pub struct ShellLog(Mutex<HashMap<String, Vec<ShellRecord>>>);

impl ShellLog {
    pub fn push(&self, s: &SessionId, r: ShellRecord) {
        let mut map = self.map();
        let records = map.entry(s.0.clone()).or_default();
        records.push(r);
        if records.len() > KEPT {
            records.remove(0);
        }
    }

    /// Empties the session's log; returns the latest `max` records, oldest first.
    pub fn drain(&self, s: &SessionId, max: usize) -> Vec<ShellRecord> {
        let mut records = self.map().remove(&s.0).unwrap_or_default();
        let skip = records.len().saturating_sub(max);
        records.drain(..skip);
        records
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<ShellRecord>>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

// [SOT:shell:context] block 6 section with what the user ran, once
pub struct UserShellPart {
    log: Arc<ShellLog>,
    harness: crate::config::HarnessCell,
    /// Session to the turn it drained for and what it rendered, so a refresh in that turn repeats it.
    last: Mutex<HashMap<String, (u32, Option<String>)>>,
}

impl UserShellPart {
    pub fn new(log: Arc<ShellLog>) -> Self {
        UserShellPart {
            log,
            harness: crate::config::HarnessCell::default(),
            last: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_harness(mut self, harness: crate::config::HarnessCell) -> Self {
        self.harness = harness;
        self
    }
}

fn fit(output: &str, use_cut: bool) -> String {
    if output.chars().count() <= RECORD_CHARS {
        return output.to_string();
    }
    use_cut.then(|| cut(output, RECORD_CHARS)).flatten().unwrap_or_else(|| {
        let mut t: String = output.chars().take(RECORD_CHARS - 1).collect();
        t.push('…');
        t
    })
}

fn block(records: &[ShellRecord], use_cut: bool) -> String {
    let mut text = String::from("User ran in the shell (not by you):");
    for r in records {
        let line = r.note.clone().unwrap_or_else(|| run::header(r.exit, run::TIMEOUT));
        text.push_str(&format!("\n$ {}\n{line}", r.command));
        if !r.output.is_empty() {
            text.push('\n');
            text.push_str(&fit(&r.output, use_cut));
        }
    }
    text
}

impl TurnPart for UserShellPart {
    fn section(&self) -> DynamicSection {
        DynamicSection::UserShell
    }

    fn render<'a>(&'a self, t: &'a TurnInfo) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            if t.role != Role::Orchestrator {
                return None;
            }
            let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((turn, text)) = last.get(&t.session.0)
                && *turn == t.turn
            {
                return text.clone();
            }
            let records = self.log.drain(&t.session, MAX_RECORDS);
            let text = (!records.is_empty()).then(|| block(&records, self.harness.get().cut));
            last.insert(t.session.0.clone(), (t.turn, text.clone()));
            text
        })
    }
}

/// `/shell <command>`, which the TUI sends for `!<command>`.
struct ShellCommand {
    spec: CommandSpec,
    log: Arc<ShellLog>,
    rtk: PathBuf,
}

async fn show(events: &Sender<Event>, kind: TextKind, text: String) {
    let _ = events
        .send(Event::Text {
            kind,
            text,
            done: true,
        })
        .await;
}

/// The fact row of an unmasked run; a masked run writes none (the agent does not know it ran).
fn fact(command: &str, rewritten: bool, ms: u64, refused: bool) -> Fact {
    let mut f = Fact::new(FactKind::Tool);
    f.tool = Some(FACT_TOOL.into());
    f.detail = Some(json!({
        "command": command.chars().take(200).collect::<String>(),
        "rewritten": rewritten,
        "ms": ms,
        "refused": refused,
    }));
    f
}

impl Command for ShellCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if args.trim().is_empty() {
                complain(cx, "usage: /shell [!]<command> [--mask]");
                return;
            }
            let ShellInput { command, masked } = match parse_input(args) {
                Ok(input) => input,
                Err(e) => {
                    complain(cx, &e);
                    return;
                }
            };
            // A trailing ` &` runs in the background where a registry lists it; elsewhere the shell keeps it.
            let jobs = cx.shared().get::<Jobs>();
            let stripped = if jobs.is_some() { split_background(&command).map(str::to_string) } else { None };
            let background = stripped.is_some();
            let command = stripped.unwrap_or(command);
            let command = command.as_str();
            let (session, turn, events) = (cx.session().clone(), cx.turn(), cx.events().clone());
            // A masked line is never rewritten: the wrapped command would land in the history of the rewrite tool.
            let rewrite = if !masked && cx.shared().harness.get().rtk {
                let (path, line) = (self.rtk.clone(), command.to_string());
                tokio::task::spawn_blocking(move || rtk::rewrite(&path, &line))
                    .await
                    .ok()
                    .filter(|r| r.problem.is_none())
            } else {
                None
            };
            let (line, rewritten) = rewrite.map_or((command.to_string(), false), |r| (r.command, r.rewritten));

            // The description is what a refusal keeps for `/override`; a masked run names no command there.
            let what = if masked { "a masked shell line".to_string() } else { crate::tools::short(&line) };
            let mut action = Action::new(ActionKind::Shell, format!("run {what}"));
            action.command = Some(line.clone());
            action.paths.push(cx.root().to_path_buf());
            let actions = [action];
            let input = json!({ "command": line });
            let request = PermissionRequest {
                tool: "shell",
                input: &input,
                actions: &actions,
                role: Role::Orchestrator,
                mode: cx.mode(),
                root: cx.root(),
                write_set: None,
                hook: None,
            };
            // Refusal only: a Deny or an overridable refusal stops it; Allow and a plain Ask run, nothing remembered.
            let refusal = match cx.shared().permissions.check(&request).await {
                Verdict::Deny { reason } => Some(reason),
                Verdict::Ask { reason } if cx.shared().get::<Policy>().is_some_and(|p| p.refuses(&request)) => Some(reason),
                _ => None,
            };
            if let Some(reason) = refusal {
                show(&events, TextKind::Shell, format!("refused: {reason}")).await;
                if !masked {
                    let mut f = fact(command, rewritten, 0, true);
                    f.error = Some(reason);
                    cx.facts().record(&session, turn, f);
                }
                return;
            }

            if background && let Some(jobs) = jobs.clone() {
                if jobs.running_background() >= MAX_BACKGROUND {
                    complain(cx, BACKGROUND_FULL);
                    return;
                }
                let job = jobs.start(NewJob { origin: JobOrigin::User, command: command.to_string(), masked, background: true });
                let id = job.id();
                let child = match run::start(&session.0, cx.root(), &line) {
                    Ok(child) => child,
                    Err(e) => {
                        job.finish(JobState::Failed { reason: e.to_string() });
                        complain(cx, &format!("cannot start the shell: {e}"));
                        if !masked {
                            let mut f = fact(command, rewritten, 0, false);
                            f.error = Some(e.to_string());
                            cx.facts().record(&session, turn, f);
                        }
                        return;
                    }
                };
                let started = format!("running in the background as job {}", id.0);
                show(&events, if masked { TextKind::ShellMasked } else { TextKind::Shell }, format!("! {command}\n{started}")).await;
                if !masked {
                    self.log.push(&session, ShellRecord {
                        command: command.to_string(),
                        exit: None,
                        output: String::new(),
                        ms: 0,
                        at_ms: now_ms(),
                        note: Some(started),
                    });
                    cx.facts().record(&session, turn, fact(command, rewritten, 0, false));
                }
                let (log, text_command) = (self.log.clone(), command.to_string());
                tokio::spawn(async move {
                    let state = run::background(child, job).await;
                    let ended = ended_line(id, &state);
                    if !masked {
                        log.push(&session, ShellRecord {
                            command: text_command,
                            exit: None,
                            output: String::new(),
                            ms: 0,
                            at_ms: now_ms(),
                            note: Some(ended.clone()),
                        });
                    }
                    let kind = if masked { TextKind::ShellMasked } else { TextKind::Shell };
                    // The session may be over and nobody reading; the line is dropped then.
                    let text = Event::Text { kind, text: ended, done: true };
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(1), jobs.events().send(text)).await;
                });
                return;
            }

            // The command is on the screen while it runs, not only when it ends.
            if !masked {
                let _ = events.send(Event::Text { kind: TextKind::Shell, text: format!("! {command}"), done: false }).await;
            }
            let max = cx.settings().config.context.shell_output_max as usize;
            let harness = cx.shared().harness.get();
            let job = jobs.as_ref().map(|jobs| {
                jobs.start(NewJob { origin: JobOrigin::User, command: command.to_string(), masked, background: false })
            });
            // [SOT:shell:mask] a masked run keeps no record, no blob and no command text anywhere the agent reads
            let done = if masked {
                run::execute_masked(cx.root(), &session.0, &line, run::TIMEOUT, max, harness, job.as_ref()).await
            } else {
                run::execute_with_harness(cx.db(), cx.folder(), cx.root(), &session.0, &line, run::TIMEOUT, max, harness, job.as_ref()).await
            };
            if let Some(job) = &job {
                job.finish(match &done {
                    Ok(done) if done.killed => JobState::Killed,
                    Ok(done) => done.exit.map_or(JobState::TimedOut, |exit| JobState::Done { exit }),
                    Err(e) => JobState::Failed { reason: e.to_string() },
                });
            }
            let done = match done {
                Ok(done) => done,
                Err(e) => {
                    complain(cx, &format!("cannot start the shell: {e}"));
                    if !masked {
                        let mut f = fact(command, rewritten, 0, false);
                        f.error = Some(e.to_string());
                        cx.facts().record(&session, turn, f);
                    }
                    return;
                }
            };
            let mut text = format!("! {command}\n{}", done.header);
            if !done.shown.is_empty() {
                text.push('\n');
                text.push_str(&done.shown);
            }
            // The kind, not a line in the text, marks a masked block for the client.
            show(&events, if masked { TextKind::ShellMasked } else { TextKind::Shell }, text).await;
            if masked {
                return;
            }
            self.log.push(
                &session,
                ShellRecord {
                    command: command.to_string(),
                    exit: done.exit,
                    output: done.shown,
                    ms: done.ms,
                    at_ms: now_ms(),
                    note: done.killed.then(|| done.header.clone()),
                },
            );
            let mut f = fact(command, rewritten, done.ms, false);
            f.exit_code = done.exit;
            f.bytes_before = Some(done.bytes_before);
            f.bytes_after = Some(done.bytes_after);
            f.error = done.exit.is_none().then_some(done.header);
            cx.facts().record(&session, turn, f);
        })
    }
}

/// The wiring line: the log, the turn flag for `/direct`, the turn part and both commands.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let log = Arc::new(ShellLog::default());
    let harness = b.harness(p.settings.config.harness);
    b.put(log.clone());
    b.put(Arc::new(DirectTurns::default()));
    b.turn_part(Arc::new(UserShellPart::new(log.clone()).with_harness(harness)));
    let registry = b
        .get::<Registry>()
        .expect("the command registry is installed before user_shell");
    let rtk_name = if cfg!(windows) { "rtk.exe" } else { "rtk" };
    registry.register(Arc::new(ShellCommand {
        spec: CommandSpec::new("shell", "Run a command as you, like !", "/shell [!]<command> [--mask]"),
        log,
        rtk: p.home.bin().join(rtk_name),
    }));
    registry.register_spec(CommandSpec::new(
        "direct",
        "Run a prompt without the planning question",
        "/direct <prompt>",
    ));
}

#[cfg(test)]
mod tests {
    use super::{ShellInput, parse_input};

    fn ok(args: &str) -> (String, bool) {
        let ShellInput { command, masked } = parse_input(args).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        (command, masked)
    }

    #[test]
    fn plain_and_masked_forms() {
        assert_eq!(ok("ls"), ("ls".into(), false));
        assert_eq!(ok("ls --mask"), ("ls".into(), true));
        assert_eq!(ok("!ls"), ("ls".into(), true));
        assert_eq!(ok("!ls --mask"), ("ls".into(), true));
        assert_eq!(ok("! ls"), ("ls".into(), true));
        assert_eq!(ok("ls -la  --mask"), ("ls -la".into(), true));
        assert_eq!(ok("ls\t--mask"), ("ls".into(), true));
    }

    #[test]
    fn dash_dash_mask_is_an_argument_not_a_mask() {
        assert_eq!(ok("ls -- --mask"), ("ls --mask".into(), false));
        assert_eq!(ok("!ls -- --mask"), ("ls --mask".into(), true));
        assert_eq!(ok("ls   --   --mask"), ("ls --mask".into(), false));
    }

    #[test]
    fn only_a_whole_trailing_token_masks() {
        assert_eq!(ok("echo --maskx"), ("echo --maskx".into(), false));
        assert_eq!(ok("echo x--mask"), ("echo x--mask".into(), false));
        assert_eq!(ok("echo --mask x"), ("echo --mask x".into(), false));
        assert_eq!(ok("--mask"), ("--mask".into(), false));
        assert_eq!(ok("!--mask"), ("--mask".into(), true));
    }

    #[test]
    fn a_second_bang_survives_and_nothing_is_an_error() {
        assert_eq!(ok("!!ls"), ("!ls".into(), true));
        for empty in ["", "  ", "!", "! ", "!  "] {
            assert_eq!(parse_input(empty), Err("type a command after !".into()), "{empty:?}");
        }
    }
}
