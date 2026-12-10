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

    let path_with_bin = sb.path_with_bin();
    let out = sb.teff(&["doctor"], &[("PATH", &path_with_bin)]);
    let text = stdout(&out);
    assert!(out.status.success(), "doctor should pass on a healthy installation: {text}");
    for name in ["binary", "layout", "config.toml", "workflow.json", "trust", "rtk", "models", "git"] {
        assert!(has(&text, "ok", name), "no `ok {name}` line in:\n{text}");
    }
    assert!(has(&text, "warn", "roles"), "{text}");
    assert!(!text.lines().any(|l| l.split_whitespace().nth(1) == Some("laya")), "{text}");
}

#[test]
fn doctor_warns_with_the_size_of_leftover_model_files_and_names_the_prune_command() {
    let sb = Sandbox::new(&[TYPED]);
    assert!(sb.setup_offline().status.success());
    sb.install_fixture_models(&[TYPED]);
    let path_with_bin = sb.path_with_bin();
    let env = [("PATH", path_with_bin.as_str())];

    for args in [&["doctor"][..], &["doctor", "--deep"][..]] {
        let out = sb.teff(args, &env);
        let text = stdout(&out);
        assert!(out.status.success(), "leftover files must warn, not fail: {text}");
        let line = text
            .lines()
            .find(|l| l.split_whitespace().take(2).collect::<Vec<_>>() == ["warn", "models"])
            .unwrap_or_else(|| panic!("no `warn models` line in:\n{text}"));
        assert!(line.contains("teff models prune"), "{line}");
        assert!(line.contains(" B ") || line.contains("KB") || line.contains("MB") || line.contains("GB"), "{line}");
    }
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
