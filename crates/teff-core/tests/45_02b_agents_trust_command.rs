//! `teff agents trust`: what the project's agent files widen, one question at a terminal, and a pin only after a yes.

use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;
use teff_core::agents::{trust, trust_cmd};
use teff_core::config::{Library, ProjectRef, TeffHome, TrustState};

/// A global folder and a project folder in one temporary folder.
struct Rig {
    _tmp: TempDir,
    project: ProjectRef,
    library: Library,
}

impl Rig {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (home_dir, project_dir) = (tmp.path().join("home"), tmp.path().join("project"));
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&project_dir).unwrap();
        let home = TeffHome::at(&home_dir);
        let project = teff_store::project::discover(&project_dir).unwrap();
        let library = Library::open(&home).unwrap();
        Rig { _tmp: tmp, project, library }
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.project.root.join(".teff").join("agents").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn state(&self) -> TrustState {
        trust::state(&self.library, &self.project).unwrap()
    }

    fn run(&self, io: &mut Script, status: bool) -> i32 {
        trust_cmd::run(io, &self.library, &self.project, status)
    }
}

/// An io that answers from a list and records what was asked and said.
struct Script {
    terminal: bool,
    answers: Vec<Option<String>>,
    asked: Vec<String>,
    said: Vec<String>,
}

impl Script {
    fn new(terminal: bool, answers: &[Option<&str>]) -> Self {
        Script {
            terminal,
            answers: answers.iter().rev().map(|a| a.map(str::to_string)).collect(),
            asked: Vec::new(),
            said: Vec::new(),
        }
    }

    fn text(&self) -> String {
        self.said.join("\n")
    }
}

impl trust_cmd::TrustIo for Script {
    fn is_terminal(&self) -> bool {
        self.terminal
    }

    fn ask(&mut self, question: &str) -> Option<String> {
        self.asked.push(question.to_string());
        self.answers.pop().flatten()
    }

    fn say(&mut self, line: &str) {
        self.said.push(line.to_string());
    }
}

fn needs_approval(rig: &Rig) -> bool {
    matches!(rig.state(), TrustState::NeedsApproval { .. })
}

#[test]
fn no_agent_files_says_nothing_to_trust() {
    let rig = Rig::new();
    let mut io = Script::new(true, &[]);
    assert_eq!(rig.run(&mut io, false), 0);
    assert!(io.text().contains("nothing to trust"), "{}", io.text());
    assert!(io.asked.is_empty(), "{:?}", io.asked);
}

#[test]
fn an_unpinned_file_lists_its_widening_keys() {
    let rig = Rig::new();
    rig.file("worker.fast.toml", "description = \"keeps\"\ntools = [\"read\"]\nwrite = [\"docs/**\"]\n");
    rig.file("explore.looker.toml", "description = \"only narrows\"\n");
    let mut io = Script::new(false, &[]);
    rig.run(&mut io, false);
    let line_of = |file: &str| io.said.iter().find(|l| l.contains(file)).unwrap_or_else(|| panic!("no line for {file}: {:?}", io.said)).clone();
    let wide = line_of("worker.fast.toml");
    assert!(wide.ends_with("worker.fast.toml: tools, write"), "{wide}");
    let narrow = line_of("explore.looker.toml");
    assert!(narrow.ends_with("explore.looker.toml: narrowing keys only"), "{narrow}");
}

#[test]
fn without_a_terminal_it_never_asks_or_writes() {
    let rig = Rig::new();
    rig.file("worker.fast.toml", "tools = [\"read\"]\n");
    let mut io = Script::new(false, &[Some("y")]);
    assert_eq!(rig.run(&mut io, false), 1);
    assert!(io.text().contains("in a terminal"), "{}", io.text());
    assert!(io.asked.is_empty(), "{:?}", io.asked);
    assert!(needs_approval(&rig), "{:?}", rig.state());
}

#[test]
fn status_prints_the_state_word() {
    let rig = Rig::new();
    rig.file("worker.fast.toml", "tools = [\"read\"]\n");
    let mut io = Script::new(true, &[Some("y")]);
    assert_eq!(rig.run(&mut io, true), 1);
    assert!(io.text().contains("needs-approval"), "{}", io.text());
    assert!(io.asked.is_empty(), "status never asks: {:?}", io.asked);
    assert!(needs_approval(&rig), "{:?}", rig.state());

    trust::approve(&rig.library, &rig.project).unwrap();
    let mut io = Script::new(true, &[]);
    assert_eq!(rig.run(&mut io, true), 0);
    assert!(io.text().contains("trusted"), "{}", io.text());
}

#[test]
fn a_scripted_yes_pins() {
    for answer in ["y", "yes", "YES", "Y"] {
        let rig = Rig::new();
        rig.file("worker.fast.toml", "tools = [\"read\"]\n");
        let mut io = Script::new(true, &[Some(answer)]);
        assert_eq!(rig.run(&mut io, false), 0, "{answer}: {}", io.text());
        assert_eq!(io.asked, ["Trust these agent files? [y/N]"], "{answer}");
        assert!(io.said.iter().any(|l| l == "trusted: the pin covers 1 file(s)"), "{answer}: {:?}", io.said);
        assert_eq!(rig.state(), TrustState::Trusted, "{answer}");
    }
}

#[test]
fn anything_but_yes_does_not_write() {
    for answer in [Some("n"), Some("no"), Some(""), Some("maybe"), None] {
        let rig = Rig::new();
        rig.file("worker.fast.toml", "tools = [\"read\"]\n");
        let mut io = Script::new(true, &[answer]);
        assert_eq!(rig.run(&mut io, false), 1, "{answer:?}");
        assert!(io.text().contains("not trusted"), "{answer:?}: {}", io.text());
        assert!(needs_approval(&rig), "{answer:?}: {:?}", rig.state());
    }
}
