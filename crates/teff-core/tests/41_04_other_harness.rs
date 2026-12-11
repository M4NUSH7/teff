//! Running the bench tasks through one other command-line harness that a file describes.

use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use futures_util::future::BoxFuture;
use teff_core::bench_extern::{HarnessSpec, RunOutput, Runner, UsageMode, parse_usage, run_harness};
use teff_core::bench_live::LiveTask;
use teff_core::bench_summary::render;

const USAGE_LINE: &str = r#"{"input":10,"output":4,"cache_read":6,"cost_usd":0.002,"turns":3}"#;

fn write(dir: &Path, name: &str, text: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, text).unwrap();
    path
}

fn spec(usage: UsageMode) -> HarnessSpec {
    HarnessSpec { name: "other".into(), command: "tool --model {model} --in {prompt_file}".into(), model: "m1".into(), timeout_s: 600, usage }
}

/// Answers every run with one canned output and records what it was asked.
struct Scripted {
    out: RunOutput,
    seen: Mutex<Vec<(String, String)>>,
}

impl Scripted {
    fn new(stdout: &str, timed_out: bool) -> Scripted {
        let out = RunOutput { code: if timed_out { None } else { Some(0) }, stdout: stdout.into(), seconds: 2.5, timed_out };
        Scripted { out, seen: Mutex::new(Vec::new()) }
    }
}

impl Runner for Scripted {
    fn run<'a>(&'a self, line: &'a str, dir: &'a Path, _timeout: Duration) -> BoxFuture<'a, RunOutput> {
        Box::pin(async move {
            let prompt = fs::read_to_string(dir.join(".git").join("teff-bench-prompt.txt")).unwrap_or_default();
            self.seen.lock().unwrap().push((line.to_string(), prompt));
            self.out.clone()
        })
    }
}

/// One task over a project folder, with the given check command.
fn one_task(temp: &Path, check: &str) -> (Vec<LiveTask>, std::path::PathBuf) {
    let projects = temp.join("projects");
    fs::create_dir_all(projects.join("tiny")).unwrap();
    fs::write(projects.join("tiny/value.txt"), "fixture").unwrap();
    let task = LiveTask { name: "tiny".into(), project: "tiny".into(), prompt: "Answer PASS.".into(), check: check.into() };
    (vec![task], projects)
}

#[test]
fn a_valid_file_loads_with_defaults() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(temp.path(), "other.toml", "name = 'other'\ncommand = 'tool --model {model} --in {prompt_file}'\nmodel = 'm1'\n");
    let loaded = HarnessSpec::load(&path).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!((loaded.name.as_str(), loaded.model.as_str()), ("other", "m1"));
    assert_eq!(loaded.command, "tool --model {model} --in {prompt_file}");
    assert_eq!(loaded.timeout_s, 600);
    assert_eq!(loaded.usage, UsageMode::None);
}

#[test]
fn an_unknown_key_or_missing_prompt_placeholder_is_an_error() {
    let temp = tempfile::tempdir().unwrap();
    let unknown = write(temp.path(), "unknown.toml", "name = 'other'\ncommand = 'tool {prompt_file}'\nmodel = 'm1'\nextra = 1\n");
    let message = HarnessSpec::load(&unknown).expect_err("an unknown key is an error").to_string();
    assert!(message.contains("unknown.toml") && message.contains("extra"), "{message}");
    let missing = write(temp.path(), "missing.toml", "name = 'other'\ncommand = 'tool --model {model}'\nmodel = 'm1'\n");
    let message = HarnessSpec::load(&missing).expect_err("a command without the prompt placeholder is an error").to_string();
    assert!(message.contains("missing.toml") && message.contains("{prompt_file}"), "{message}");
}

#[test]
fn expand_replaces_the_three_placeholders() {
    let mut harness = spec(UsageMode::None);
    harness.command = "tool -m {model} -i {prompt_file} -C {project} --keep {other} ${HOME} {}".into();
    let line = harness.expand(Path::new("prompt.txt"), Path::new("proj"));
    assert_eq!(line, "tool -m m1 -i prompt.txt -C proj --keep {other} ${HOME} {}");
}

#[test]
fn usage_reads_the_last_json_line() {
    let parsed = parse_usage(&format!("starting\nsome log line\n{USAGE_LINE}\n\n")).expect("the last line is a usage object");
    assert_eq!((parsed.input, parsed.output, parsed.cache_read, parsed.cache_write), (10, 4, 6, 0));
    assert_eq!((parsed.cost_usd, parsed.turns), (Some(0.002), Some(3)));
    assert!(parse_usage(&format!("{USAGE_LINE}\nfinished\n")).is_none());
    assert!(parse_usage("").is_none());
}

#[tokio::test]
async fn a_passing_run_is_a_solved_sample() {
    let temp = tempfile::tempdir().unwrap();
    let (tasks, projects) = one_task(temp.path(), "exit 0");
    let runner = Scripted::new(&format!("log\n{USAGE_LINE}\n"), false);
    let samples = run_harness(&spec(UsageMode::JsonLastLine), &tasks, &projects, 2, &runner).await;
    assert_eq!(samples.len(), 2);
    for (sample, run) in samples.iter().zip(1..) {
        assert_eq!((sample.label.as_str(), sample.task.as_str(), sample.run), ("other", "tiny", run));
        assert!(sample.scored && sample.solved);
        assert_eq!((sample.input, sample.output, sample.cache_read, sample.cache_write), (10, 4, 6, 0));
        assert_eq!((sample.turns, sample.unpriced_calls), (Some(3), 0));
        assert!((sample.cost_usd - 0.002).abs() < 1e-9 && (sample.seconds - 2.5).abs() < 1e-9);
    }
    let seen = runner.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (line, prompt) in seen.iter() {
        assert!(line.contains("--model m1") && line.contains("teff-bench-prompt.txt"), "{line}");
        assert_eq!(prompt, "Answer PASS.");
    }
}

#[tokio::test]
async fn a_timeout_is_unscored_and_a_failing_check_is_scored() {
    let temp = tempfile::tempdir().unwrap();
    let (tasks, projects) = one_task(temp.path(), "exit 0");
    let timed_out = run_harness(&spec(UsageMode::None), &tasks, &projects, 1, &Scripted::new("", true)).await;
    assert_eq!(timed_out.len(), 1);
    assert!(!timed_out[0].scored && !timed_out[0].solved);
    let (tasks, _) = one_task(temp.path(), "exit 1");
    let failed = run_harness(&spec(UsageMode::None), &tasks, &projects, 1, &Scripted::new("PASS", false)).await;
    assert_eq!(failed.len(), 1);
    assert!(failed[0].scored && !failed[0].solved);
}

#[tokio::test]
async fn no_usage_means_unpriced() {
    let temp = tempfile::tempdir().unwrap();
    let (tasks, projects) = one_task(temp.path(), "exit 0");
    let samples = run_harness(&spec(UsageMode::None), &tasks, &projects, 1, &Scripted::new("PASS", false)).await;
    assert_eq!(samples.len(), 1);
    assert_eq!((samples[0].unpriced_calls, samples[0].cost_usd, samples[0].turns), (1, 0.0, None));
    assert!(render(&samples).contains("n/a (unpriced calls)"), "{}", render(&samples));
}
