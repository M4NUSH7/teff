mod common;

use std::path::PathBuf;

use common::{Sandbox, stderr, stdout};

fn repo_file(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn healthy() -> Sandbox {
    let sb = Sandbox::new(&[]);
    let out = sb.setup_offline();
    assert!(out.status.success(), "setup failed: {}", stderr(&out));
    sb
}

fn doctor(sb: &Sandbox) -> String {
    let path = sb.path_with_bin();
    stdout(&sb.teff(&["doctor"], &[("PATH", &path)]))
}

#[test]
fn models_subcommand_is_gone() {
    let sb = Sandbox::new(&[]);
    let out = sb.teff(&["models", "prune"], &[]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("unrecognized subcommand"), "{}", stderr(&out));
}

#[test]
fn help_names_no_models_and_no_laya() {
    let sb = Sandbox::new(&[]);
    for args in [&["--help"][..], &["setup", "--help"][..], &["doctor", "--help"][..]] {
        let text = stdout(&sb.teff(args, &[]));
        assert!(!text.is_empty(), "{args:?} printed no help");
        for banned in ["laya", "local model", "install of models", "Prune old local", "RTK, models"] {
            assert!(!text.to_lowercase().contains(&banned.to_lowercase()), "`{banned}` in `teff {}`:\n{text}", args.join(" "));
        }
    }
}

#[test]
fn doctor_has_no_models_row() {
    let sb = healthy();
    let leftover = sb.home.path().join("models/laya");
    std::fs::create_dir_all(&leftover).unwrap();
    std::fs::write(leftover.join("x"), b"leftover").unwrap();
    let text = doctor(&sb);
    assert!(text.lines().any(|l| l.split_whitespace().nth(1) == Some("layout")), "doctor printed no layout row:\n{text}");
    assert!(!text.lines().any(|l| l.split_whitespace().nth(1) == Some("models")), "{text}");
}

#[test]
fn doctor_does_not_claim_local_only() {
    let text = doctor(&healthy());
    assert!(text.lines().any(|l| l.split_whitespace().nth(1) == Some("judge")), "doctor printed no judge row:\n{text}");
    assert!(!text.contains("local only"), "{text}");
    assert!(!text.contains("nothing leaves this machine"), "{text}");
}

#[test]
fn root_readme_has_no_models_command() {
    assert!(!repo_file("README.md").contains("teff models"));
}

#[test]
fn bench_readme_lists_only_real_arms() {
    let sb = Sandbox::new(&[]);
    let out = sb.teff(&["bench", "--list-arms"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let printed = stdout(&out);
    let readme = repo_file("benchmarks/live/README.md");
    let ids: Vec<&str> = readme
        .lines()
        .filter_map(|line| line.strip_prefix("| `"))
        .filter_map(|rest| rest.split_once('`').map(|(id, _)| id))
        .collect();
    assert!(!ids.is_empty(), "no arm rows found in the README table");
    for id in &ids {
        assert!(printed.contains(id), "`{id}` is in the README table but not in `teff bench --list-arms`:\n{printed}");
    }
    assert!(!readme.to_lowercase().contains("laya"), "the README still names the removed arm");
}
