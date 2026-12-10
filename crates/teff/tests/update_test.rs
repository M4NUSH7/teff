mod busy;
mod common;

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};

use common::{Sandbox, sha256_hex, stderr};

#[test]
fn update_check_reports_versions_against_mock_server() {
    let mut routes = HashMap::new();
    let release_json = serde_json::json!({
        "tag_name": "v0.9.9",
        "assets": []
    });
    routes.insert(
        "/releases/latest".to_string(),
        (200, serde_json::to_vec(&release_json).unwrap()),
    );

    let server = common::MockServer::new(routes);
    let temp_home = tempfile::tempdir().expect("tempdir");

    let out = common::run_teff(
        &["update", "--check"],
        temp_home.path(),
        &[("TEFF_RELEASE_BASE", &server.base_url)],
    );
    assert!(
        out.status.success(),
        "update --check failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(&format!("current version: {}", env!("CARGO_PKG_VERSION"))));
    assert!(stdout.contains("latest version:  0.9.9"));
}

/// The release asset `update` looks for on this build: `teff-<target triple>.zip` on Windows,
/// `.tar.gz` elsewhere, as `cmd::update` names it from `cmd::setup::current_target_triple`.
fn asset_name() -> String {
    let os = match std::env::consts::OS {
        "windows" => "pc-windows-msvc",
        "macos" => "apple-darwin",
        "linux" if cfg!(target_env = "musl") => "unknown-linux-musl",
        "linux" => "unknown-linux-gnu",
        other => panic!("no release target for {other}"),
    };
    let ext = if cfg!(windows) { "zip" } else { "tar.gz" };
    format!("teff-{}-{os}.{ext}", std::env::consts::ARCH)
}

/// An archive holding the real `teff` as the replacement binary, so `setup` can run from it.
/// It is a zip on Windows and a tar.gz elsewhere, the format `asset_name` promises.
fn archive_with_real_teff(dir: &Path) -> Vec<u8> {
    let target_bin_name = if cfg!(windows) { "teff.exe" } else { "teff" };
    let real_bytes = fs::read(env!("CARGO_BIN_EXE_teff")).expect("read real bin");
    let archive_path = dir.join(asset_name());
    let file = fs::File::create(&archive_path).expect("create archive");
    if cfg!(windows) {
        let mut zip_writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip_writer.start_file(target_bin_name, options).expect("start file");
        zip_writer.write_all(&real_bytes).expect("write to zip");
        zip_writer.finish().expect("finish zip");
    } else {
        let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut tar_builder = tar::Builder::new(gz);
        let mut header = tar::Header::new_gnu();
        header.set_size(real_bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar_builder
            .append_data(&mut header, target_bin_name, real_bytes.as_slice())
            .expect("append to tar");
        tar_builder.into_inner().expect("finish tar").finish().expect("finish gz");
    }
    fs::read(&archive_path).expect("read archive bytes")
}

/// A server whose latest release is v99.0.0 with the given extra assets (name -> body).
fn release_server(sb: &Sandbox, archive: &[u8], extra_assets: &[(&str, Vec<u8>)]) -> common::MockServer {
    let server = sb.server();
    let mut assets = vec![serde_json::json!({
        "name": asset_name(),
        "browser_download_url": format!("{}/download/archive.zip", server.base_url)
    })];
    server.insert("/download/archive.zip", 200, archive.to_vec());
    for (name, body) in extra_assets {
        assets.push(serde_json::json!({
            "name": name,
            "browser_download_url": format!("{}/download/{name}", server.base_url)
        }));
        server.insert(format!("/download/{name}"), 200, body.clone());
    }
    let release = serde_json::json!({ "tag_name": "v99.0.0", "assets": assets });
    server.insert("/releases/latest", 200, serde_json::to_vec(&release).unwrap());
    server
}

/// Copies the real binary to a temp folder and runs `update` from the copy.
fn run_update_from_copy(sb: &Sandbox, server: &common::MockServer, dir: &Path) -> (std::path::PathBuf, Output) {
    let temp_bin = dir.join(if cfg!(windows) { "test_teff.exe" } else { "test_teff" });
    fs::copy(env!("CARGO_BIN_EXE_teff"), &temp_bin).expect("copy teff to temp dir");
    let out = busy::output_retrying_busy(
        Command::new(&temp_bin)
            .arg("update")
            .env("TEFF_HOME", sb.home.path())
            .env("HOME", sb.home.path().join("user"))
            .env("USERPROFILE", sb.home.path().join("user"))
            .env("TEFF_RTK_PINS", &sb.rtk.pins_file)
            .env("TEFF_RELEASE_BASE", &server.base_url),
    )
    .expect("run update");
    (temp_bin, out)
}

#[test]
fn update_replaces_test_binary_in_temp_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sb = Sandbox::new(&[]);
    let archive = archive_with_real_teff(dir.path());
    let checksum = format!("{}  {}\n", sha256_hex(&archive), asset_name());
    let server = release_server(&sb, &archive, &[(&format!("{}.sha256", asset_name()), checksum.into_bytes())]);

    let (temp_bin, out) = run_update_from_copy(&sb, &server, dir.path());

    assert!(out.status.success(), "update command failed: {}", stderr(&out));
    assert!(temp_bin.is_file(), "binary must exist after update");
    // `update` ran `setup` from the new binary, which wrote the defaults.
    assert!(sb.home.path().join("config.toml").is_file());
}

#[test]
fn update_reads_the_checksum_from_a_sha256_sum_listing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sb = Sandbox::new(&[]);
    let archive = archive_with_real_teff(dir.path());
    let listing = format!(
        "{}  other-file.zip\n{}  {}\n",
        sha256_hex(b"other"),
        sha256_hex(&archive),
        asset_name()
    );
    let server = release_server(&sb, &archive, &[("sha256.sum", listing.into_bytes())]);

    let (_, out) = run_update_from_copy(&sb, &server, dir.path());
    assert!(out.status.success(), "update command failed: {}", stderr(&out));
}

