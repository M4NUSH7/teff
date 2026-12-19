//! The slow dig ladder over git history for one path or symbol (24/06).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::archive::{out_dir_for, zip_token_for, zipper};
use crate::config::Settings;
use super::{MemoryError, Result};
use crate::git::runner::{Git, relative};

/// `RecallRow.source_ref` prefixes (S4); 24/10 adds rows with `archive:`.
pub const SOURCE_REFS: [&str; 9] = [
    "dec:", "turn:", "commit:", "adr:", "learn:", "run:", "msg:", "md:", "archive:",
];

/// One rung of the ladder, run in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The archived zips of this project, before any git step (24/10)
    Archive,
    /// `git log --grep`
    Grep,
    /// `git log -S`
    Pickaxe,
    /// `git log -G`
    Regex,
    /// `git log -L <fn>:<file>`
    LineLog,
    /// `git log --follow`
    Follow,
    /// `git blame`
    Blame,
}

/// What one step printed (at most 20 lines).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepResult {
    pub step: Step,
    pub lines: Vec<String>,
}

// [SOT:mem:dig] S4: the ordered, bounded git history ladder for a path or symbol.
pub struct Ladder {
    pub root: PathBuf,
    /// The project's archive folder when it has one; adds the first step.
    pub archive: Option<PathBuf>,
    /// The project library the archive folder belongs to; empty when unknown (zips are then named by file name).
    pub library: PathBuf,
}

/// The archive folder `settings` name when it exists.
fn archive_dir(root: &Path, library: &Path, settings: &Settings) -> Option<PathBuf> {
    let dir = out_dir_for(root, library, &settings.config.memory.archive.out);
    dir.is_dir().then_some(dir)
}

/// The project's library folder and settings; any failure to resolve them means no archive step.
fn archive_for(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let home = teff_store::TeffHome::resolve().ok()?;
    // A missing library has no archive: opening it here would create it.
    if !home.library().is_dir() {
        return None;
    }
    let project = teff_store::project::discover(root).ok()?;
    let shelf = teff_store::Library::open(&home).ok()?;
    let row = shelf.get(&project.id).ok()??;
    if !row.path.is_dir() {
        return None;
    }
    let library = teff_store::StorePaths::at(row.path.join(".teff").join("state"))
        .state()
        .to_path_buf();
    let settings = crate::config::load_with_sources(&home, &project, &shelf, root).ok()?.0;
    archive_dir(root, &library, &settings).map(|dir| (dir, library))
}

/// Archived entries whose name or text holds `needle`: `archive:<zip>!<entry> <first matching line>`, at most 20.
fn archive_lines(dir: &Path, library: &Path, needle: &str) -> Vec<String> {
    let started = Instant::now();
    let needle = needle.to_lowercase();
    let mut zips: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension().is_some_and(|x| x == "zip")
                && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("memory-"))
        })
        .collect();
    zips.sort();
    zips.reverse();
    let mut lines = Vec::new();
    for zip in zips {
        let token = if library.as_os_str().is_empty() {
            zip.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            zip_token_for(library, &zip)
        };
        for name in zipper::names(&zip).unwrap_or_default() {
            if lines.len() >= 20 || started.elapsed() > Duration::from_secs(3) {
                return lines;
            }
            if name.starts_with("db/") {
                continue;
            }
            let found = if name.to_lowercase().contains(&needle) {
                Some(String::new())
            } else {
                zipper::read(&zip, &name, 256 * 1024).ok().and_then(|text| {
                    text.lines()
                        .find(|l| l.to_lowercase().contains(&needle))
                        .map(|l| l.trim().chars().take(120).collect())
                })
            };
            if let Some(line) = found {
                lines.push(format!("archive:{token}!{name} {line}").trim_end().to_string());
            }
        }
    }
    lines
}

impl Ladder {
    /// A ladder whose archive step reads the folder `settings` name for the project library `library`.
    pub fn with_settings(root: PathBuf, library: &Path, settings: &Settings) -> Self {
        let archive = archive_dir(&root, library, settings);
        Ladder { root, archive, library: library.to_path_buf() }
    }

    pub fn new(root: PathBuf) -> Self {
        let (archive, library) = archive_for(&root).map_or((None, PathBuf::new()), |(dir, library)| (Some(dir), library));
        Ladder { root, archive, library }
    }

