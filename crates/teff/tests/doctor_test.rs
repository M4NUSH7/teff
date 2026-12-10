mod common;

use common::{Sandbox, stderr, stdout};

const TYPED: &str = "laya-typed-decisions-fp32";

fn has(out: &str, status: &str, name: &str) -> bool {
    out.lines().any(|l| l.split_whitespace().take(2).collect::<Vec<_>>() == [status, name])
}

#[test]
fn doctor_on_a_healthy_installation_finds_no_model_files() {
    let sb = Sandbox::new(&[]);
    let setup_out = sb.setup_offline();
    assert!(setup_out.status.success(), "setup failed: {}", stderr(&setup_out));

    // Run from the sandbox home so a `.teff/` in the checkout is not discovered as the project.
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    let user = sb.home.path().join("user");
    cmd.arg("doctor")
        .current_dir(sb.home.path())
        .env("TEFF_HOME", sb.home.path())
        .env("HOME", &user)
        .env("USERPROFILE", &user)
        .env("TEFF_RTK_PINS", &sb.rtk.pins_file)
        .env("PATH", sb.path_with_bin());
    let out = cmd.output().expect("execute teff");
    let text = stdout(&out);
    assert!(out.status.success(), "doctor should pass on a healthy installation: {text}");
    for name in ["binary", "layout", "config.toml", "workflow.json", "trust", "rtk", "git"] {
        assert!(has(&text, "ok", name), "no `ok {name}` line in:\n{text}");
    }
    assert!(has(&text, "warn", "roles"), "{text}");
    assert!(!text.lines().any(|l| l.split_whitespace().nth(1) == Some("laya")), "{text}");
}

#[test]
fn doctor_does_not_hash_leftover_model_files() {
    let sb = Sandbox::new(&[TYPED]);
    assert!(sb.setup_offline().status.success());
    sb.install_fixture_models(&[TYPED]);
    let model = sb.models_dir().join("laya/laya-typed-decisions-fp32/model.onnx");
    let mut bytes = std::fs::read(&model).unwrap();
    bytes[0] ^= 0xFF;
    std::fs::write(&model, bytes).unwrap();

    let out = sb.teff(&["doctor", "--deep"], &[("PATH", &sb.path_with_bin())]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert!(!stdout(&out).contains("sha256 mismatch"), "{}", stdout(&out));
}
