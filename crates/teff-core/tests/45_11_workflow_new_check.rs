//! `teff workflow new` and `teff workflow check`: a file that extends a base, and every problem with file, line, key, found and accepted.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use teff_core::workflow::files_cmd::{self, Report};

/// A global folder and a project folder in one temporary folder.
struct Roots {
    _tmp: TempDir,
    home: PathBuf,
    project: PathBuf,
}

impl Roots {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (home, project) = (tmp.path().join("home"), tmp.path().join("project"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&project).unwrap();
        Roots { _tmp: tmp, home, project }
    }

    fn new_file(&self, name: &str, from: &str, global: bool) -> Report {
        files_cmd::new(name, from, global, &self.home, &self.project)
    }

    fn check(&self, file: Option<&Path>) -> Report {
        files_cmd::check(file, &self.home, &self.project)
    }

    fn local_path(&self, name: &str) -> PathBuf {
        self.project.join(".teff").join("workflows").join(format!("{name}.toml"))
    }

    fn put_local(&self, name: &str, text: &str) -> PathBuf {
        let path = self.local_path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

const NEXT_FAST: &str = "to use it: set preset = \"fast\" in workflow.toml, or choose it in /workflow";

#[test]
fn new_writes_the_two_lines() {
    let roots = Roots::new();
    let report = roots.new_file("fast", "standard", false);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    let path = roots.local_path("fast");
    assert_eq!(report.lines, [format!("wrote {}", path.display()), NEXT_FAST.to_string()]);
    assert_eq!(
        read(&path),
        "# fast: extends standard. A key set here replaces the base's value; `teff workflow show` lists every value and its layer.\nextends = \"standard\"\n"
    );
}

#[test]
fn new_refuses_an_existing_file_and_a_shipped_name() {
    let roots = Roots::new();
    assert_eq!(roots.new_file("fast", "classic", false).code, 0);
    let path = roots.local_path("fast");
    let first = read(&path);
    let again = roots.new_file("fast", "standard", false);
    assert_eq!(again.code, 1, "{:?}", again.lines);
    assert_eq!(again.lines, [format!("{} exists; pick another name or remove it", path.display())]);
    assert_eq!(read(&path), first, "an existing file is never overwritten");

    let shipped = roots.new_file("standard", "classic", false);
    assert_eq!(shipped.code, 1);
    assert_eq!(shipped.lines, ["standard is a shipped workflow; pick another name"]);

    let bad = roots.new_file("Bad_Name", "classic", false);
    assert_eq!(bad.code, 1);
    assert_eq!(bad.lines, ["Bad_Name: a workflow name is [a-z][a-z0-9-]{0,31}"]);
}

#[test]
fn new_refuses_an_unknown_base_with_the_known_names() {
    let roots = Roots::new();
    let report = roots.new_file("fast", "nope", false);
    assert_eq!(report.code, 1, "{:?}", report.lines);
    let text = report.lines.join("\n");
    assert!(text.contains("no workflow `nope`; known: "), "{text}");
    for shipped in ["classic", "standard", "solo", "strict", "docs"] {
        assert!(text.contains(shipped), "{shipped} missing: {text}");
    }
    assert!(!roots.local_path("fast").exists());
}

#[test]
fn new_global_writes_to_the_home() {
    let roots = Roots::new();
    let report = roots.new_file("mine", "classic", true);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    let path = roots.home.join("workflows").join("mine.toml");
    assert_eq!(report.lines.first(), Some(&format!("wrote {}", path.display())));
    assert!(read(&path).ends_with("extends = \"classic\"\n"));
    assert!(!roots.local_path("mine").exists(), "the project folder stays empty");
}

#[test]
fn check_names_file_line_key_found_accepted() {
    let roots = Roots::new();
    let path = roots.put_local("mine", "extends = \"classic\"\n[review]\nwhen = \"sometimes\"\n");
    let report = roots.check(Some(&path));
    assert_eq!(report.code, 1, "{:?}", report.lines);
    let line = report.lines.iter().find(|l| l.starts_with(&format!("{}:3: ", path.display()))).unwrap_or_else(|| panic!("{:?}", report.lines));
    assert!(line.contains("review.when: found \"sometimes\"; accepted "), "{line}");
    assert_eq!(report.lines.last().map(String::as_str), Some("1 problem(s) in 1 file(s)"), "{:?}", report.lines);
}

#[test]
fn check_with_no_files_says_nothing_to_check() {
    let roots = Roots::new();
    let report = roots.check(None);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    assert_eq!(report.lines, ["no workflow files; nothing to check"]);
}

#[test]
fn check_reports_a_stage_problem_with_the_header_line() {
    let roots = Roots::new();
    let text = "# my workflow\nextends = \"classic\"\n\n# stages\n\n\n[[stage]]\nid = \"check\"\nafter = \"work\"\nrun = \"npm test\"\n";
    let path = roots.put_local("staged", text);
    let report = roots.check(Some(&path));
    assert_eq!(report.code, 1, "{:?}", report.lines);
    let prefix = format!("{}:7: ", path.display());
    assert!(report.lines.iter().any(|l| l.starts_with(&prefix)), "no line starts with {prefix}: {:?}", report.lines);
    assert_eq!(report.lines.last().map(String::as_str), Some("1 problem(s) in 1 file(s)"), "{:?}", report.lines);
}

#[test]
fn check_of_a_good_file_says_ok_with_code_zero() {
    let roots = Roots::new();
    let path = roots.put_local("mine", "extends = \"classic\"\n[review]\nwhen = \"per_wave\"\n");
    let report = roots.check(Some(&path));
    assert_eq!(report.code, 0, "{:?}", report.lines);
    assert!(report.lines.contains(&format!("{}: ok", path.display())), "{:?}", report.lines);
    assert!(report.lines.iter().all(|l| !l.contains("problem(s)")), "{:?}", report.lines);
}

#[test]
fn check_of_a_missing_path_says_no_such_file() {
    let roots = Roots::new();
    let missing = roots.local_path("ghost");
    let report = roots.check(Some(&missing));
    assert_eq!(report.code, 1, "{:?}", report.lines);
    assert!(report.lines.contains(&format!("{}: no such file", missing.display())), "{:?}", report.lines);
}

#[test]
fn a_file_made_by_new_passes_check() {
    let roots = Roots::new();
    assert_eq!(roots.new_file("fast", "standard", false).code, 0);
    let path = roots.local_path("fast");
    let named = roots.check(Some(&path));
    assert_eq!(named.code, 0, "{:?}", named.lines);
    let all = roots.check(None);
    assert_eq!(all.code, 0, "{:?}", all.lines);
    assert!(all.lines.contains(&format!("{}: ok", path.display())), "{:?}", all.lines);
}
