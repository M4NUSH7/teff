//! RTK 1.4.0 from the open edition only, owned by teff only when it installed it, kept current once a day.

mod common;
#[allow(dead_code)]
#[path = "../src/fetch.rs"]
mod fetch;
#[allow(unused)]
#[path = "../src/rtk_update.rs"]
mod rtk_update;

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use common::{MockServer, run_teff, sha256_hex, stderr, stdout};
use rtk_update::{Outcome, Plan, Stamp, Swap, Switches};
use teff_core::config::TeffHome;

const NOW: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;
const MINUTE: i64 = 60_000;
const OLD: &[u8] = b"old-rtk-binary";
const NEW: &[u8] = b"new-rtk-binary";

fn exe() -> &'static str {
    if cfg!(windows) { "rtk.exe" } else { "rtk" }
}

fn triple() -> &'static str {
    if cfg!(windows) { "x86_64-pc-windows-msvc" } else { "aarch64-apple-darwin" }
}

fn asset_name() -> String {
    format!("rtk-oss-{}.{}", triple(), if cfg!(windows) { "zip" } else { "tar.gz" })
}

/// A release archive for this machine holding one file named like the binary.
fn archive(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if cfg!(windows) {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut out));
        let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        w.start_file(exe(), opt).unwrap();
        w.write_all(bytes).unwrap();
        w.finish().unwrap();
    } else {
        let gz = flate2::write::GzEncoder::new(&mut out, flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, exe(), bytes).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
    }
    out
}

/// One release as the API describes it, with the knobs a bad release turns.
struct Rel<'a> {
    tag: &'a str,
    draft: bool,
    pre: bool,
    asset: bool,
    api_digest: Option<String>,
    sums_digest: Option<String>,
    body: &'a [u8],
}

fn rel(tag: &str) -> Rel<'_> {
    Rel { tag, draft: false, pre: false, asset: true, api_digest: None, sums_digest: None, body: NEW }
}

/// A fake source and a teff home with a `bin` folder.
struct Fx {
    dir: tempfile::TempDir,
    home: TeffHome,
    server: MockServer,
}

impl Fx {
    fn new() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("bin")).unwrap();
        let home = TeffHome::at(dir.path());
        Fx { dir, home, server: MockServer::new(HashMap::new()) }
    }

    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    fn plan(&self) -> Plan {
        Plan { pin_version: "1.4.0".into(), source: self.server.base_url.clone(), triple: triple().into() }
    }

    fn publish(&self, r: &Rel<'_>) {
        let (name, arc) = (asset_name(), archive(r.body));
        let real = sha256_hex(&arc);
        let base = format!("{}/releases/download/{}", self.server.base_url, r.tag);
        let mut assets = vec![];
        if r.asset {
            let digest = r.api_digest.clone().unwrap_or(real.clone());
            assets.push(serde_json::json!({"name": name, "size": arc.len(), "digest": format!("sha256:{digest}"), "browser_download_url": format!("{base}/{name}")}));
            self.server.insert(format!("/releases/download/{}/{name}", r.tag), 200, arc);
        }
        assets.push(serde_json::json!({"name": "checksums.txt", "browser_download_url": format!("{base}/checksums.txt")}));
        let sums = r.sums_digest.clone().unwrap_or(real);
        self.server.insert(format!("/releases/download/{}/checksums.txt", r.tag), 200, format!("{sums}  {name}\n").into_bytes());
        let json = serde_json::json!({"tag_name": r.tag, "draft": r.draft, "prerelease": r.pre, "assets": assets});
        self.server.insert("/releases/latest", 200, serde_json::to_vec(&json).unwrap());
    }

    /// An `rtk` teff installed: the binary and its marker.
    fn install_owned(&self, version: &str, bytes: &[u8]) {
        fs::write(self.bin().join(exe()), bytes).unwrap();
        let marker = serde_json::json!({
            "version": version,
            "edition": "oss",
            "archive_sha256": sha256_hex(b"archive"),
            "binary_sha256": sha256_hex(bytes),
            "source": self.server.base_url,
            "installed_at": "2026-12-01T00:00:00Z",
        });
        fs::write(self.bin().join("rtk.json"), serde_json::to_vec(&marker).unwrap()).unwrap();
    }

    fn install_foreign(&self, bytes: &[u8]) {
        fs::write(self.bin().join(exe()), bytes).unwrap();
    }

    fn installed(&self) -> Vec<u8> {
        fs::read(self.bin().join(exe())).unwrap()
    }

    fn marker(&self) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.bin().join("rtk.json")).expect("rtk.json is written")).unwrap()
    }

    fn staged(&self) -> PathBuf {
        self.bin().join(".rtk-staged")
    }

    fn archive_requests(&self) -> usize {
        self.server.requests().iter().filter(|p| p.ends_with(&asset_name())).count()
    }

    fn stamp(&self, age_ms: i64, failed: bool) {
        rtk_update::write_stamp(&self.home, &Stamp { at_ms: NOW - age_ms, failed, ..Stamp::default() }).unwrap();
    }

    fn check(&self) -> Outcome {
        rtk_update::check_once(&self.home, &self.plan(), NOW, &|_, _| Ok(()))
    }
}

