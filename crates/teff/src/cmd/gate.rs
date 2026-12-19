//! `teff gate export` (answers with known outcomes as fine-tuning data) and
//! `teff gate calibrate` (the unsure band from the user's own settled answers).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;
use serde_json::json;
use teff_core::config::{self, Target, TeffHome};
use teff_core::gate::view::{self, MIN_SETTLED, OUTCOME_USES, Settled};
use teff_store::{Db, Library, ProjectRef};

#[derive(Subcommand)]
pub enum GateCommand {
    /// Write answers with known outcomes as fine-tuning data, one CSV per question
    Export {
        /// A registered project's name or id; the current project when left out
        #[arg(long)]
        project: Option<String>,
        /// Output folder (default: library/<project>/gate-export/)
        #[arg(long)]
        out: Option<PathBuf>,
        /// One JSONL file instead of a CSV file per question
        #[arg(long)]
        jsonl: bool,
    },
    /// Suggest the judge's unsure band from your settled answers
    Calibrate {
        /// A registered project's name or id; the current project when left out
        #[arg(long)]
        project: Option<String>,
        /// The share of confident answers that must agree with the outcome
        #[arg(long, default_value_t = 0.95)]
        target: f64,
        /// Save the suggested band to the user file or the project file
        #[arg(long, value_parser = ["user", "project"])]
        apply: Option<String>,
    },
}

pub fn run(cmd: GateCommand) -> ExitCode {
    let result = TeffHome::resolve()
        .map_err(|e| e.to_string())
        .and_then(|home| {
            let dir = std::env::current_dir().map_err(|e| e.to_string())?;
            match cmd {
                GateCommand::Export { project, out, jsonl } => {
                    export(&home, &dir, project.as_deref(), out.as_deref(), jsonl)
                }
                GateCommand::Calibrate { project, target, apply } => {
                    calibrate(&home, &dir, project.as_deref(), target, apply.as_deref())
                }
            }
        });
    match result {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error  {e}");
            ExitCode::FAILURE
        }
    }
}

/// One question's rows, ready to write.
struct Group<'a> {
    use_no: i64,
    question: &'a str,
    rows: Vec<&'a Settled>,
}

/// The registered project, its library and its database; an error when it has no sessions.
fn open_project(
    home: &TeffHome,
    dir: &Path,
    project: Option<&str>,
) -> Result<(Library, teff_store::ProjectRow, Db), String> {
    let library = Library::open(home).map_err(|e| e.to_string())?;
    let row = match project {
        Some(name) => library
            .get(name)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("no project named {name}"))?,
        None => {
            let found = teff_store::project::discover(dir).map_err(|e| e.to_string())?;
            library
                .get(&found.id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("{} has no recorded sessions", found.name))?
        }
    };
    let db_path = teff_store::StorePaths::at(row.path.join(".teff").join("state")).memory_db();
    if !db_path.is_file() {
        return Err(format!("{} has no recorded sessions", row.name));
    }
    let db = Db::open(&db_path).map_err(|e| e.to_string())?;
    Ok((library, row, db))
}

/// Writes the files and returns the lines to print.
pub fn export(
    home: &TeffHome,
    dir: &Path,
    project: Option<&str>,
    out: Option<&Path>,
    jsonl: bool,
) -> Result<Vec<String>, String> {
    let (library, row, db) = open_project(home, dir, project)?;
    let found = view::answers(&db, None).map_err(|e| e.to_string())?;

    let mut abstained = 0;
    let mut single_label = 0;
    let mut by_question: BTreeMap<(i64, &str), Vec<&Settled>> = BTreeMap::new();
    for s in &found.settled {
        if s.p.is_none() {
            abstained += 1;
        } else if OUTCOME_USES.contains(&s.use_no) {
            by_question
                .entry((s.use_no, s.question.as_str()))
                .or_default()
                .push(s);
        }
    }
    let mut groups = Vec::new();
    for ((use_no, question), rows) in by_question {
        if rows.iter().map(|s| s.truth).collect::<BTreeSet<_>>().len() < 2 {
            single_label += rows.len();
        } else {
            groups.push(Group {
                use_no,
                question,
                rows,
            });
        }
    }

    let mut lines = Vec::new();
    if !groups.is_empty() {
        let out = out.map_or_else(
            || library.folder(&row).join("gate-export"),
            Path::to_path_buf,
        );
        std::fs::create_dir_all(&out)
            .map_err(|e| format!("cannot create {}: {e}", out.display()))?;
        let written = if jsonl {
            write_jsonl(&out, &groups)?
        } else {
            write_csv(&out, &groups)?
        };
        lines.extend(
            written
                .into_iter()
                .map(|(path, rows)| format!("wrote  {}  {rows} rows", path.display())),
        );
    } else {
        lines.push("nothing to export".into());
    }
    lines.push(format!(
        "skipped  {} no outcome, {abstained} abstain band, {single_label} single label",
        found.no_outcome
    ));
    Ok(lines)
}