    /// Runs every step for `target` (a path or a symbol) through the harness git runner.
    pub fn run(
        &self,
        target: &str,
        since: Option<&str>,
        grep: Option<&str>,
    ) -> Result<Vec<StepResult>> {
        if target.is_empty() || target.chars().any(char::is_control) {
            return Err(MemoryError::Invalid("dig needs a path or symbol".into()));
        }
        let (symbol, mut path) = match target.rsplit_once(':') {
            Some((symbol, path)) if relative(path) && self.root.join(path).is_file() => {
                (Some(symbol), Some(path.to_string()))
            }
            _ if relative(target) && self.root.join(target).is_file() => {
                (None, Some(target.to_string()))
            }
            _ => (Some(target), None),
        };
        let since = format!("--since={}", since.unwrap_or("1970-01-01"));
        let needle = symbol.unwrap_or(target);
        let mut results = Vec::new();
        if let Some(dir) = &self.archive {
            results.push(StepResult { step: Step::Archive, lines: archive_lines(dir, &self.library, needle) });
        }
        for step in [
            Step::Grep,
            Step::Pickaxe,
            Step::Regex,
            Step::LineLog,
            Step::Follow,
            Step::Blame,
        ] {
            let filter = match step {
                Step::Grep => format!("--grep={}", grep.unwrap_or(target)),
                Step::Pickaxe => format!("-S{needle}"),
                Step::Regex => format!("-G{needle}"),
                _ => String::new(),
            };
            let mut args = vec![
                "log",
                "--no-ext-diff",
                "--no-textconv",
                "-n20",
                "--format=%h %cs %s",
            ];
            let range;
            match step {
                Step::Archive => continue,
                Step::Grep | Step::Pickaxe | Step::Regex => {
                    args.extend(["--name-only", &since, &filter, "--"]);
                    if let Some(path) = &path {
                        args.push(path);
                    }
                }
                Step::LineLog | Step::Follow | Step::Blame => {
                    let Some(file) = &path else {
                        results.push(StepResult {
                            step,
                            lines: vec!["unavailable: no file found for symbol".into()],
                        });
                        continue;
                    };
                    let count = std::fs::read_to_string(self.root.join(file))
                        .map(|s| s.lines().count().clamp(1, 20))
                        .unwrap_or(20);
                    range = if step == Step::LineLog {
                        symbol.map_or_else(
                            || format!("1,{count}:{file}"),
                            |symbol| format!(":{symbol}:{file}"),
                        )
                    } else {
                        format!("1,{count}")
                    };
                    match step {
                        Step::LineLog => args.extend([&since, "-L", &range]),
                        Step::Follow => {
                            args.extend(["--name-only", &since, "--follow", "--", file])
                        }
                        Step::Blame => args = vec!["blame", "-L", &range, "--", file],
                        _ => unreachable!(),
                    }
                }
            }
            let output = git_output(&self.root, &args);
            if path.is_none()
                && matches!(step, Step::Pickaxe | Step::Regex)
                && let Ok(output) = &output
            {
                path = output
                    .lines()
                    .find(|line| relative(line) && self.root.join(line).is_file())
                    .map(str::to_string);
            }
            let lines = match output {
                Ok(output) => output.lines().take(20).map(str::to_string).collect(),
                Err(error) => vec![format!("error: {error}")],
            };
            results.push(StepResult { step, lines });
        }
        Ok(results)
    }
}

pub(crate) fn git_output(root: &Path, args: &[&str]) -> Result<String> {
    let root = root.to_path_buf();
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("memory-git".into())
        .spawn(move || {
            let output = (|| {
                let project = teff_store::project::discover(&root)?;
                let git = Git::open(&root, &project)
                    .ok_or_else(|| MemoryError::Invalid("not a git repository".into()))?;
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| MemoryError::Invalid(e.to_string()))?;
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                runtime
                    .block_on(git.run(&args))
                    .map_err(|e| MemoryError::Invalid(e.to_string()))
            })();
            let _ = send.send(output);
        })
        .map_err(|e| MemoryError::Invalid(e.to_string()))?;
    receive
        .recv_timeout(Duration::from_secs(65))
        .map_err(|e| MemoryError::Invalid(format!("git worker: {e}")))?
}