/// A sandbox that installs the open-edition archive (a copy of the teff binary) with `setup`.
struct Oss {
    home: tempfile::TempDir,
    offline: tempfile::TempDir,
    zip: Vec<u8>,
    version: String,
}

impl Oss {
    fn new() -> Oss {
        let (home, offline) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut zip = Vec::new();
        {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut zip));
            let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            w.start_file(exe(), opt).unwrap();
            w.write_all(&fs::read(env!("CARGO_BIN_EXE_teff")).unwrap()).unwrap();
            w.finish().unwrap();
        }
        fs::write(offline.path().join("rtk-oss-test.zip"), &zip).unwrap();
        Oss { home, offline, zip, version: env!("CARGO_PKG_VERSION").to_string() }
    }

    /// A pins file naming `version` and the archive under an open-edition name (or `asset`).
    fn pins(&self, version: &str, asset: &str) -> PathBuf {
        let mut text = format!("version = \"{version}\"\nsource = \"http://127.0.0.1:1\"\n");
        let sha = sha256_hex(&self.zip);
        for t in ["x86_64-pc-windows-msvc", "x86_64-apple-darwin", "aarch64-apple-darwin", "x86_64-unknown-linux-gnu", "x86_64-unknown-linux-musl", "aarch64-unknown-linux-gnu"] {
            text.push_str(&format!("\n[targets.{t}]\nasset = \"{asset}\"\nsha256 = \"{sha}\"\n"));
        }
        let path = self.home.path().join(format!("pins-{version}-{asset}.toml"));
        fs::write(&path, text).unwrap();
        path
    }

    fn setup(&self, pins: &Path) -> Output {
        let offline = self.offline.path().to_str().unwrap();
        run_teff(
            &["setup", "--offline", offline],
            self.home.path(),
            &[("TEFF_RTK_PINS", pins.to_str().unwrap()), ("TEFF_RELEASE_BASE", "http://127.0.0.1:1")],
        )
    }

    fn bin(&self) -> PathBuf {
        self.home.path().join("bin")
    }

    fn marker(&self) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.bin().join("rtk.json")).expect("rtk.json is written")).unwrap()
    }

    fn doctor(&self, pins: &Path) -> Output {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_teff"));
        common::scrub_keys(&mut cmd);
        let user = self.home.path().join("user");
        cmd.arg("doctor")
            .current_dir(self.home.path())
            .env("TEFF_HOME", self.home.path())
            .env("HOME", &user)
            .env("USERPROFILE", &user)
            .env("TEFF_RTK_PINS", pins)
            .env("PATH", std::env::join_paths([self.bin()].into_iter().chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap());
        cmd.output().expect("execute teff")
    }
}

fn on() -> Switches {
    Switches { rtk: true, update: true, env_off: false, print: false }
}