/// [SOT:judge:calibrate] Prints the current and suggested unsure band; `apply` (`user` or `project`) saves it.
pub fn calibrate(
    home: &TeffHome,
    dir: &Path,
    project: Option<&str>,
    target: f64,
    apply: Option<&str>,
) -> Result<Vec<String>, String> {
    if !(0.0..=1.0).contains(&target) {
        return Err("--target must be between 0 and 1".into());
    }
    let (library, row, db) = open_project(home, dir, project)?;
    let found = view::answers(&db, None).map_err(|e| e.to_string())?;
    let suggested = match view::suggest(&found.settled, target) {
        Ok(suggested) => suggested,
        Err(n) => return Ok(vec![format!("not enough settled answers ({n} of {MIN_SETTLED} needed)")]),
    };
    let root = row.path.clone();
    let pref = ProjectRef { id: row.id.clone(), name: row.name.clone(), is_git: root.join(".git").exists(), root };
    let launch = if dir.starts_with(&pref.root) { dir.to_path_buf() } else { pref.root.clone() };
    let (settings, _) = config::load_with_sources(home, &pref, &library, &launch).map_err(|e| e.to_string())?;
    let judge = &settings.config.judge;
    let (band, _) = teff_core::judge_remote::unsure_band(judge.unsure_low, judge.unsure_high);
    let (cur_low, cur_high) = (f64::from(band.0), f64::from(band.1));
    let (low, high) = (suggested.low.unwrap_or(cur_low), suggested.high.unwrap_or(cur_high));
    let share = |low: f64, high: f64| {
        view::unsure_share(&found.settled, low, high).map_or_else(|| "-".to_string(), |s| format!("{:.0}%", s * 100.0))
    };
    let mut per_use: BTreeMap<i64, usize> = BTreeMap::new();
    for s in found.settled.iter().filter(|s| s.first_p.is_some()) {
        *per_use.entry(s.use_no).or_default() += 1;
    }
    let counts = per_use.iter().map(|(u, n)| format!("use {u}: {n}")).collect::<Vec<_>>().join(", ");
    let mut lines = vec![
        format!("current band    {cur_low:.2}-{cur_high:.2}"),
        format!("suggested band  {low:.2}-{high:.2}   (target {target:.2})"),
        format!("settled answers {counts}"),
        format!(
            "sent to the reviewer  now {}, suggested {}",
            share(cur_low, cur_high),
            share(low, high)
        ),
    ];
    match apply {
        Some(place) => {
            // [SOT:judge:calibrate] A reversed or equal band is refused before any write; both keys land or neither does.
            if low >= high {
                return Err(format!(
                    "not applied: the band {low:.2}-{high:.2} has low at or above high; nothing was written; next: run teff gate calibrate without --apply to see a usable band"
                ));
            }
            let target = if place == "project" { Target::Project } else { Target::Global };
            let file = match target {
                Target::Global => home.root().join("config.toml"),
                Target::Project => pref.root.join(".teff").join("config.toml"),
            };
            let before = std::fs::read(&file).ok();
            let written = config::set(home, &pref, "judge.unsure_low", &format!("{low:.2}"), target)
                .and_then(|_| config::set(home, &pref, "judge.unsure_high", &format!("{high:.2}"), target));
            if let Err(e) = written {
                match before {
                    Some(bytes) => drop(std::fs::write(&file, bytes)),
                    None => drop(std::fs::remove_file(&file)),
                }
                return Err(e.to_string());
            }
            lines.push(format!("Set the unsure band to {low:.2}-{high:.2} (saved to {place})"));
        }
        None => lines.push("change with: teff gate calibrate --apply user  (or project)".into()),
    }
    Ok(lines)
}

fn label(truth: bool) -> &'static str {
    if truth { "true" } else { "false" }
}

