mod common;

use std::process::Command;

#[test]
fn version_prints_name_and_manifest_version() {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    let output = cmd
        .arg("--version")
        .output()
        .expect("failed to run teff");
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "teff 0.2.2");
}
