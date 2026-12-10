use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::Duration,
};

use teff_core::{
    config::Checks,
    security::{SecurityConfig, SecurityReport, Spawn, ToolState, scan_changed, tool_path},
    srule::Severity,
};

/// A fake process seam: which tools are "installed" and what each one prints.
#[derive(Default)]
struct Fake {
    tools: Vec<&'static str>,
    replies: HashMap<&'static str, (i32, String)>,
    calls: Mutex<Vec<(String, Vec<String>)>>,
}

impl Fake {
    fn with(tool: &'static str, code: i32, output: &str) -> Fake {
        Fake {
            tools: vec![tool],
            replies: HashMap::from([(tool, (code, output.to_owned()))]),
            calls: Mutex::default(),
        }
    }

    fn calls_to(&self, tool: &str) -> Vec<Vec<String>> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .filter(|c| c.0 == tool)
            .map(|c| c.1.clone())
            .collect()
    }
}

impl Spawn for Fake {
    fn run(
        &self,
        program: &Path,
        args: &[String],
        _: &Path,
        _: Duration,
    ) -> Result<(i32, String), String> {
        let tool = program.file_stem().unwrap().to_string_lossy().into_owned();
        self.calls
            .lock()
            .unwrap()
            .push((tool.clone(), args.to_vec()));
        self.replies
            .get(tool.as_str())
            .cloned()
            .ok_or_else(|| "no canned reply".to_owned())
    }

    fn find(&self, tool: &str) -> Option<PathBuf> {
        self.tools
            .contains(&tool)
            .then(|| PathBuf::from(format!("/fake/{tool}")))
    }
}

fn offline() -> SecurityConfig {
    SecurityConfig {
        external: false,
        ..SecurityConfig::default()
    }
}

fn files(dir: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn names(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|p| (*p).to_owned()).collect()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn state(report: &SecurityReport, tool: &str) -> ToolState {
    report
        .tools
        .iter()
        .find(|t| t.tool == tool)
        .unwrap_or_else(|| panic!("{tool} not reported"))
        .state
        .clone()
}

fn lines_of(report: &SecurityReport, rule: &str) -> Vec<u32> {
    report
        .findings
        .iter()
        .filter(|f| f.rule_id == rule)
        .map(|f| f.line)
        .collect()
}

#[test]
fn only_findings_new_against_head_are_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    files(
        root,
        &[("a.py", "eval(x)\n"), ("old.py", "eval(x)\nprint(1)\n")],
    );
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "base"]);
    files(
        root,
        &[
            ("a.py", "eval(x)\neval(x)\n"),
            ("old.py", "eval(x)\nprint(2)\n"),
            ("new.py", "eval(a)\neval(b)\n"),
        ],
    );
    let changed = names(&["a.py", "old.py", "new.py"]);
    let report = scan_changed(root, &changed, &offline(), &Fake::default());
    let found: Vec<_> = report
        .findings
        .iter()
        .map(|f| (f.path.as_str(), f.line))
        .collect();
    assert_eq!(found, [("a.py", 2), ("new.py", 1), ("new.py", 2)]);
}

#[test]
fn without_a_repository_every_finding_is_new() {
    let tmp = tempfile::tempdir().unwrap();
    files(tmp.path(), &[("a.py", "eval(x)\neval(x)\n")]);
    let report = scan_changed(tmp.path(), &names(&["a.py"]), &offline(), &Fake::default());
    assert_eq!(lines_of(&report, "py-eval-exec"), [1, 2]);
}

#[test]
fn scope_skips_missing_unsupported_unsafe_and_oversized_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let big = format!("{}\neval(x)\n", "#".repeat(1024 * 1024));
    files(
        tmp.path(),
        &[
            ("notes.txt", "eval(x)\n"),
            (".env", "eval(x)\n"),
            ("big.py", &big),
            ("ok.py", "eval(x)\n"),
        ],
    );
    let changed = names(&[
        "notes.txt",
        ".env",
        "big.py",
        "gone.py",
        "../ok.py",
        "-ok.py",
        "ok.py",
    ]);
    let report = scan_changed(tmp.path(), &changed, &offline(), &Fake::default());
    let paths: Vec<_> = report.findings.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["ok.py"]);
}

