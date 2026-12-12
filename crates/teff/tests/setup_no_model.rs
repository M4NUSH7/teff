//! `teff setup` installs no local model: no download, no copy, the judge step offers remote or none (23/01).

mod common;

use std::fs;
use std::path::Path;

use common::{Sandbox, stderr, stdout};

#[test]
fn setup_asks_the_release_server_for_rtk_only() {
    let sb = Sandbox::new(&[]);
    let server = sb.server();
    let out = sb.teff(&["setup"], &[("TEFF_RELEASE_BASE", server.base_url.as_str())]);
    assert!(out.status.success(), "setup failed: {}", stderr(&out));
    assert_eq!(server.requests(), vec![sb.rtk.download_path()], "setup fetched more than RTK");
    assert!(!sb.models_dir().exists(), "no models folder is created");
    assert!(!stdout(&out).to_lowercase().contains("laya"), "{}", stdout(&out));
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
fn setup_loads_an_old_config_with_a_local_table() {
    let sb = Sandbox::new(&[]);
    let old = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/home-0.1.0/config.toml");
    fs::copy(old, sb.home.path().join("config.toml")).unwrap();
    let out = sb.setup_offline();
    assert!(out.status.success(), "setup failed on an old config: {}", stderr(&out));
    assert!(!sb.models_dir().exists());
    assert!(!stdout(&out).to_lowercase().contains("laya"), "{}", stdout(&out));
    let config = fs::read_to_string(sb.home.path().join("config.toml")).unwrap();
    assert!(!config.to_lowercase().contains("laya"), "{config}");
    let tables: toml::Table = config.parse().unwrap();
    assert!(tables.contains_key("judge") && !tables.contains_key("local"), "{config}");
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
    assert!(!config.contains("laya"), "the written defaults must not name the old keys: {config}");
}
