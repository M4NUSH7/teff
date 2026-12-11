//! `teff bench`: replay the recorded fixtures through the compression code.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use teff_core::bench;
use teff_core::bench_arms::{parse_arms, render_arm_table, render_checklist};
use teff_core::bench_extern::{HarnessSpec, ShellRunner, run_harness};
use teff_core::bench_live::{Arm, LiveOptions, LiveTask};
use teff_core::bench_summary::{self, Sample};

pub struct LiveArgs {
    pub fixtures: Option<PathBuf>,
    pub live: bool,
    pub list_arms: bool,
    pub yes: bool,
    pub runs: Option<u32>,
    pub allow_unpriced: bool,
    pub arms: Vec<String>,
    pub dry_run: bool,
    pub max_tasks: Option<u32>,
    pub resume: Option<PathBuf>,
    pub harness: Option<PathBuf>,
}

impl TryFrom<&LiveArgs> for LiveOptions {
    type Error = String;

    fn try_from(args: &LiveArgs) -> Result<Self, Self::Error> {
        if args.runs == Some(0) || args.max_tasks == Some(0) {
            return Err("runs and max-tasks must be positive".into());
        }
        if args.resume.is_some() && args.max_tasks.is_some() {
            return Err("max-tasks conflicts with resume".into());
        }
        let mut arms = parse_arms(&args.arms)?;
        if arms.is_empty() && args.resume.is_none() { arms = Arm::ALL.to_vec(); }
        Ok(Self {
            runs: if args.resume.is_some() { args.runs } else { Some(args.runs.unwrap_or(3)) },
            allow_unpriced: args.allow_unpriced,
            yes: args.yes, out: PathBuf::new(), arms, dry_run: args.dry_run,
            max_tasks: args.max_tasks.map(|n| usize::try_from(n).map_err(|e| e.to_string())).transpose()?,
            resume: args.resume.clone(),
        })
    }
}

