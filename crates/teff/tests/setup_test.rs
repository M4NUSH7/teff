mod common;

use std::fs;

use common::{Sandbox, sha256_hex, stderr, stdout};

#[test]
fn the_embedded_rtk_pin_names_the_rtk_release() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/rtk.toml");
    let pins: toml::Table = fs::read_to_string(path).expect("read rtk.toml").parse().expect("rtk.toml parses");
    assert_eq!(pins["source"].as_str(), Some("https://github.com/rtk-ai/rtk"));
}

/// The marker `~/.teff/bin/rtk.json` that says the installed RTK is teff's own.
fn assert_marker(sb: &Sandbox) {
    let bin = sb.home.path().join("bin");
    let text = fs::read_to_string(bin.join("rtk.json")).expect("setup writes the marker next to the binary");
    let marker: serde_json::Value = serde_json::from_str(&text).expect("the marker is JSON");
    let rtk_name = if cfg!(windows) { "rtk.exe" } else { "rtk" };
    assert_eq!(marker["version"].as_str(), Some(sb.rtk.version.as_str()), "{text}");
    assert_eq!(marker["archive_sha256"].as_str(), Some(sha256_hex(&sb.rtk.zip).as_str()), "{text}");
    assert_eq!(marker["binary_sha256"].as_str(), Some(sha256_hex(&fs::read(bin.join(rtk_name)).unwrap()).as_str()), "{text}");
    assert_eq!(marker["source"].as_str(), Some("https://github.com/rtk-ai/rtk"), "{text}");
    for field in ["edition", "installed_at"] {
        assert!(!marker[field].is_null(), "{field} in {text}");
    }
}

#[test]
fn setup_installs_rtk_from_the_release_and_a_second_run_downloads_nothing() {
    let sb = Sandbox::new(&[]);
    let server = sb.server();
    let base = [("TEFF_RELEASE_BASE", server.base_url.as_str())];

    let out1 = sb.teff(&["setup"], &base);
    assert!(out1.status.success(), "first setup failed: {}", stderr(&out1));
    let home = sb.home.path();
    assert!(home.join("config.toml").is_file());
    assert!(home.join("workflow.json").is_file());
    let rtk_name = if cfg!(windows) { "rtk.exe" } else { "rtk" };
    assert!(home.join("bin").join(rtk_name).is_file());
    assert!(server.requests().contains(&sb.rtk.download_path()), "{:?}", server.requests());
    assert_marker(&sb);

    server.clear_requests();
    let out2 = sb.teff(&["setup"], &base);
    assert!(out2.status.success(), "second setup failed: {}", stderr(&out2));
    assert!(!stdout(&out2).contains("installed rtk"), "{}", stdout(&out2));
    assert!(server.requests().is_empty(), "second run fetched {:?}", server.requests());
}

#[test]
fn setup_offline_installs_rtk_from_the_archive_with_the_network_closed() {
    let sb = Sandbox::new(&[]);
    let out = sb.setup_offline();
    assert!(out.status.success(), "setup --offline failed: {}", stderr(&out));
    let rtk_name = if cfg!(windows) { "rtk.exe" } else { "rtk" };
    assert!(sb.home.path().join("bin").join(rtk_name).is_file());
    assert_marker(&sb);

    let again = sb.setup_offline();
    assert!(again.status.success(), "{}", stderr(&again));
    assert!(!stdout(&again).contains("installed rtk"), "{}", stdout(&again));
}

#[test]
fn setup_rejects_a_corrupted_rtk_archive_and_leaves_no_debris() {
    let sb = Sandbox::new(&[]);
    let server = sb.server();
    server.insert(sb.rtk.download_path(), 200, b"corrupted-data-here".to_vec());

    let out = sb.teff(&["setup"], &[("TEFF_RELEASE_BASE", server.base_url.as_str())]);
    assert!(!out.status.success(), "setup should fail on a corrupted archive");
    let rtk_name = if cfg!(windows) { "rtk.exe" } else { "rtk" };
    assert!(!sb.home.path().join("bin").join(rtk_name).exists());
    let debris: Vec<_> = fs::read_dir(sb.home.path().join("bin"))
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(debris.is_empty(), "left behind: {debris:?}");
}
