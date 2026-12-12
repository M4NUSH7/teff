//! `teff setup` installs no local model: no download, no copy, the judge step offers remote or none (23/01).

mod common;

use std::fs;

use common::{Sandbox, old_model_bytes, stderr, stdout};

const TYPED: &str = "laya-typed-decisions-fp32";

#[test]
fn setup_asks_the_release_server_for_rtk_only() {
    let sb = Sandbox::new(&[]);
    let server = sb.server();
    let out = sb.teff(&["setup"], &[("TEFF_RELEASE_BASE", server.base_url.as_str())]);
    assert!(out.status.success(), "setup failed: {}", stderr(&out));
    assert_eq!(server.requests(), vec![sb.rtk.download_path()], "setup fetched more than RTK");
    assert!(!sb.models_dir().exists(), "no models folder is created");
    assert!(!stdout(&out).contains("Laya"), "{}", stdout(&out));
}

#[test]
fn setup_offline_copies_no_model_even_when_the_source_holds_one() {
    let sb = Sandbox::new(&[TYPED]);
    let out = sb.setup_offline();
    assert!(out.status.success(), "setup --offline failed: {}", stderr(&out));
    assert!(!sb.models_dir().exists(), "the offline model must not be copied");
    assert!(!stdout(&out).contains("copying"), "{}", stdout(&out));
    let rtk_name = if cfg!(windows) { "rtk.exe" } else { "rtk" };
    assert!(sb.home.path().join("bin").join(rtk_name).is_file());
}

#[test]
fn setup_with_no_model_source_at_all_still_succeeds() {
    let sb = Sandbox::new(&[]);
    fs::remove_dir_all(sb.offline.path().join("models")).unwrap();
    let out = sb.setup_offline();
    assert!(out.status.success(), "setup --offline failed: {}", stderr(&out));
    assert!(!stderr(&out).contains("manifest"), "{}", stderr(&out));
}

#[test]
fn setup_leaves_model_files_from_an_older_install_untouched() {
    let sb = Sandbox::new(&[TYPED]);
    sb.install_fixture_models(&[TYPED]);
    let file = sb.models_dir().join("laya").join(TYPED).join("model.onnx");
    let out = sb.setup_offline();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read(file).unwrap(), old_model_bytes(TYPED));
}

#[test]
fn setup_loads_an_old_config_that_names_laya() {
    let sb = Sandbox::new(&[]);
    fs::write(
        sb.home.path().join("config.toml"),
        "[judge]\nlaya = \"auto\"\nlaya_abstain = [0.3, 0.7]\nthreads = 2\njudge = \"laya\"\n[plan]\nlaya_wait_ms = 100\n",
    )
    .unwrap();
    let out = sb.setup_offline();
    assert!(out.status.success(), "setup failed on an old config: {}", stderr(&out));
    assert!(!sb.models_dir().exists());
}

#[test]
fn the_judge_step_offers_the_remote_judge_or_none_and_never_enables_consent() {
    let sb = Sandbox::new(&[]);
    let out = sb.setup_offline();
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("Judge consent is unchanged"), "{text}");
    assert!(!text.to_lowercase().contains("laya"), "{text}");
    let config = fs::read_to_string(sb.home.path().join("config.toml")).unwrap();
    assert!(!config.contains("google = true") && !config.contains("jev = true"), "{config}");
    assert!(!config.contains("laya"), "the written defaults must not name Laya keys: {config}");
}