#[test]
fn disable_removes_a_rule_and_defaults_load_from_an_old_workflow() {
    let tmp = tempfile::tempdir().unwrap();
    files(tmp.path(), &[("a.py", "eval(x)\n")]);
    let changed = names(&["a.py"]);
    let on = scan_changed(tmp.path(), &changed, &offline(), &Fake::default());
    assert_eq!(lines_of(&on, "py-eval-exec"), [1]);
    let off = SecurityConfig {
        disable: vec!["py-eval-exec".into()],
        ..offline()
    };
    let report = scan_changed(tmp.path(), &changed, &off, &Fake::default());
    assert!(report.findings.is_empty());

    let old: Checks = serde_json::from_str(r#"{"typecheck":"cargo check"}"#).unwrap();
    assert!(old.security.enabled && old.security.external);
    assert!(old.security.disable.is_empty() && old.security.opengrep_rules.is_empty());
    let set: Checks =
        serde_json::from_str(r#"{"security":{"disable":["rs-unsafe-block"],"external":false}}"#)
            .unwrap();
    assert!(set.security.enabled && !set.security.external);
    let cfg = SecurityConfig::from_checks(&set, None, false);
    assert_eq!(cfg.disable, ["rs-unsafe-block"]);
}

#[test]
fn user_rules_replace_a_pack_rule_with_the_same_id() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = (tmp.path().join("home"), tmp.path().join("proj"));
    let rule = "id = 'py-eval-exec'\nlanguage = 'python'\nseverity = 'info'\nmessage = 'mine'\n[rule]\npattern = 'eval($X)'\n";
    files(&home, &[("rules/mine.toml", rule)]);
    files(&project, &[("a.py", "eval(x)\n")]);
    let cfg = SecurityConfig {
        home: Some(home),
        ..offline()
    };
    let report = scan_changed(&project, &names(&["a.py"]), &cfg, &Fake::default());
    assert_eq!(report.findings.len(), 1);
    let found = &report.findings[0];
    assert_eq!((found.message.as_str(), found.severity), ("mine", Severity::Info));
}

#[test]
fn gitleaks_findings_carry_rule_file_and_line_but_never_the_secret() {
    let tmp = tempfile::tempdir().unwrap();
    files(tmp.path(), &[("app.env", "TOKEN=SUPERSECRETVALUE123\n")]);
    let leak = r#"[{"RuleID":"generic-api-key","StartLine":3,"Secret":"SUPERSECRETVALUE123","Match":"TOKEN=SUPERSECRETVALUE123","File":"app.env"}]"#;
    let fake = Fake::with("gitleaks", 0, leak);
    let cfg = SecurityConfig::default();
    let report = scan_changed(tmp.path(), &names(&["app.env"]), &cfg, &fake);
    assert_eq!(report.findings.len(), 1);
    let f = &report.findings[0];
    assert_eq!(f.rule_id, "gitleaks:generic-api-key");
    assert_eq!((f.severity, f.path.as_str(), f.line), (Severity::Error, "app.env", 3));
    let shown = format!("{report:?} {:?} {:?}", report.gate_findings(), report.notes());
    assert!(!shown.contains("SUPERSECRETVALUE123"), "{shown}");
    assert_eq!(state(&report, "gitleaks"), ToolState::Used);
    let calls = fake.calls_to("gitleaks");
    assert_eq!(calls.len(), 1);
    assert!(calls[0].windows(2).any(|w| w == ["--source", "app.env"]));
    assert_eq!(state(&report, "opengrep"), ToolState::NotApplicable);
    assert_eq!(state(&report, "cargo-audit"), ToolState::NotApplicable);
    assert_eq!(state(&report, "osv-scanner"), ToolState::NotApplicable);
}

#[test]
fn gitleaks_skips_a_secret_that_the_head_version_already_holds() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    files(root, &[("app.env", "TOKEN=SUPERSECRETVALUE123\n")]);
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "base"]);
    files(root, &[("app.env", "TOKEN=SUPERSECRETVALUE123\nOTHER=1\n")]);
    let leak = r#"[{"RuleID":"generic-api-key","StartLine":1,"Secret":"SUPERSECRETVALUE123"}]"#;
    let fake = Fake::with("gitleaks", 0, leak);
    let report = scan_changed(root, &names(&["app.env"]), &SecurityConfig::default(), &fake);
    assert!(report.findings.is_empty());
}

