//! Runs the bench tasks through one other command-line harness that a file describes.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::process::ChildStdout;

use crate::bench_live::{BenchError, LiveTask, ProjectCopy, check_command, command_ok};
use crate::bench_summary::Sample;
use crate::exec::ProcessOwner;
use crate::tools::shell_command;

/// Output kept in memory; the rest is read and dropped.
const MAX_CAPTURE: usize = 64 * 1024 * 1024;
/// After the shell exits, how long to wait for a silent pipe a background process still holds.
const DRAIN_IDLE: Duration = Duration::from_millis(300);
const KILL_DRAIN: Duration = Duration::from_millis(500);

/// Whether the harness prints a usage line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UsageMode {
    #[default]
    None,
    JsonLastLine,
}

/// One harness file: the label, the shell line and how a run is read.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessSpec {
    pub name: String,
    pub command: String,
    pub model: String,
    #[serde(default = "default_timeout_s")]
    pub timeout_s: u64,
    #[serde(default)]
    pub usage: UsageMode,
}

fn default_timeout_s() -> u64 {
    600
}

/// The usage line a harness prints last.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ExternUsage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    pub cost_usd: Option<f64>,
    pub turns: Option<u64>,
}

/// What one harness run left behind.
#[derive(Clone, Debug, PartialEq)]
pub struct RunOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub seconds: f64,
    pub timed_out: bool,
}

/// Starts a shell line in a folder and waits for it, killing it at the timeout.
pub trait Runner: Send + Sync {
    fn run<'a>(&'a self, line: &'a str, dir: &'a Path, timeout: Duration) -> BoxFuture<'a, RunOutput>;
}

/// The runner that starts a real shell in its own process group.
pub struct ShellRunner;

impl Runner for ShellRunner {
    fn run<'a>(&'a self, line: &'a str, dir: &'a Path, timeout: Duration) -> BoxFuture<'a, RunOutput> {
        Box::pin(async move {
            let started = Instant::now();
            let mut bytes = Vec::new();
            let (code, timed_out) = match capture(line, dir, timeout, &mut bytes).await {
                Ok(Some(code)) => (Some(code), false),
                Ok(None) => (None, true),
                Err(e) => {
                    eprintln!("benchmark: the harness line did not run: {e}");
                    (None, false)
                }
            };
            let stdout = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
            RunOutput { code, stdout, seconds: started.elapsed().as_secs_f64(), timed_out }
        })
    }
}

async fn read_some(pipe: &mut Option<ChildStdout>, buf: &mut [u8]) -> io::Result<usize> {
    match pipe {
        Some(p) => p.read(buf).await,
        None => std::future::pending().await,
    }
}

fn keep(bytes: &mut Vec<u8>, data: &[u8]) {
    let room = MAX_CAPTURE.saturating_sub(bytes.len());
    bytes.extend_from_slice(&data[..data.len().min(room)]);
}

/// Fills `bytes` with stdout; the exit code, or `None` when the tree was killed at the timeout.
async fn capture(line: &str, dir: &Path, timeout: Duration, bytes: &mut Vec<u8>) -> io::Result<Option<i32>> {
    let owner = ProcessOwner::new("bench-harness")?;
    let mut cmd = shell_command(line);
    cmd.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = owner.spawn(cmd)?;
    let mut pipe = child.child_mut().stdout.take();
    let mut buf = vec![0u8; 8192];
    let mut exit = None;
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);

    let status = loop {
        if let Some(status) = exit && pipe.is_none() {
            break Some(status);
        }
        tokio::select! {
            r = read_some(&mut pipe, &mut buf) => match r {
                Ok(n) if n > 0 => keep(bytes, &buf[..n]),
                _ => pipe = None,
            },
            st = child.wait(), if exit.is_none() => exit = Some(st?),
            () = tokio::time::sleep(DRAIN_IDLE), if exit.is_some() => break exit,
            () = &mut deadline => break None,
        }
    };

    if status.is_none() {
        child.kill_tree().await;
        let _ = tokio::time::timeout(KILL_DRAIN, async {
            while pipe.is_some() {
                match read_some(&mut pipe, &mut buf).await {
                    Ok(n) if n > 0 => keep(bytes, &buf[..n]),
                    _ => pipe = None,
                }
            }
        })
        .await;
    }
    Ok(status.map(|s| s.code().unwrap_or(-1)))
}