#[test]
fn pin_is_1_4_0_oss() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let pins: toml::Table = fs::read_to_string(manifest.join("assets/rtk.toml")).unwrap().parse().unwrap();
    assert_eq!(pins["version"].as_str(), Some("1.4.0"));
    let want = [
        ("x86_64-pc-windows-msvc", "rtk-oss-x86_64-pc-windows-msvc.zip", "21b784caca5ade58b7db59ef91cd57d6ba453fe16f4416d47351526b0f65ae37"),
        ("aarch64-apple-darwin", "rtk-oss-aarch64-apple-darwin.tar.gz", "a8914701b8b7406924b48f2427e819c79fc6e0a56c7f4ef871301cf4fe1b56cc"),
        ("x86_64-apple-darwin", "rtk-oss-x86_64-apple-darwin.tar.gz", "30c5fb9f9a72008fc0b66788035157cce4d8ff27e8d48bc52ce135fdcc5a615e"),
        ("x86_64-unknown-linux-gnu", "rtk-oss-x86_64-unknown-linux-musl.tar.gz", "73a40ba6c7a1c4d2dc92f59976dfb043203e52d714d20efc906297a254a7a838"),
        ("aarch64-unknown-linux-gnu", "rtk-oss-aarch64-unknown-linux-gnu.tar.gz", "3ee81b89d0e10da1f5de4bf9041763bf97f013ebaf6b09e7b0fa68b20dcd31a3"),
    ];
    let targets = pins["targets"].as_table().unwrap();
    assert_eq!(targets.len(), 5);
    for (key, asset, sha) in want {
        assert_eq!(targets[key]["asset"].as_str(), Some(asset), "{key}");
        assert_eq!(targets[key]["sha256"].as_str(), Some(sha), "{key}");
    }
    let notice = fs::read_to_string(manifest.join("../../NOTICE")).unwrap();
    assert!(notice.contains("Bundled RTK binary: 1.4.0"), "NOTICE names the version");
}

#[test]
fn a_file_without_the_oss_prefix_is_refused() {
    let o = Oss::new();
    let bare = o.pins(&o.version, "rtk-test.zip");
    fs::write(o.offline.path().join("rtk-test.zip"), &o.zip).unwrap();
    let out = o.setup(&bare);
    assert!(!out.status.success(), "setup installed a file without the prefix: {}", stdout(&out));
    assert!(!o.bin().join(exe()).exists());

    let server = MockServer::new(HashMap::new());
    server.insert(format!("/releases/download/v{}/rtk-test.zip", o.version), 200, o.zip.clone());
    let out = run_teff(
        &["setup"],
        o.home.path(),
        &[("TEFF_RTK_PINS", bare.to_str().unwrap()), ("TEFF_RELEASE_BASE", server.base_url.as_str())],
    );
    assert!(!out.status.success(), "{}", stdout(&out));
    assert!(server.requests().is_empty(), "the name is checked before the download: {:?}", server.requests());
    assert!(!o.bin().join(exe()).exists());
}

#[test]
fn marker_is_written() {
    let o = Oss::new();
    let out = o.setup(&o.pins(&o.version, "rtk-oss-test.zip"));
    assert!(out.status.success(), "{}", stderr(&out));
    let marker = o.marker();
    for field in ["version", "edition", "archive_sha256", "binary_sha256", "source", "installed_at"] {
        assert!(!marker[field].is_null(), "no `{field}` in {marker}");
    }
    assert_eq!(marker["version"].as_str(), Some(o.version.as_str()));
    assert_eq!(marker["edition"].as_str(), Some("oss"));
    assert_eq!(marker["archive_sha256"].as_str(), Some(sha256_hex(&o.zip).as_str()));
    assert_eq!(marker["binary_sha256"].as_str(), Some(sha256_hex(&fs::read(o.bin().join(exe())).unwrap()).as_str()));
}

#[test]
fn known_binary_is_taken_over() {
    let o = Oss::new();
    let pins = o.pins(&o.version, "rtk-oss-test.zip");
    assert!(o.setup(&pins).status.success());
    let before = fs::read(o.bin().join(exe())).unwrap();
    fs::remove_file(o.bin().join("rtk.json")).expect("setup wrote a marker");
    let out = o.setup(&pins);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read(o.bin().join(exe())).unwrap(), before);
    assert_eq!(o.marker()["binary_sha256"].as_str(), Some(sha256_hex(&before).as_str()));
}

#[test]
fn the_rtk_of_the_last_release_is_known() {
    let shipped = [
        "b45ff8d76fe5f16fead41b9151bb52d357e9f8621d5d1e53932ea90a396760c2",
        "a9b029bfc6a4c4d567f8403e8c02f802c613e005a809a986005415cd9f7a2f1a",
        "02866e65968c0359b19495a5dc2d3ec643a1553fdd1c83c0ad33a8ad33bac3c9",
        "b947215511bfd8f5f6eb12c6b6d4a9f70b72e9ce37442cfa4df2352b033cd0ea",
        "c9a048412139955ce48f85f82065067b524e98b86bf34f012a92a45d719816b5",
    ];
    for hash in shipped {
        assert_eq!(rtk_update::known_version(hash).as_deref(), Some("0.51.0"), "{hash}");
        assert_eq!(rtk_update::known_version(&hash.to_ascii_uppercase()).as_deref(), Some("0.51.0"), "{hash}");
    }
    assert_eq!(rtk_update::known_version(&sha256_hex(b"the user's own rtk\n")), None);
}