pub fn run(args: LiveArgs) -> ExitCode {
    if args.list_arms {
        println!("{}\n{}", render_arm_table(), render_checklist());
        return ExitCode::SUCCESS;
    }
    // The harness file is read before anything runs.
    let harness = match args.harness.as_deref().map(HarnessSpec::load).transpose() {
        Ok(harness) => harness,
        Err(e) => {
            eprintln!("teff bench: {e}");
            return ExitCode::from(2);
        }
    };
    let result = if args.live {
        run_live(&args, harness.as_ref())
    } else {
        run_inner(args.fixtures.as_deref())
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("teff bench: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_live(args: &LiveArgs, harness: Option<&HarnessSpec>) -> Result<bool, String> {
    use teff_core::bench_live;
    let mut opts = LiveOptions::try_from(args)?;
    let tasks = match args.fixtures.as_deref() {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir().map_err(|e| e.to_string())?
            .ancestors().map(|d| d.join("benchmarks/live/tasks"))
            .find(|d| d.is_dir()).ok_or("no benchmarks/live/tasks folder here or above")?,
    };
    opts.out = match &args.resume {
        Some(path) => path.with_extension("md"),
        None => bench_live::result_path(&tasks.parent().ok_or("tasks folder has no parent")?.join("results")),
    };
    // Read before the arms, so both sides get the same task set.
    let other = match harness {
        Some(spec) => {
            let mut set = bench_live::load_tasks(&tasks).map_err(|e| e.to_string())?;
            if let Some(limit) = opts.max_tasks { set.truncate(limit); }
            let revision = teff_core::bench_record::task_set_revision(&tasks).map_err(|e| e.to_string())?;
            Some((spec, set, revision))
        }
        None => None,
    };
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    let rows = runtime.block_on(bench_live::live_options(&tasks, &opts, |root| Ok((teff_core::session::prepare(root)?, None))))
        .map_err(|e| e.to_string())?;
    if !args.dry_run { println!("Measured on this task set: {} runs; results: {}", rows.len(), opts.out.display()); }
    let samples: Vec<Sample> = rows.iter().map(Sample::from).collect();
    let table = bench_summary::render(&samples);
    if !table.is_empty() { println!("{table}"); }
    if let Some((spec, set, revision)) = other {
        let projects = tasks.parent().ok_or("tasks folder has no parent")?.join("projects");
        let runs = opts.runs.unwrap_or(3);
        let samples = runtime.block_on(run_harness(spec, &set, &projects, runs, &ShellRunner));
        let results = opts.out.parent().ok_or("results file has no folder")?;
        report_harness(results, &spec.name, &revision, &set, &samples)?;
    }
    Ok(rows.iter().all(|row| row.success))
}

/// Prints the other harness's table and writes it to its own report.
fn report_harness(results: &Path, name: &str, revision: &str, tasks: &[LiveTask], samples: &[Sample]) -> Result<(), String> {
    // Unscored samples still render a row of n/a, so the test is on the samples.
    let table = if samples.iter().any(|s| s.scored) {
        bench_summary::render(samples)
    } else {
        format!("No run of {name} was scored.\n")
    };
    println!("{table}");
    let names: Vec<&str> = tasks.iter().map(|t| t.name.as_str()).collect();
    let text = format!("# Other harness: {name}\n\nTask set: {revision} ({} tasks: {})\n\n{table}", names.len(), names.join(", "));
    let path = harness_path(results, name);
    std::fs::create_dir_all(results).and_then(|()| std::fs::write(&path, text))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    println!("Other harness {name}: {} runs; results: {}", samples.len(), path.display());
    Ok(())
}

/// `<UTC date>-<name>.md` in `dir`, with `-2`, `-3`, ... when that name is taken.
fn harness_path(dir: &Path, name: &str) -> PathBuf {
    let file = teff_core::bench_live::result_filename();
    let stem = format!("{}-{name}", file.trim_end_matches(".md"));
    let first = dir.join(format!("{stem}.md"));
    if !first.exists() {
        return first;
    }
    (2..).map(|n| dir.join(format!("{stem}-{n}.md"))).find(|p| !p.exists()).expect("an unbounded range has a free name")
}

/// True when no fixture lost a string.
fn run_inner(fixtures: Option<&Path>) -> Result<bool, String> {
    let dir = match fixtures {
        Some(d) => d.to_path_buf(),
        None => find_fixtures()?,
    };
    let rows = bench::replay(&dir)?;
    println!("{}", bench::report(&rows));
    let lost = rows.iter().filter(|r| !r.lost.is_empty()).count();
    if lost > 0 {
        eprintln!("teff bench: {lost} fixtures lost expected strings");
    }
    Ok(lost == 0)
}

/// `benchmarks/replay` in the current folder or the nearest one above it.
fn find_fixtures() -> Result<PathBuf, String> {
    let cwd =
        std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
    cwd.ancestors()
        .map(|d| d.join("benchmarks").join("replay"))
        .find(|d| d.is_dir())
        .ok_or_else(|| "no benchmarks/replay folder here or above; pass --fixtures <dir>".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> LiveArgs {
        LiveArgs { fixtures: None, live: true, list_arms: false, yes: false, runs: None, allow_unpriced: false, arms: Vec::new(), dry_run: false, max_tasks: None, resume: None, harness: None }
    }

    #[test]
    fn live_options_apply_defaults_and_forward_controls() {
        let mut args = args();
        let defaults = LiveOptions::try_from(&args).unwrap();
        assert_eq!(defaults.runs, Some(3));
        assert!(!defaults.allow_unpriced);
        assert_eq!(defaults.arms, Arm::ALL);
        args.dry_run = true;
        args.yes = true;
        args.allow_unpriced = true;
        args.runs = Some(2);
        args.max_tasks = Some(3);
        args.arms = vec!["no-compression".into()];
        let opts = LiveOptions::try_from(&args).unwrap();
        assert!(opts.dry_run && opts.yes);
        assert!(opts.allow_unpriced);
        assert_eq!(opts.max_tasks, Some(3));
        assert_eq!(opts.runs, Some(2));
        assert_eq!(opts.arms, vec![Arm::NoCompression]);
        args.max_tasks = None;
        args.resume = Some("report.md".into());
        let opts = LiveOptions::try_from(&args).unwrap();
        assert_eq!(opts.resume, args.resume);
        args.arms.clear();
        args.runs = None;
        let opts = LiveOptions::try_from(&args).unwrap();
        assert!(opts.arms.is_empty() && opts.runs.is_none());
    }

    #[test]
    fn live_options_reject_bad_controls() {
        let mut args = args();
        args.arms = vec!["unknown".into()];
        assert!(LiveOptions::try_from(&args).is_err());
        args.arms.clear();
        args.max_tasks = Some(0);
        assert!(LiveOptions::try_from(&args).is_err());
        args.max_tasks = None;
        args.runs = Some(0);
        assert!(LiveOptions::try_from(&args).is_err());
        args.runs = None;
        args.max_tasks = Some(1);
        args.resume = Some("report.json".into());
        assert!(LiveOptions::try_from(&args).is_err());
    }

    #[test]
    fn clap_requires_live_and_rejects_conflicting_controls() {
        use clap::Parser;
        for flags in [vec!["--allow-unpriced"], vec!["--dry-run"], vec!["--max-tasks", "1"], vec!["--resume", "report.md"],
            vec!["--live", "--max-tasks", "0"], vec!["--live", "--runs", "0"],
            vec!["--live", "--resume", "report.md", "--max-tasks", "1"]] {
            assert!(crate::Cli::try_parse_from(["teff", "bench"].into_iter().chain(flags)).is_err());
        }
        assert!(crate::Cli::try_parse_from(["teff", "bench", "--live", "--dry-run", "--resume", "report.md"]).is_ok());
        assert!(crate::Cli::try_parse_from(["teff", "bench", "--live", "--allow-unpriced", "--dry-run"]).is_ok());
    }

    #[test]
    fn clap_output_arms_convert_to_live_options() {
        use clap::Parser;
        for (value, expected) in [("output", Arm::OUTPUT.to_vec()),
            ("baseline,keep-narration", vec![Arm::Baseline, Arm::KeepNarration]),
            ("judge-off,judge-remote", vec![Arm::JudgeOff, Arm::JudgeRemote])] {
            let cli = crate::Cli::try_parse_from(["teff", "bench", "--live", "--arms", value]).unwrap();
            let Some(crate::Command::Bench { arms, .. }) = cli.command else { panic!("bench command") };
            let mut args = args();
            args.arms = arms;
            assert_eq!(LiveOptions::try_from(&args).unwrap().arms, expected);
        }
        for arm in Arm::EVERY {
            assert!(crate::Cli::try_parse_from(["teff", "bench", "--live", "--arms", arm.id()]).is_ok());
        }
    }

    #[test]
    fn report_harness_says_when_no_run_was_scored() {
        let temp = tempfile::tempdir().unwrap();
        let sample = Sample {
            label: "x".into(), task: "tiny".into(), run: 1, scored: false, solved: false, cost_usd: 0.0,
            unpriced_calls: 1, turns: None, input: 0, output: 0, cache_read: 0, cache_write: 0, seconds: 0.0,
        };
        report_harness(temp.path(), "x", "rev", &[], &[sample]).unwrap();
        let written = std::fs::read_dir(temp.path()).unwrap().next().expect("a report").unwrap().path();
        let text = std::fs::read_to_string(written).unwrap();
        assert!(text.contains("No run of x was scored."), "{text}");
    }

    #[test]
    fn list_arms_needs_no_live_configuration_or_tasks() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from(["teff", "bench", "--list-arms"]).unwrap();
        assert!(matches!(cli.command, Some(crate::Command::Bench { list_arms: true, live: false, .. })));
        assert!(crate::Cli::try_parse_from(["teff", "bench", "--list-arms", "--live"]).is_err());
        let text = format!("{}\n{}", render_arm_table(), render_checklist());
        for name in ["Prompt", "Guardrails", "Memory", "Tool guidance", "Subagents", "Skills", "Scripts", "Plugins"] {
            assert!(text.contains(name), "missing {name}");
        }
        let mut args = args();
        args.live = false;
        args.list_arms = true;
        args.fixtures = Some(PathBuf::from("missing-list-arms-fixtures"));
        assert_eq!(run(args), ExitCode::SUCCESS);
    }
}