impl HarnessSpec {
    /// Reads a harness file; an error names the file and the key.
    pub fn load(path: &Path) -> Result<HarnessSpec, BenchError> {
        let invalid = |e: String| BenchError::Invalid(format!("{}: {e}", path.display()));
        let text = fs::read_to_string(path).map_err(|e| invalid(e.to_string()))?;
        let spec: HarnessSpec = toml::from_str(&text).map_err(|e| invalid(e.to_string()))?;
        // The name becomes part of the report's file name and a table cell.
        if spec.name.trim().is_empty() || spec.name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\n']) {
            return Err(invalid("name must be nonempty and usable in a file name".into()));
        }
        if !spec.command.contains("{prompt_file}") {
            return Err(invalid("command must contain {prompt_file}".into()));
        }
        Ok(spec)
    }

    /// The command line with `{prompt_file}`, `{model}` and `{project}` replaced.
    pub fn expand(&self, prompt_file: &Path, project: &Path) -> String {
        self.command
            .replace("{model}", &self.model)
            .replace("{prompt_file}", &prompt_file.to_string_lossy())
            .replace("{project}", &project.to_string_lossy())
    }
}

/// The last non-empty line of `stdout` read as a usage object; `None` when it is not one.
pub fn parse_usage(stdout: &str) -> Option<ExternUsage> {
    let line = stdout.lines().rev().map(str::trim).find(|line| !line.is_empty())?;
    // An array would also fill the struct, so only an object is read.
    if !line.starts_with('{') {
        return None;
    }
    serde_json::from_str(line).ok()
}

/// Runs each task `runs` times through the harness, one run after another.
// [SOT:bench:harness] One sample per run, the same table as the teff arms.
pub async fn run_harness(
    spec: &HarnessSpec,
    tasks: &[LiveTask],
    projects: &Path,
    runs: u32,
    runner: &dyn Runner,
) -> Vec<Sample> {
    let mut samples = Vec::new();
    for task in tasks {
        for run in 1..=runs {
            let mut sample = Sample {
                label: spec.name.clone(), task: task.name.clone(), run, scored: false, solved: false,
                cost_usd: 0.0, unpriced_calls: 1, turns: None, input: 0, output: 0, cache_read: 0,
                cache_write: 0, seconds: 0.0,
            };
            if let Err(e) = run_one(spec, task, projects, runner, &mut sample).await {
                eprintln!("{} / {} run {run}: unscored: {e}", task.name, spec.name);
            }
            samples.push(sample);
        }
    }
    samples
}

/// Fills `sample` from one run on a fresh copy; an error leaves it unscored.
async fn run_one(
    spec: &HarnessSpec,
    task: &LiveTask,
    projects: &Path,
    runner: &dyn Runner,
    sample: &mut Sample,
) -> Result<(), BenchError> {
    let copy = ProjectCopy::new(projects, task).await?;
    let prompt_file = copy.0.join(".git").join("teff-bench-prompt.txt");
    fs::write(&prompt_file, &task.prompt)?;
    let line = spec.expand(&prompt_file, &copy.0);
    let output = runner.run(&line, &copy.0, Duration::from_secs(spec.timeout_s)).await;
    sample.seconds = output.seconds;
    let usage = match spec.usage {
        UsageMode::JsonLastLine => parse_usage(&output.stdout),
        UsageMode::None => None,
    };
    if let Some(usage) = usage {
        (sample.input, sample.output) = (usage.input, usage.output);
        (sample.cache_read, sample.cache_write) = (usage.cache_read, usage.cache_write);
        sample.turns = usage.turns;
        if let Some(cost) = usage.cost_usd {
            (sample.cost_usd, sample.unpriced_calls) = (cost, 0);
        }
    }
    if output.timed_out {
        return Err(BenchError::Invalid(format!("run exceeded {} seconds", spec.timeout_s)));
    }
    if output.code.is_none() {
        return Err(BenchError::Invalid(format!("the harness line did not run: {line}")));
    }
    let answer_file = copy.0.join(".git").join("teff-bench-answer.txt");
    fs::write(&answer_file, &output.stdout)?;
    sample.solved = command_ok(check_command(&task.check, &answer_file), &copy.0).await?;
    sample.scored = true;
    Ok(())
}