#[test]
fn a_foreign_rtk_is_never_changed() {
    let o = Oss::new();
    let theirs = b"the user's own rtk\n";
    fs::create_dir_all(o.bin()).unwrap();
    fs::write(o.bin().join(exe()), theirs).unwrap();
    let _ = o.setup(&o.pins(&o.version, "rtk-oss-test.zip"));
    assert_eq!(fs::read(o.bin().join(exe())).unwrap(), theirs, "setup changed it");
    assert!(!o.bin().join("rtk.json").exists());

    let fx = Fx::new();
    fx.install_foreign(theirs);
    fx.publish(&rel("v1.4.1"));
    assert_eq!(fx.check(), Outcome::NotOurs);
    assert!(fx.server.requests().is_empty(), "{:?}", fx.server.requests());
    assert_eq!(fx.installed(), theirs);
    assert!(!fx.bin().join("rtk.json").exists() && !fx.staged().exists());
}

#[test]
fn never_older_over_newer() {
    let o = Oss::new();
    assert!(o.setup(&o.pins(&o.version, "rtk-oss-test.zip")).status.success());
    let before = fs::read(o.bin().join(exe())).unwrap();
    let out = o.setup(&o.pins("0.1.0", "rtk-oss-test.zip"));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stdout(&out).contains("installed rtk"), "{}", stdout(&out));
    assert_eq!(fs::read(o.bin().join(exe())).unwrap(), before);
    assert_eq!(o.marker()["version"].as_str(), Some(o.version.as_str()));
}

#[test]
fn doctor_words() {
    let o = Oss::new();
    let pins = o.pins(&o.version, "rtk-oss-test.zip");
    assert!(o.setup(&pins).status.success());
    let v = &o.version;

    let out = o.doctor(&pins);
    assert!(stdout(&out).contains(&format!("rtk {v}, kept current by teff")), "{}", stdout(&out));

    let older = o.pins("0.1.0", "rtk-oss-test.zip");
    let out = o.doctor(&older);
    let text = stdout(&out);
    assert!(out.status.success(), "a newer rtk is never a fault: {text}");
    assert!(!text.contains("mismatch") && text.contains("kept current by teff"), "{text}");

    let mut bytes = fs::read(o.bin().join(exe())).unwrap();
    bytes.extend_from_slice(b"\0the user's build");
    fs::write(o.bin().join(exe()), bytes).unwrap();
    fs::remove_file(o.bin().join("rtk.json")).unwrap();
    let out = o.doctor(&pins);
    let text = stdout(&out);
    assert!(text.contains(&format!("rtk {v}, installed by you, not updated")), "{text}");
    assert!(out.status.success(), "{text}");
}

#[test]
fn check_runs_once_a_day() {
    let fx = Fx::new();
    fx.install_owned("1.4.0", OLD);
    fx.publish(&rel("v1.4.0"));
    let table = [(23 * HOUR, false, false), (25 * HOUR, false, true), (61 * MINUTE, true, true), (30 * MINUTE, true, false)];
    for (age, failed, due) in table {
        fx.server.clear_requests();
        fx.stamp(age, failed);
        let stamp = rtk_update::read_stamp(&fx.home);
        assert_eq!(rtk_update::is_due(stamp.as_ref(), NOW), due, "age {age} failed {failed}");
        let handle = rtk_update::start_check(&fx.home, on(), fx.plan(), NOW);
        assert_eq!(handle.is_some(), due, "age {age} failed {failed}");
        if let Some(h) = handle {
            h.join().unwrap();
            assert!(fx.server.requests().contains(&"/releases/latest".to_string()), "{:?}", fx.server.requests());
            assert_eq!(rtk_update::read_stamp(&fx.home).map(|s| s.at_ms), Some(NOW), "the stamp is renewed");
        } else {
            assert!(fx.server.requests().is_empty(), "{:?}", fx.server.requests());
        }
    }
}