#[test]
fn a_failing_or_unreadable_tool_is_noted_and_never_changes_findings() {
    let tmp = tempfile::tempdir().unwrap();
    files(tmp.path(), &[("app.env", "A=1\n")]);
    let changed = names(&["app.env"]);
    let cfg = SecurityConfig::default();
    let report = scan_changed(tmp.path(), &changed, &cfg, &Fake::with("gitleaks", 2, ""));
    assert_eq!(
        state(&report, "gitleaks"),
        ToolState::Failed("exit code 2".into())
    );
    assert!(report.findings.is_empty());
    assert_eq!(report.notes(), ["security: gitleaks failed: exit code 2"]);
    let bad = Fake::with("gitleaks", 0, "not json");
    let report = scan_changed(tmp.path(), &changed, &cfg, &bad);
    assert_eq!(
        state(&report, "gitleaks"),
        ToolState::Failed("unreadable output".into())
    );
    let empty = scan_changed(tmp.path(), &changed, &cfg, &Fake::with("gitleaks", 0, ""));
    assert_eq!(state(&empty, "gitleaks"), ToolState::Used);
}

#[test]
fn absent_tools_are_reported_absent_and_external_off_runs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    files(tmp.path(), &[("app.env", "A=1\n")]);
    let changed = names(&["app.env"]);
    let cfg = SecurityConfig::default();
    let report = scan_changed(tmp.path(), &changed, &cfg, &Fake::default());
    assert_eq!(state(&report, "gitleaks"), ToolState::Absent);
    assert!(report.notes().is_empty());
    let fake = Fake::with("gitleaks", 0, "[]");
    let report = scan_changed(tmp.path(), &changed, &offline(), &fake);
    assert!(report.tools.is_empty() && fake.calls.lock().unwrap().is_empty());
}

#[test]
fn opengrep_runs_only_with_user_rules_and_maps_severities() {
    let tmp = tempfile::tempdir().unwrap();
    files(tmp.path(), &[("a.py", "x = 1\n")]);
    let output = r#"{"results":[
        {"check_id":"my.rule","path":"a.py","start":{"line":1,"col":1},"extra":{"message":"bad","severity":"ERROR"}},
        {"check_id":"other","path":"a.py","start":{"line":1,"col":1},"extra":{"message":"meh","severity":"WARNING"}},
        {"check_id":"stray","path":"elsewhere.py","start":{"line":1,"col":1},"extra":{"message":"x","severity":"ERROR"}}],"errors":[]}"#;
    let fake = Fake::with("opengrep", 0, output);
    let changed = names(&["a.py"]);
    let none = scan_changed(tmp.path(), &changed, &SecurityConfig::default(), &fake);
    assert_eq!(state(&none, "opengrep"), ToolState::NotApplicable);
    assert!(fake.calls_to("opengrep").is_empty());
    let cfg = SecurityConfig {
        opengrep_rules: vec!["rules/mine.yml".into()],
        ..SecurityConfig::default()
    };
    let report = scan_changed(tmp.path(), &changed, &cfg, &fake);
    let got: Vec<_> = report
        .findings
        .iter()
        .map(|f| (f.rule_id.as_str(), f.severity))
        .collect();
    assert_eq!(
        got,
        [
            ("opengrep:my.rule", Severity::Error),
            ("opengrep:other", Severity::Warning)
        ]
    );
    let call = &fake.calls_to("opengrep")[0];
    assert!(call.windows(2).any(|w| w == ["--config", "rules/mine.yml"]));
    assert!(call.contains(&"--json".to_owned()) && call.contains(&"a.py".to_owned()));
}

#[test]
fn cargo_audit_runs_for_new_packages_and_reports_their_advisories_as_warnings() {
    let tmp = tempfile::tempdir().unwrap();
    let lock = "[[package]]\nname = \"dep\"\nversion = \"1.2.3\"\n";
    files(tmp.path(), &[("Cargo.lock", lock)]);
    let output = r#"{"vulnerabilities":{"found":true,"count":2,"list":[
        {"advisory":{"id":"RUSTSEC-2099-0001","title":"Bad thing"},"package":{"name":"dep","version":"1.2.3"}},
        {"advisory":{"id":"RUSTSEC-2099-0002","title":"Other"},"package":{"name":"unlisted","version":"0.1.0"}}]}}"#;
    let fake = Fake::with("cargo-audit", 1, output);
    let cfg = SecurityConfig::default();
    let report = scan_changed(tmp.path(), &names(&["Cargo.lock"]), &cfg, &fake);
    assert_eq!(state(&report, "cargo-audit"), ToolState::Used);
    assert_eq!(report.findings.len(), 1);
    let f = &report.findings[0];
    assert_eq!(f.rule_id, "cargo-audit:RUSTSEC-2099-0001");
    assert_eq!((f.severity, f.path.as_str()), (Severity::Warning, "Cargo.lock"));
    let untouched = scan_changed(tmp.path(), &names(&["src/lib.rs"]), &cfg, &fake);
    assert_eq!(state(&untouched, "cargo-audit"), ToolState::NotApplicable);
    let absent = scan_changed(tmp.path(), &names(&["Cargo.lock"]), &cfg, &Fake::default());
    assert_eq!(state(&absent, "cargo-audit"), ToolState::Absent);
}

