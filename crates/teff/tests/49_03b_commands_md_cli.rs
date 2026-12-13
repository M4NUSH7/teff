//! 49-03b: `teff config commands [--md]` prints the command table, the text `docs/commands.md` holds.

mod common;

use std::process::Output;

use common::{run_teff, stderr, stdout};
use teff_core::commands::table_md::render;

/// Runs `teff config commands <extra>` with an empty home.
fn commands(extra: &[&str]) -> Output {
    let home = tempfile::tempdir().expect("tempdir");
    let mut args = vec!["config", "commands"];
    args.extend_from_slice(extra);
    run_teff(&args, home.path(), &[])
}

#[test]
fn prints_the_rendered_table() {
    let out = commands(&["--md"]);
    let table = render();
    assert!(!table.is_empty(), "the renderer printed nothing");
    assert_eq!(stdout(&out), table, "stderr: {}", stderr(&out));
}

#[test]
fn no_md_flag_prints_the_same() {
    let plain = commands(&[]);
    let md = commands(&["--md"]);
    assert_eq!(stdout(&plain), render(), "stderr: {}", stderr(&plain));
    assert_eq!(stdout(&plain), stdout(&md));
}

#[test]
fn exit_zero() {
    for extra in [&["--md"][..], &[][..]] {
        let out = commands(extra);
        assert_eq!(out.status.code(), Some(0), "{extra:?}: {}", stderr(&out));
    }
}

#[test]
fn extra_argument_is_a_usage_error() {
    let out = commands(&["foo"]);
    assert!(!out.status.success(), "an extra argument was accepted");
    let err = stderr(&out);
    assert!(err.contains("Usage") && err.contains("commands"), "no usage message: {err}");
    assert!(stdout(&out).is_empty(), "printed a table: {}", stdout(&out));
}