#[test]
fn switches_stop_it() {
    let fx = Fx::new();
    fx.install_owned("1.4.0", OLD);
    fx.publish(&rel("v1.4.0"));
    let off = [
        Switches { rtk: false, ..on() },
        Switches { update: false, ..on() },
        Switches { env_off: true, ..on() },
        Switches { print: true, ..on() },
    ];
    for s in off {
        assert!(rtk_update::start_check(&fx.home, s, fx.plan(), NOW).is_none(), "{s:?}");
    }
    assert!(fx.server.requests().is_empty(), "{:?}", fx.server.requests());
    let h = rtk_update::start_check(&fx.home, on(), fx.plan(), NOW).expect("all on and due starts the check");
    h.join().unwrap();
}

#[test]
fn start_does_not_wait() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let silent = std::thread::spawn(move || {
        let mut held = Vec::new();
        while !flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((s, _)) => held.push(s),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    });
    let fx = Fx::new();
    fx.install_owned("1.4.0", OLD);
    let plan = Plan { source: format!("http://127.0.0.1:{port}"), ..fx.plan() };
    let start = Instant::now();
    let handle = rtk_update::start_check(&fx.home, on(), plan, NOW);
    let took = start.elapsed();
    stop.store(true, Ordering::Relaxed);
    silent.join().unwrap();
    assert!(handle.is_some(), "a due check starts a thread");
    assert!(took < Duration::from_secs(1), "the start waited {took:?}");
}

#[test]
fn refuses_wrong_releases() {
    let good = Fx::new();
    good.install_owned("1.4.0", OLD);
    good.publish(&rel("v1.4.1"));
    assert_eq!(good.check(), Outcome::Staged("1.4.1".into()), "a good release is staged");

    let zeros = "0".repeat(64);
    let ones = "1".repeat(64);
    let table = [
        ("draft", Rel { draft: true, ..rel("v1.4.1") }, true),
        ("pre-release", Rel { pre: true, ..rel("v1.4.1") }, true),
        ("next major", rel("v2.0.0"), true),
        ("older", rel("v1.3.0"), true),
        ("missing file", Rel { asset: false, ..rel("v1.4.1") }, true),
        ("wrong digest", Rel { api_digest: Some(zeros), ..rel("v1.4.1") }, false),
        ("digest and checksums differ", Rel { sums_digest: Some(ones), ..rel("v1.4.1") }, false),
    ];
    for (name, release, before_download) in table {
        let fx = Fx::new();
        fx.install_owned("1.4.0", OLD);
        fx.publish(&release);
        let outcome = fx.check();
        assert!(!matches!(outcome, Outcome::Staged(_)), "{name}: {outcome:?}");
        assert!(!fx.staged().exists(), "{name}: something is staged");
        assert_eq!(fx.installed(), OLD, "{name}");
        assert_eq!(fx.marker()["version"].as_str(), Some("1.4.0"), "{name}");
        if before_download {
            assert_eq!(fx.archive_requests(), 0, "{name}: the archive was downloaded");
        }
    }
}

#[test]
fn trial_failure_keeps_the_old_one() {
    let fx = Fx::new();
    fx.install_owned("1.4.0", OLD);
    fx.publish(&Rel { body: b"not a program", ..rel("v1.4.1") });
    let outcome = rtk_update::check_once(&fx.home, &fx.plan(), NOW, &rtk_update::trial);
    assert!(matches!(outcome, Outcome::Refused(_)), "{outcome:?}");
    assert!(!fx.staged().exists());
    assert_eq!(fx.installed(), OLD);
    assert!(rtk_update::read_stamp(&fx.home).is_some_and(|s| s.refused.iter().any(|v| v == "1.4.1")));
    assert_eq!(fx.archive_requests(), 1);

    let again = rtk_update::check_once(&fx.home, &fx.plan(), NOW + 2 * HOUR, &rtk_update::trial);
    assert!(!matches!(again, Outcome::Staged(_)), "{again:?}");
    assert_eq!(fx.archive_requests(), 1, "a refused version is not downloaded again");
}