#[test]
fn osv_scanner_reports_vulnerabilities_on_new_packages_as_warnings() {
    let tmp = tempfile::tempdir().unwrap();
    let lock = r#"{"packages":{"":{},"node_modules/left-pad":{"version":"1.0.0"}}}"#;
    files(tmp.path(), &[("package-lock.json", lock)]);
    let output = r#"{"results":[{"source":{"path":"package-lock.json","type":"lockfile"},"packages":[
        {"package":{"name":"left-pad","version":"1.0.0","ecosystem":"npm"},"vulnerabilities":[{"id":"GHSA-aaaa-bbbb-cccc","summary":"Bad"}]},
        {"package":{"name":"unlisted","version":"1.0.0","ecosystem":"npm"},"vulnerabilities":[{"id":"GHSA-dddd-eeee-ffff","summary":"Other"}]}]}]}"#;
    let fake = Fake::with("osv-scanner", 1, output);
    let changed = names(&["package-lock.json"]);
    let cfg = SecurityConfig::default();
    let report = scan_changed(tmp.path(), &changed, &cfg, &fake);
    assert_eq!(state(&report, "osv-scanner"), ToolState::Used);
    assert_eq!(report.findings.len(), 1);
    let f = &report.findings[0];
    assert_eq!(f.rule_id, "osv-scanner:GHSA-aaaa-bbbb-cccc");
    assert_eq!((f.severity, f.path.as_str()), (Severity::Warning, "package-lock.json"));
    let broken = Fake::with("osv-scanner", 127, "");
    let failed = scan_changed(tmp.path(), &changed, &cfg, &broken);
    assert_eq!(
        state(&failed, "osv-scanner"),
        ToolState::Failed("exit code 127".into())
    );
    assert!(failed.findings.is_empty());
}

#[test]
fn osv_scanner_matches_new_go_modules_and_underscored_npm_packages() {
    let tmp = tempfile::tempdir().unwrap();
    files(tmp.path(), &[("go.mod", "module m\n\nrequire github.com/Azure/go-autorest v0.11.0\n")]);
    let output = r#"{"results":[{"source":{"path":"go.mod","type":"lockfile"},"packages":[
        {"package":{"name":"github.com/Azure/go-autorest","version":"v0.11.0","ecosystem":"Go"},"vulnerabilities":[{"id":"GO-2099-0001","summary":"Bad"}]}]}]}"#;
    let fake = Fake::with("osv-scanner", 1, output);
    let cfg = SecurityConfig::default();
    let report = scan_changed(tmp.path(), &names(&["go.mod"]), &cfg, &fake);
    assert_eq!(state(&report, "osv-scanner"), ToolState::Used);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].rule_id, "osv-scanner:GO-2099-0001");
    let lock = r#"{"packages":{"":{},"node_modules/a/node_modules/string_decoder":{"version":"1.0.0"}}}"#;
    files(tmp.path(), &[("package-lock.json", lock)]);
    let output = r#"{"results":[{"source":{"path":"package-lock.json","type":"lockfile"},"packages":[
        {"package":{"name":"string_decoder","version":"1.0.0","ecosystem":"npm"},"vulnerabilities":[{"id":"GHSA-gggg-hhhh-iiii","summary":"Bad"}]}]}]}"#;
    let fake = Fake::with("osv-scanner", 1, output);
    let report = scan_changed(tmp.path(), &names(&["package-lock.json"]), &cfg, &fake);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].rule_id, "osv-scanner:GHSA-gggg-hhhh-iiii");
}

#[test]
fn tool_path_finds_a_known_binary_and_nothing_for_a_random_name() {
    assert!(tool_path("cargo").or_else(|| tool_path("git")).is_some());
    assert!(tool_path("teff-no-such-tool-7f3a9c1d").is_none());
    assert!(tool_path("").is_none());
    assert!(tool_path("../cargo").is_none());
}