fn write_jsonl(out: &Path, groups: &[Group<'_>]) -> Result<Vec<(PathBuf, usize)>, String> {
    let mut text = String::new();
    let mut count = 0;
    for g in groups {
        for s in &g.rows {
            let row = json!({
                "state": s.card,
                "questions": {"q": {"type": "noul", "instructions": g.question}},
                "expected": {"q": label(s.truth)},
            });
            text.push_str(&row.to_string());
            text.push('\n');
            count += 1;
        }
    }
    let path = out.join("gate.jsonl");
    std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(vec![(path, count)])
}

fn write_csv(out: &Path, groups: &[Group<'_>]) -> Result<Vec<(PathBuf, usize)>, String> {
    let mut written = Vec::new();
    let mut names = BTreeSet::new();
    let mut readme = String::from(
        "Gate export. One file per question; nothing was uploaded.\n",
    );
    for g in groups {
        let base = format!("gate-u{}-{}", g.use_no, slug(g.question));
        let mut name = format!("{base}.csv");
        for n in 2.. {
            if names.insert(name.clone()) {
                break;
            }
            name = format!("{base}-{n}.csv");
        }
        let mut text = String::from("text,label\r\n");
        for s in &g.rows {
            text.push_str(&format!("{},{}\r\n", csv_field(&s.card), label(s.truth)));
        }
        let path = out.join(&name);
        std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        readme.push_str(&format!(
            "\n{name}\n  question: {}\n  data: {name}  text column: text  label column: label  instructions: \"{}\"\n",
            g.question.replace(['\r', '\n'], " "),
            g.question.replace(['\r', '\n'], " ").replace('\\', "\\\\").replace('"', "\\\"")
        ));
        written.push((path, g.rows.len()));
    }
    let path = out.join("README.txt");
    std::fs::write(&path, readme).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(written)
}

/// RFC 4180: quoted when it holds a comma, a quote or a line break; quotes doubled.
fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// Lowercase letters and digits of the question, runs of anything else as one `-`, 40 at most.
fn slug(question: &str) -> String {
    let mut out = String::new();
    for c in question.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(40);
    let slug = out.trim_end_matches('-');
    if slug.is_empty() {
        "question".into()
    } else {
        slug.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A project with 30 remote answers at P 0.55, all settled true: the suggested high is 0.50, no low is suggested.
    fn project(root: &Path) -> (TeffHome, PathBuf) {
        let home = TeffHome::at(root);
        home.ensure().expect("ensure home");
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
        let library = Library::open(&home).expect("library");
        library
            .touch(&ProjectRef { id: "abcdef12".into(), name: "proj".into(), root: repo.clone(), is_git: true })
            .expect("touch");
        let folder = repo.join(".teff").join("state");
        let db = Db::open(&teff_store::memory_db(&folder)).expect("db");
        db.write(|tx| {
            tx.execute(
                "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s','orchestrator','auto','efficient',0,0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,behaviour,hard,soft,missing,conflicts,evidence_refs,outcome,created_at)
                 VALUES ('d','s',1,'T','plan',1,'yes',0.9,'proceed','[]','[]','[]','[]','[]','success',1)",
                [],
            )?;
            for n in 0..30_i64 {
                tx.execute(
                    "INSERT INTO judge_answers (id,session_id,use_no,card_sha,card,question,kind,options,probabilities,decoded,checkpoint,cached,gate_decision_id,created_at,judge,first_probabilities)
                     VALUES (?1,'s',2,'sha','card','q','noul','[]','[0.5]','\"unknown\"','ck',0,'d',?2,'remote','[0.55]')",
                    rusqlite::params![format!("a{n}"), n],
                )?;
            }
            Ok(())
        })
        .expect("seed");
        (home, repo)
    }

    #[test]
    fn apply_refuses_a_band_whose_low_is_not_below_its_high_and_writes_nothing() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (home, repo) = project(tmp.path());
        // The current low 0.60 stays (no low is suggested) while the suggested high is 0.50.
        std::fs::write(home.root().join("config.toml"), "[judge]
unsure_low = 0.6
").expect("config");
        let before = std::fs::read_to_string(home.root().join("config.toml")).expect("read");
        let shown = calibrate(&home, &repo, Some("proj"), 0.95, None).expect("preview");
        assert!(shown.iter().any(|l| l.starts_with("suggested band  0.60-0.50")), "{shown:?}");
        let refused = calibrate(&home, &repo, Some("proj"), 0.95, Some("user")).expect_err("refused");
        assert!(refused.contains("low at or above high") && refused.contains("nothing was written"), "{refused}");
        assert_eq!(std::fs::read_to_string(home.root().join("config.toml")).expect("read"), before);
        assert!(!repo.join(".teff").join("config.toml").exists());
    }
}
