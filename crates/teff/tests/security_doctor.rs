mod common;

use common::{Sandbox, stderr, stdout};

const TYPED: &str = "laya-typed-decisions-fp32";

#[test]
fn doctor_prints_one_security_line_that_never_fails_for_absent_tools() {
    let sb = Sandbox::new(&[TYPED]);
    sb.install_fixture_models(&[TYPED]);
    let setup = sb.setup_offline();
    assert!(setup.status.success(), "setup failed: {}", stderr(&setup));
    let out = stdout(&sb.teff(&["doctor"], &[("PATH", &sb.path_with_bin())]));
    let lines: Vec<&str> = out
        .lines()
        .filter(|l| l.split_whitespace().nth(1) == Some("security"))
        .collect();
    assert_eq!(lines.len(), 1, "{out}");
    let line = lines[0];
    assert!(line.starts_with("ok"), "{line}");
    assert!(line.contains("built-in rules: 26"), "{line}");
    for tool in ["opengrep", "gitleaks", "cargo-audit", "osv-scanner"] {
        let tail = line
            .split(&format!("{tool}: "))
            .nth(1)
            .unwrap_or_else(|| panic!("{tool} missing: {line}"));
        assert!(
            tail.starts_with("absent (skipped)") || tail.starts_with("found at "),
            "{tool}: {tail}"
        );
    }
}
