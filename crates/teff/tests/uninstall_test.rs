mod busy;

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn teff_name() -> &'static str {
    if cfg!(windows) { "teff.exe" } else { "teff" }
}

fn rtk_name() -> &'static str {
    if cfg!(windows) { "rtk.exe" } else { "rtk" }
}

/// Runs `uninstall` from `exe` with stdin closed (no terminal).
fn uninstall_from(exe: &Path, home: &Path) -> Output {
    busy::output_retrying_busy(
        Command::new(exe)
            .arg("uninstall")
            .env("TEFF_HOME", home)
            .env("HOME", home.join("user"))
            .env("USERPROFILE", home.join("user"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .expect("run uninstall")
}

#[test]
fn uninstall_without_tty_keeps_teff_home_and_reports_it() {
    let temp_home = tempfile::tempdir().expect("tempdir");
    let bin_dir = temp_home.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create bin dir");

    // Put mock rtk and a copy of teff in bin_dir
    let rtk_path = bin_dir.join(rtk_name());
    let teff_path = bin_dir.join(teff_name());
    fs::write(&rtk_path, b"mock-rtk").expect("write rtk");
    fs::copy(env!("CARGO_BIN_EXE_teff"), &teff_path).expect("copy teff");

    // Create a dummy file in temp_home to verify root is preserved
    let marker = temp_home.path().join("config.toml");
    fs::write(&marker, b"# keep me").expect("write marker");

    let out = uninstall_from(&teff_path, temp_home.path());
    assert!(
        out.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("kept"),
        "stdout must mention keeping the directory: {stdout}"
    );
    // TEFF_HOME is set: the real PATH (registry or startup files) is not touched.
    assert!(stdout.contains("left PATH alone"), "{stdout}");

    // RTK binary must be removed
    assert!(!rtk_path.exists(), "rtk binary must be removed by uninstall");

    // Teff home root must be kept, including existing files
    assert!(temp_home.path().exists(), "TEFF_HOME must be kept");
    assert!(marker.is_file(), "config.toml in TEFF_HOME must be kept");
}

#[test]
fn uninstall_from_another_copy_removes_the_installed_binary_not_itself() {
    let temp_home = tempfile::tempdir().expect("tempdir");
    let bin_dir = temp_home.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create bin dir");
    fs::write(bin_dir.join(rtk_name()), b"mock-rtk").expect("write rtk");
    let installed = bin_dir.join(teff_name());
    fs::write(&installed, b"the installed teff").expect("write installed teff");

    // A development build, not the one the installer put in ~/.teff/bin.
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let dev_build = elsewhere.path().join(teff_name());
    fs::copy(env!("CARGO_BIN_EXE_teff"), &dev_build).expect("copy teff");

    let out = uninstall_from(&dev_build, temp_home.path());
    assert!(
        out.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(!installed.exists(), "the installed teff is removed");
    assert!(!bin_dir.join(rtk_name()).exists(), "rtk is removed");
    // Give a (wrongly) scheduled self-delete time to act before looking.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(dev_build.is_file(), "a binary outside ~/.teff/bin is never deleted");
}

#[test]
fn uninstall_with_nothing_installed_succeeds() {
    let temp_home = tempfile::tempdir().expect("tempdir");
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let dev_build = elsewhere.path().join(teff_name());
    fs::copy(env!("CARGO_BIN_EXE_teff"), &dev_build).expect("copy teff");

    let out = uninstall_from(&dev_build, temp_home.path());
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(dev_build.is_file());
}