#[test]
fn swap_at_the_next_start() {
    let fx = Fx::new();
    fx.install_owned("1.4.0", OLD);
    fx.publish(&rel("v1.4.1"));
    assert_eq!(fx.check(), Outcome::Staged("1.4.1".into()));
    assert_eq!(fx.installed(), OLD, "the running one is not touched");
    assert_eq!(fs::read(fx.staged().join(exe())).unwrap(), NEW);

    assert_eq!(rtk_update::apply_staged(&fx.home, &|_| true), Swap::Done("1.4.1".into()));
    assert_eq!(fx.installed(), NEW);
    assert_eq!(fs::read(fx.bin().join("rtk.prev")).unwrap(), OLD);
    assert!(!fx.staged().exists());
    let marker = fx.marker();
    assert_eq!(marker["version"].as_str(), Some("1.4.1"));
    assert_eq!(marker["binary_sha256"].as_str(), Some(sha256_hex(NEW).as_str()));
    assert_eq!(rtk_update::apply_staged(&fx.home, &|_| true), Swap::Nothing);
}

#[test]
fn a_busy_file_is_tried_again() {
    let fx = Fx::new();
    fx.install_owned("1.4.0", OLD);
    fx.publish(&rel("v1.4.1"));
    assert_eq!(fx.check(), Outcome::Staged("1.4.1".into()));
    #[cfg(windows)]
    let holder = {
        use std::os::windows::fs::OpenOptionsExt;
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(fx.bin().join(exe())).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        })
    };
    let swap = rtk_update::apply_staged(&fx.home, &|_| true);
    #[cfg(windows)]
    holder.join().unwrap();
    assert_eq!(swap, Swap::Done("1.4.1".into()), "a busy target is tried again for a second");
    assert_eq!(fx.installed(), NEW);
}

#[test]
fn a_dead_binary_goes_back() {
    let fx = Fx::new();
    fx.install_owned("1.4.0", OLD);
    fx.publish(&rel("v1.4.1"));
    assert_eq!(fx.check(), Outcome::Staged("1.4.1".into()));
    assert_eq!(rtk_update::apply_staged(&fx.home, &|_| false), Swap::RolledBack);
    assert_eq!(fx.installed(), OLD);
    assert_eq!(fx.marker()["version"].as_str(), Some("1.4.0"));
    assert!(!fx.staged().exists());
}

#[test]
fn offline_is_silent() {
    let fx = Fx::new();
    fx.install_owned("1.4.0", OLD);
    let plan = Plan { source: "http://127.0.0.1:1".into(), ..fx.plan() };
    let outcome = rtk_update::check_once(&fx.home, &plan, NOW, &|_, _| Ok(()));
    assert!(matches!(outcome, Outcome::Offline(_)), "{outcome:?}");
    let stamp = rtk_update::read_stamp(&fx.home).expect("the failure is stamped");
    assert!(stamp.failed && stamp.at_ms == NOW, "{stamp:?}");
    assert_eq!(fx.installed(), OLD);
    assert!(!fx.staged().exists());
    assert!(!rtk_update::is_due(Some(&stamp), NOW + 30 * MINUTE) && rtk_update::is_due(Some(&stamp), NOW + 61 * MINUTE));
}

#[test]
fn two_sessions_one_download() {
    let fx = Fx::new();
    fx.install_owned("1.4.0", OLD);
    fx.publish(&rel("v1.4.1"));
    let gate = Barrier::new(2);
    let outcomes: Vec<Outcome> = std::thread::scope(|s| {
        let runs: Vec<_> = (0..2).map(|_| s.spawn(|| { gate.wait(); fx.check() })).collect();
        runs.into_iter().map(|r| r.join().unwrap()).collect()
    });
    assert!(outcomes.contains(&Outcome::Staged("1.4.1".into())), "{outcomes:?}");
    assert_eq!(fx.archive_requests(), 1, "{:?}", fx.server.requests());
    assert_eq!(fs::read(fx.staged().join(exe())).unwrap(), NEW);
}

#[test]
fn health_line() {
    let fx = Fx::new();
    fx.install_owned("1.4.0", OLD);
    let stamp = Stamp { at_ms: NOW - 2 * HOUR, failed: false, reason: "1.4.1 refused: the trial failed".into(), refused: vec!["1.4.1".into()] };
    rtk_update::write_stamp(&fx.home, &stamp).unwrap();
    let line = rtk_update::health_line(&fx.home, NOW);
    assert!(!line.contains('\n'), "{line}");
    for part in ["rtk 1.4.0", "kept current by teff", "2 hours ago", "1.4.1 refused: the trial failed"] {
        assert!(line.contains(part), "`{part}` is not in: {line}");
    }
    let theirs = Fx::new();
    theirs.install_foreign(OLD);
    let line = rtk_update::health_line(&theirs.home, NOW);
    assert!(line.contains("installed by you, not updated"), "{line}");
}
