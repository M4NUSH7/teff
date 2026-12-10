//! `teff skills trust`, and the two launch hooks for project skills that wait for trust.

use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::ExitCode;

use clap::Subcommand;
use teff_core::session::{self, Prepared};
use teff_core::skills::{Skill, Skills, trust_skill};

#[derive(Subcommand)]
pub enum SkillsCommand {
    /// Pin project skills as trusted (no argument lists the ones waiting)
    Trust {
        /// Trust every skill waiting
        #[arg(long, conflicts_with = "name")]
        all: bool,
        /// Trust this skill only
        name: Option<String>,
    },
}

pub fn run(cmd: SkillsCommand) -> ExitCode {
    let SkillsCommand::Trust { all, name } = cmd;
    match trust(all, name.as_deref()) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teff skills: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The project at `dir` and its project skills that are not pinned.
fn waiting(dir: &Path) -> Result<(Prepared, Vec<Skill>), String> {
    let prepared = session::prepare(dir).map_err(|e| e.to_string())?;
    let (skills, _) = Skills::load_pinned(&prepared.home, &prepared.project.root, &[], &prepared.library, &prepared.project.id);
    let awaiting = skills.awaiting().cloned().collect();
    Ok((prepared, awaiting))
}

fn trust(all: bool, name: Option<&str>) -> Result<Vec<String>, String> {
    let dir = std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
    let (prepared, awaiting) = waiting(&dir)?;
    let chosen: Vec<&Skill> = match (all, name) {
        (_, Some(name)) => match awaiting.iter().find(|s| s.name == name) {
            Some(skill) => vec![skill],
            None => return Err(format!("no project skill `{name}` is waiting for trust")),
        },
        (true, None) => awaiting.iter().collect(),
        (false, None) => {
            let mut lines: Vec<String> = awaiting.iter().map(|s| format!("awaiting trust  {}  {}", s.name, s.dir.display())).collect();
            lines.push(if awaiting.is_empty() { "no project skills are waiting for trust".into() } else { "run `teff skills trust --all` or `teff skills trust NAME`".into() });
            return Ok(lines);
        }
    };
    let mut lines = Vec::new();
    for skill in chosen {
        trust_skill(&prepared.library, &prepared.project, skill)?;
        lines.push(format!("trusted {}", skill.name));
    }
    if lines.is_empty() {
        lines.push("no project skills are waiting for trust".into());
    }
    Ok(lines)
}

/// Before the TUI: one prompt listing the skills waiting (accept all, review each, skip) and pins the accepted.
pub fn prompt_untrusted(dir: &Path) {
    let Ok((prepared, awaiting)) = waiting(dir) else { return };
    if awaiting.is_empty() {
        return;
    }
    let stdin = io::stdin();
    let Ok(accepted) = prompt_with(&mut io::stdout(), &mut stdin.lock(), &awaiting) else { return };
    for i in accepted {
        if let Err(e) = trust_skill(&prepared.library, &prepared.project, &awaiting[i]) {
            eprintln!("warning  cannot pin skill {}: {e}", awaiting[i].name);
        }
    }
}

/// Headless: one warning line naming how many project skills are skipped.
pub fn warn_untrusted(dir: &Path) {
    if let Ok((_, awaiting)) = waiting(dir)
        && !awaiting.is_empty()
    {
        eprintln!("warning  {} project skills are not trusted and were skipped; run `teff skills trust`", awaiting.len());
    }
}

/// Indexes of the skills the user accepts. Anything but `a` or `r` skips, and so does a closed input.
fn prompt_with(out: &mut dyn Write, input: &mut dyn BufRead, skills: &[Skill]) -> io::Result<Vec<usize>> {
    writeln!(out, "this project has skills that need your trust before they load:")?;
    for s in skills {
        writeln!(out, "  {}  {}", s.name, s.dir.display())?;
    }
    write!(out, "[a] trust all  [r] review each  [s] skip: ")?;
    out.flush()?;
    match read_answer(input)?.as_str() {
        "a" => Ok((0..skills.len()).collect()),
        "r" => {
            let mut accepted = Vec::new();
            for (i, s) in skills.iter().enumerate() {
                writeln!(out, "{}: {}", s.name, s.description)?;
                write!(out, "trust it? [y/N] ")?;
                out.flush()?;
                if read_answer(input)? == "y" {
                    accepted.push(i);
                }
            }
            Ok(accepted)
        }
        _ => Ok(Vec::new()),
    }
}

fn read_answer(input: &mut dyn BufRead) -> io::Result<String> {
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(answer.trim().to_ascii_lowercase())
}
