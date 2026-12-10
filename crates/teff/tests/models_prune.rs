//! `teff models prune` lists `models/laya*` with sizes and deletes only those entries after a yes.

mod common;

use std::fs;
use std::io::Write;
use std::process::{Command, Output, Stdio};

use common::{Sandbox, stderr, stdout};

const TYPED: &str = "laya-typed-decisions-fp32";

/// Runs `teff models <args>` with the sandbox home, writing `answer` to stdin.
fn models(sb: &Sandbox, args: &[&str], answer: &str) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    let mut child = cmd
        .arg("models")
        .args(args)
        .env("TEFF_HOME", sb.home.path())
        .env("HOME", sb.home.path().join("user"))
        .env("USERPROFILE", sb.home.path().join("user"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        let _ = stdin.write_all(answer.as_bytes());
    }
    child.wait_with_output().expect("wait")
}

/// A home with an old model folder, a stray `laya*` file, and files prune must never touch.
fn sandbox_with_leftovers() -> Sandbox {
    let sb = Sandbox::new(&[]);
    sb.install_fixture_models(&[TYPED]);
    let models_dir = sb.models_dir();
    fs::write(models_dir.join("laya-extra.bin"), vec![0u8; 4096]).unwrap();
    fs::write(models_dir.join("manifest.json"), "{}").unwrap();
    fs::write(models_dir.join("other.txt"), "keep").unwrap();
    fs::write(sb.home.path().join("config.toml"), "keep").unwrap();
    sb
}

fn assert_untouched(sb: &Sandbox) {
    let models_dir = sb.models_dir();
    assert_eq!(fs::read_to_string(models_dir.join("other.txt")).unwrap(), "keep");
    assert_eq!(fs::read_to_string(models_dir.join("manifest.json")).unwrap(), "{}");
    assert_eq!(fs::read_to_string(sb.home.path().join("config.toml")).unwrap(), "keep");
}

#[test]
fn prune_lists_the_old_entries_with_sizes_and_deletes_only_those_after_a_yes() {
    let sb = sandbox_with_leftovers();
    let out = models(&sb, &["prune"], "y\n");
    let text = stdout(&out);
    assert!(out.status.success(), "{text}{}", stderr(&out));
    assert!(text.contains("laya"), "{text}");
    assert!(text.contains("laya-extra.bin") && text.contains("4.0 KB"), "{text}");
    assert!(text.contains("[y/N]"), "it must ask first: {text}");
    assert!(!sb.models_dir().join("laya").exists(), "{text}");
    assert!(!sb.models_dir().join("laya-extra.bin").exists(), "{text}");
    assert_untouched(&sb);
}

#[test]
fn prune_deletes_nothing_without_a_yes() {
    for answer in ["", "\n", "n\n", "no\n", "maybe\n"] {
        let sb = sandbox_with_leftovers();
        let out = models(&sb, &["prune"], answer);
        assert!(out.status.success(), "{answer:?}: {}", stderr(&out));
        assert!(stdout(&out).contains("cancelled"), "{answer:?}: {}", stdout(&out));
        assert!(sb.models_dir().join("laya").join(TYPED).join("model.onnx").is_file(), "{answer:?}");
        assert!(sb.models_dir().join("laya-extra.bin").is_file(), "{answer:?}");
        assert_untouched(&sb);
    }
}

#[test]
fn prune_with_yes_flag_deletes_without_asking() {
    let sb = sandbox_with_leftovers();
    let out = models(&sb, &["prune", "--yes"], "");
    let text = stdout(&out);
    assert!(out.status.success(), "{text}{}", stderr(&out));
    assert!(!text.contains("[y/N]"), "{text}");
    assert!(!sb.models_dir().join("laya").exists());
    assert!(!sb.models_dir().join("laya-extra.bin").exists());
    assert_untouched(&sb);
}

#[test]
fn prune_with_nothing_old_says_so_and_changes_nothing() {
    let sb = Sandbox::new(&[]);
    fs::create_dir_all(sb.models_dir()).unwrap();
    fs::write(sb.models_dir().join("other.txt"), "keep").unwrap();
    let out = models(&sb, &["prune", "--yes"], "");
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("no local model files"), "{}", stdout(&out));
    assert_eq!(fs::read_to_string(sb.models_dir().join("other.txt")).unwrap(), "keep");
}

#[test]
fn list_pull_and_rm_only_print_that_they_were_removed() {
    let sb = sandbox_with_leftovers();
    for args in [&["list"][..], &["pull", "multilingual"][..], &["rm", TYPED][..]] {
        let out = models(&sb, args, "y\n");
        assert!(!out.status.success(), "{args:?} must not succeed");
        assert!(stderr(&out).contains("removed"), "{args:?}: {}", stderr(&out));
        assert!(stdout(&out).is_empty(), "{args:?}: {}", stdout(&out));
        assert!(sb.models_dir().join("laya").join(TYPED).join("model.onnx").is_file(), "{args:?}");
    }
    assert_untouched(&sb);
}