#[test]
fn update_without_a_release_checksum_installs_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sb = Sandbox::new(&[]);
    let archive = archive_with_real_teff(dir.path());
    let server = release_server(&sb, &archive, &[]);

    let before = fs::read(env!("CARGO_BIN_EXE_teff")).unwrap();
    let (temp_bin, out) = run_update_from_copy(&sb, &server, dir.path());

    assert!(!out.status.success(), "update must fail when the release has no checksum");
    assert!(stderr(&out).contains("no checksum"), "{}", stderr(&out));
    assert_eq!(fs::read(&temp_bin).unwrap(), before, "the binary must be unchanged");
    assert!(
        !server.requests().iter().any(|p| p == "/download/archive.zip"),
        "the archive must not even be downloaded: {:?}",
        server.requests()
    );
    assert!(!sb.home.path().join("models").exists(), "setup must not have run");
}

#[test]
fn update_with_a_wrong_checksum_installs_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sb = Sandbox::new(&[]);
    let archive = archive_with_real_teff(dir.path());
    let wrong = format!("{}  {}\n", sha256_hex(b"not the archive"), asset_name());
    let server = release_server(&sb, &archive, &[(&format!("{}.sha256", asset_name()), wrong.into_bytes())]);

    let before = fs::read(env!("CARGO_BIN_EXE_teff")).unwrap();
    let (temp_bin, out) = run_update_from_copy(&sb, &server, dir.path());

    assert!(!out.status.success(), "update must fail on a checksum mismatch");
    assert!(stderr(&out).contains("sha256 mismatch"), "{}", stderr(&out));
    assert_eq!(fs::read(&temp_bin).unwrap(), before, "the binary must be unchanged");
}

#[test]
fn update_with_a_malformed_checksum_installs_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sb = Sandbox::new(&[]);
    let archive = archive_with_real_teff(dir.path());
    let server = release_server(
        &sb,
        &archive,
        &[(&format!("{}.sha256", asset_name()), b"deadbeef\n".to_vec())],
    );

    let (_, out) = run_update_from_copy(&sb, &server, dir.path());
    assert!(!out.status.success());
    assert!(stderr(&out).contains("not a SHA-256"), "{}", stderr(&out));
}
