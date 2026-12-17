//! Keeps the RTK that teff installed current, once a day, without holding up a start.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use teff_core::config::{Config, TeffHome};

use crate::fetch;

/// Only files with this prefix are ever installed (the Apache-2.0 edition).
pub const OSS_PREFIX: &str = "rtk-oss-";

const PIN_TOML: &str = include_str!("../assets/rtk.toml");
const STAMP_FILE: &str = ".rtk-check";
const MARKER_FILE: &str = "rtk.json";
const LOCK_FILE: &str = ".rtk.lock";
const STAGED_DIR: &str = ".rtk-staged";
const STAGED_INFO: &str = "staged.json";
const WORK_DIR: &str = ".rtk-work";
const PREV_FILE: &str = "rtk.prev";
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const TRIAL_LIMIT: Duration = Duration::from_secs(5);

fn exe_name() -> &'static str {
    if cfg!(windows) { "rtk.exe" } else { "rtk" }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// `2026-12-17T09:30:00Z` for a time in milliseconds since the epoch.
fn iso_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let rem = secs.rem_euclid(86_400);
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn target_triple() -> &'static str {
    #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(all(target_arch = "x86_64", target_os = "macos"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(target_env = "musl")))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_arch = "x86_64", target_os = "linux", target_env = "musl"))]
    {
        "x86_64-unknown-linux-musl"
    }
    #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
    {
        "aarch64-unknown-linux-gnu"
    }
}

/// `(major, minor, patch)` of `1.4.1` or `v1.4.1`; a pre-release or build suffix is ignored.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let core = text.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let version = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    parts.next().is_none().then_some(version)
}

/// True when both are versions and `have` is `want` or newer.
pub fn at_least(have: &str, want: &str) -> bool {
    matches!((parse_version(have), parse_version(want)), (Some(h), Some(w)) if h >= w)
}

fn is_newer(a: &str, b: &str) -> bool {
    matches!((parse_version(a), parse_version(b)), (Some(x), Some(y)) if x > y)
}

/// The first version number in the text an `rtk --version` printed.
fn version_in(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|t| parse_version(t).is_some())
        .map(|t| t.trim_start_matches('v').to_string())
}

// [SOT:rtk:marker] `bin/rtk.json`: the RTK is teff's own only while the binary has `binary_sha256`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub version: String,
    pub edition: String,
    pub archive_sha256: String,
    pub binary_sha256: String,
    pub source: String,
    pub installed_at: String,
}

impl Marker {
    /// A marker for an open-edition install made now.
    pub fn new(version: &str, archive_sha256: &str, binary_sha256: &str, source: &str) -> Marker {
        Marker {
            version: version.to_string(),
            edition: "oss".to_string(),
            archive_sha256: archive_sha256.to_string(),
            binary_sha256: binary_sha256.to_string(),
            source: source.to_string(),
            installed_at: iso_utc(now_ms()),
        }
    }
}

fn text_of(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

pub fn read_marker(home: &TeffHome) -> Option<Marker> {
    let text = fs::read_to_string(home.bin().join(MARKER_FILE)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    Some(Marker {
        version: text_of(&v, "version"),
        edition: text_of(&v, "edition"),
        archive_sha256: text_of(&v, "archive_sha256"),
        binary_sha256: text_of(&v, "binary_sha256"),
        source: text_of(&v, "source"),
        installed_at: text_of(&v, "installed_at"),
    })
}

pub fn write_marker(home: &TeffHome, marker: &Marker) -> std::io::Result<()> {
    let bin = home.bin();
    fs::create_dir_all(&bin)?;
    let body = json!({
        "version": marker.version,
        "edition": marker.edition,
        "archive_sha256": marker.archive_sha256,
        "binary_sha256": marker.binary_sha256,
        "source": marker.source,
        "installed_at": marker.installed_at,
    });
    fs::write(bin.join(MARKER_FILE), serde_json::to_vec_pretty(&body).unwrap_or_default())
}

/// Whose the `rtk` in `~/.teff/bin` is.
pub enum Owner {
    Absent,
    /// Teff installed it: the marker exists and the binary has its hash.
    Ours(Marker),
    /// Anything else: never changed, never removed.
    Yours,
}

pub fn owner(home: &TeffHome) -> Owner {
    let binary = home.bin().join(exe_name());
    if !binary.is_file() {
        return Owner::Absent;
    }
    let Ok(hash) = fetch::sha256_file(&binary) else {
        return Owner::Yours;
    };
    match read_marker(home) {
        Some(m) if hash.eq_ignore_ascii_case(&m.binary_sha256) => return Owner::Ours(m),
        Some(_) => return Owner::Yours,
        None => {}
    }
    // A binary of an earlier teff release has no marker: its hash is listed under `[[known]]`.
    match known_version(&hash) {
        Some(version) => {
            let source = pin_source();
            Owner::Ours(Marker::new(&version, "", &hash, &source))
        }
        None => Owner::Yours,
    }
}

fn pin_source() -> String {
    let table: Option<toml::Table> = PIN_TOML.parse().ok();
    table
        .and_then(|t| t.get("source").and_then(|v| v.as_str()).map(str::to_string))
        .unwrap_or_default()
}

/// The version of an RTK binary that an earlier teff release installed, by its hash.
pub fn known_version(binary_sha256: &str) -> Option<String> {
    let table: toml::Table = PIN_TOML.parse().ok()?;
    table.get("known")?.as_array()?.iter().find_map(|entry| {
        let hash = entry.get("binary_sha256")?.as_str()?;
        if hash.eq_ignore_ascii_case(binary_sha256) {
            entry.get("version")?.as_str().map(str::to_string)
        } else {
            None
        }
    })
}

/// What `~/.teff/bin/.rtk-check` records: when the last check ran, how it ended, the versions refused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    pub at_ms: i64,
    pub failed: bool,
    pub reason: String,
    pub refused: Vec<String>,
}

/// How one check ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing newer, or the newer one was refused before any download.
    Current,
    /// A newer version passed every check and waits in the staging folder.
    Staged(String),
    /// A release was refused; the text says why.
    Refused(String),
    /// The network or the server did not answer.
    Offline(String),
    /// The installed `rtk` is the user's: nothing was asked, nothing was changed.
    NotOurs,
}

/// How a staged binary was put in place at a start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Swap {
    Nothing,
    Done(String),
    Busy,
    RolledBack,
}

/// The switches an interactive start reads.
#[derive(Clone, Copy, Debug)]
pub struct Switches {
    pub rtk: bool,
    pub update: bool,
    pub env_off: bool,
    pub print: bool,
}

/// What a check needs from the build: the pin's version, the source, the target triple.
#[derive(Clone, Debug)]
pub struct Plan {
    pub pin_version: String,
    pub source: String,
    pub triple: String,
}

fn env_off() -> bool {
    std::env::var("TEFF_NO_RTK_UPDATE").is_ok_and(|v| !v.trim().is_empty() && v.trim() != "0")
}

/// The pin of this build, with the mirror of `TEFF_RELEASE_BASE` when one is set.
fn pin_plan() -> Option<Plan> {
    let table: toml::Table = PIN_TOML.parse().ok()?;
    let pin_version = table.get("version")?.as_str()?.to_string();
    let pinned = table.get("source").and_then(|s| s.as_str()).unwrap_or("https://github.com/rtk-ai/rtk");
    let source = match std::env::var("TEFF_RELEASE_BASE") {
        Ok(base) if !base.trim().is_empty() => base.trim().trim_end_matches('/').to_string(),
        _ => pinned.trim_end_matches('/').to_string(),
    };
    Some(Plan { pin_version, source, triple: target_triple().to_string() })
}

// [SOT:rtk:update] Called once at an interactive start: a waiting swap runs first, the check on its own thread.
pub fn at_start(home: &TeffHome, config: &Config) {
    let switches = Switches { rtk: config.harness.rtk, update: config.harness.rtk_update, env_off: env_off(), print: false };
    if !switches.rtk || !switches.update || switches.env_off {
        return;
    }
    let Some(plan) = pin_plan() else { return };
    let swap = apply_staged(home, &|binary| {
        run_bounded(binary, &["--version"], TRIAL_LIMIT).is_ok_and(|(code, _)| code == Some(0))
    });
    if let Swap::Done(version) = swap {
        let mut stamp = read_stamp(home).unwrap_or_default();
        stamp.failed = false;
        stamp.reason = format!("updated to {version}");
        let _ = write_stamp(home, &stamp);
    }
    let _ = start_check(home, switches, plan, now_ms());
}

pub fn read_stamp(home: &TeffHome) -> Option<Stamp> {
    let text = fs::read_to_string(home.bin().join(STAMP_FILE)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let refused = v
        .get("refused")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    Some(Stamp {
        at_ms: v.get("at_ms")?.as_i64()?,
        failed: v.get("failed").and_then(Value::as_bool).unwrap_or(false),
        reason: text_of(&v, "reason"),
        refused,
    })
}

pub fn write_stamp(home: &TeffHome, stamp: &Stamp) -> std::io::Result<()> {
    let bin = home.bin();
    fs::create_dir_all(&bin)?;
    let body = json!({"at_ms": stamp.at_ms, "failed": stamp.failed, "reason": stamp.reason, "refused": stamp.refused});
    fs::write(bin.join(STAMP_FILE), serde_json::to_vec(&body).unwrap_or_default())
}

/// True when a check is due: no stamp, a stamp older than 24 hours, or a failed one older than 1 hour.
pub fn is_due(stamp: Option<&Stamp>, now_ms: i64) -> bool {
    match stamp {
        None => true,
        Some(s) => now_ms - s.at_ms >= if s.failed { HOUR_MS } else { DAY_MS },
    }
}

/// The thread of `at_start` with its inputs explicit; `None` when a switch or the stamp says no.
pub fn start_check(home: &TeffHome, switches: Switches, plan: Plan, now_ms: i64) -> Option<JoinHandle<()>> {
    if !switches.rtk || !switches.update || switches.env_off || switches.print {
        return None;
    }
    if !safe_source(&plan.source) || !is_due(read_stamp(home).as_ref(), now_ms) {
        return None;
    }
    let home = home.clone();
    std::thread::Builder::new()
        .name("rtk-update".to_string())
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = check_once(&home, &plan, now_ms, &trial);
            }));
        })
        .ok()
}

/// True for `https://` and for `http://` to this machine (`127.0.0.1`, `localhost`, `[::1]`): no program comes over plain http from elsewhere.
fn safe_source(source: &str) -> bool {
    if source.starts_with("https://") {
        return true;
    }
    let Some(rest) = source.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = match authority.find(']') {
        Some(i) if authority.starts_with('[') => &authority[..=i],
        _ => authority.split(':').next().unwrap_or(""),
    };
    !authority.contains('@') && matches!(host.to_ascii_lowercase().as_str(), "127.0.0.1" | "localhost" | "[::1]")
}

/// A lock file, taken with create-new, stale after 10 minutes, removed when dropped.
struct Lock(PathBuf);

impl Lock {
    fn take(bin: &Path) -> Option<Lock> {
        fs::create_dir_all(bin).ok()?;
        let path = bin.join(LOCK_FILE);
        for _ in 0..2 {
            match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Some(Lock(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(600));
                    if !stale {
                        return None;
                    }
                    let _ = fs::remove_file(&path);
                }
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// `rtk-oss-<triple>.<zip|tar.gz>`; the x86_64 Linux build of the open edition is static musl.
fn asset_for(triple: &str) -> String {
    let triple = if triple == "x86_64-unknown-linux-gnu" { "x86_64-unknown-linux-musl" } else { triple };
    let ext = if triple.contains("windows") { "zip" } else { "tar.gz" };
    format!("{OSS_PREFIX}{triple}.{ext}")
}

/// Where the latest release is described: the GitHub API for github.com, `<source>/releases/latest` otherwise.
fn latest_url(source: &str) -> String {
    let source = source.trim_end_matches('/');
    match source.strip_prefix("https://github.com/") {
        Some(slug) => format!("https://api.github.com/repos/{slug}/releases/latest"),
        None => format!("{source}/releases/latest"),
    }
}

fn staged_info(dir: &Path) -> Option<(String, String)> {
    let v: Value = serde_json::from_str(&fs::read_to_string(dir.join(STAGED_INFO)).ok()?).ok()?;
    Some((text_of(&v, "version"), text_of(&v, "archive_sha256")))
}

fn staged_version(home: &TeffHome) -> Option<String> {
    let dir = home.bin().join(STAGED_DIR);
    dir.join(exe_name()).is_file().then(|| staged_info(&dir).map(|i| i.0)).flatten()
}

/// One check against `plan.source`; `trial` runs the staged binary with the version it must answer.
pub fn check_once(
    home: &TeffHome,
    plan: &Plan,
    now_ms: i64,
    trial: &dyn Fn(&Path, &str) -> Result<(), String>,
) -> Outcome {
    let Owner::Ours(owned) = owner(home) else {
        return Outcome::NotOurs;
    };
    let Some(_lock) = Lock::take(&home.bin()) else {
        return Outcome::Current;
    };
    let previous = read_stamp(home).unwrap_or_default();
    let mut stamp = Stamp { at_ms: now_ms, failed: false, reason: String::new(), refused: previous.refused };
    let outcome = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt.block_on(run_check(home, plan, &owned, &mut stamp, trial)),
        Err(e) => Outcome::Offline(e.to_string()),
    };
    match &outcome {
        Outcome::Offline(why) => {
            stamp.failed = true;
            stamp.reason.clone_from(why);
        }
        Outcome::Refused(why) => stamp.reason.clone_from(why),
        Outcome::Staged(version) => stamp.reason = format!("{version} is staged for the next start"),
        Outcome::Current | Outcome::NotOurs => {}
    }
    let _ = write_stamp(home, &stamp);
    outcome
}

async fn run_check(
    home: &TeffHome,
    plan: &Plan,
    owned: &Marker,
    stamp: &mut Stamp,
    trial: &dyn Fn(&Path, &str) -> Result<(), String>,
) -> Outcome {
    let client = match fetch::timed_client("teff", Duration::from_secs(5), Duration::from_secs(60)) {
        Ok(c) => c,
        Err(e) => return Outcome::Offline(e.to_string()),
    };
    let text = match fetch::get_text(&client, &latest_url(&plan.source)).await {
        Ok(t) => t,
        Err(e) => return Outcome::Offline(e.to_string()),
    };
    let Ok(release) = serde_json::from_str::<Value>(&text) else {
        return Outcome::Offline("the release server sent an unreadable answer".to_string());
    };
    let tag = release.get("tag_name").and_then(Value::as_str).unwrap_or("");
    let version = tag.trim_start_matches('v').to_string();
    let Some((major, _, _)) = parse_version(&version) else {
        return Outcome::Refused(format!("`{tag}` is not a version"));
    };
    let refuse = |why: &str| Outcome::Refused(format!("{version} refused: {why}"));
    if release.get("draft").and_then(Value::as_bool).unwrap_or(false) {
        return refuse("it is a draft");
    }
    if release.get("prerelease").and_then(Value::as_bool).unwrap_or(false) {
        return refuse("it is a pre-release");
    }
    if parse_version(&plan.pin_version).map(|p| p.0) != Some(major) {
        return refuse("a new major release comes with a teff release");
    }
    if !is_newer(&version, &owned.version) {
        return Outcome::Current;
    }
    if stamp.refused.contains(&version) {
        stamp.reason = format!("{version} refused earlier");
        return Outcome::Current;
    }
    if let Some(staged) = staged_version(home)
        && at_least(&staged, &version)
    {
        return Outcome::Staged(staged);
    }

    let asset_name = asset_for(&plan.triple);
    if !asset_name.starts_with(OSS_PREFIX) {
        return refuse("only the open edition is installed");
    }
    let assets = release.get("assets").and_then(Value::as_array).cloned().unwrap_or_default();
    let find = |name: &str| assets.iter().find(|a| a.get("name").and_then(Value::as_str) == Some(name));
    let Some(asset) = find(&asset_name) else {
        return refuse(&format!("it has no file {asset_name}"));
    };
    let Some(digest) = asset
        .get("digest")
        .and_then(Value::as_str)
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase)
    else {
        return refuse("the release gives no sha256 for the file");
    };
    let Some(sums_url) = find("checksums.txt").and_then(|a| a.get("browser_download_url")).and_then(Value::as_str) else {
        return refuse("it has no checksums.txt");
    };
    let sums = match fetch::get_text(&client, sums_url).await {
        Ok(t) => t,
        Err(e) => return Outcome::Offline(e.to_string()),
    };
    let listed = sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let (hash, name) = (parts.next()?, parts.next()?);
        (name.trim_start_matches('*') == asset_name).then(|| hash.to_ascii_lowercase())
    });
    match listed {
        Some(hash) if hash == digest => {}
        Some(_) => return refuse("the digest of the release differs from checksums.txt"),
        None => return refuse("the file is not in checksums.txt"),
    }
    let Some(url) = asset.get("browser_download_url").and_then(Value::as_str) else {
        return refuse("the file has no download address");
    };
    let size = asset.get("size").and_then(Value::as_u64);

    let work = home.bin().join(WORK_DIR);
    let _ = fs::remove_dir_all(&work);
    let archive = work.join(&asset_name);
    if let Err(e) = fetch::download_file(&client, url, &archive, &digest, size).await {
        let _ = fs::remove_dir_all(&work);
        let bad = matches!(e, fetch::FetchError::ChecksumMismatch { .. } | fetch::FetchError::SizeMismatch { .. });
        return if bad { refuse(&e.to_string()) } else { Outcome::Offline(e.to_string()) };
    }
    let unpacked = match fetch::unpack_binary(&archive, &work, exe_name()) {
        Ok(p) => p,
        Err(e) => {
            let _ = fs::remove_dir_all(&work);
            stamp.refused.push(version.clone());
            return refuse(&e.to_string());
        }
    };
    if let Err(why) = trial(&unpacked, &version) {
        let _ = fs::remove_dir_all(&work);
        stamp.refused.push(version.clone());
        return refuse(&why);
    }

    let staged = home.bin().join(STAGED_DIR);
    let _ = fs::remove_dir_all(&staged);
    let info = serde_json::to_vec(&json!({"version": version, "archive_sha256": digest})).unwrap_or_default();
    let moved = fs::create_dir_all(&staged)
        .and_then(|()| fetch::rename_retry(&unpacked, &staged.join(exe_name())))
        .and_then(|()| fs::write(staged.join(STAGED_INFO), info));
    let _ = fs::remove_dir_all(&work);
    if let Err(e) = moved {
        let _ = fs::remove_dir_all(&staged);
        return Outcome::Offline(format!("could not stage {version}: {e}"));
    }
    Outcome::Staged(version)
}

/// Runs `binary args` with stdin closed; `Err` when it does not start or does not answer in time.
fn run_bounded(binary: &Path, args: &[&str], limit: Duration) -> Result<(Option<i32>, String), String> {
    let mut child = None;
    let mut last = String::new();
    for _ in 0..50 {
        let mut cmd = Command::new(binary);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        match cmd.spawn() {
            Ok(c) => {
                child = Some(c);
                break;
            }
            // A file that was just written can be busy for a moment on Linux (ETXTBSY).
            Err(e) if e.raw_os_error() == Some(26) => {
                last = e.to_string();
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("it did not start: {e}")),
        }
    }
    let Some(mut child) = child else {
        return Err(format!("it did not start: {last}"));
    };
    let pipe = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut bytes);
        }
        bytes
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = reader.join().unwrap_or_default();
    let Some(status) = status else {
        return Err(format!("it did not answer in {} seconds", limit.as_secs()));
    };
    Ok((status.code(), String::from_utf8_lossy(&bytes).into_owned()))
}

/// True when the first version in the output of `--version` is exactly `version`: `1.4.10` is not `1.4.1`.
fn names_version(out: &str, version: &str) -> bool {
    version_in(out).is_some_and(|found| found == version.trim_start_matches('v'))
}

/// The real trial: `--version` names `version`, `rewrite -- "git status"` exits 0 or 3, 5 seconds each, stdin closed.
pub fn trial(binary: &Path, version: &str) -> Result<(), String> {
    let (code, out) = run_bounded(binary, &["--version"], TRIAL_LIMIT).map_err(|e| format!("the trial failed: {e}"))?;
    if code != Some(0) || !names_version(&out, version) {
        return Err(format!("the trial failed: --version does not name {version}"));
    }
    let (code, _) = run_bounded(binary, &["rewrite", "--", "git status"], TRIAL_LIMIT)
        .map_err(|e| format!("the trial failed: {e}"))?;
    if !matches!(code, Some(0 | 3)) {
        return Err(format!("the trial failed: rewrite of `git status` exited with {code:?}"));
    }
    Ok(())
}

/// The swap at a start: lock, `rtk` to `rtk.prev`, staged in, marker written; `answers` says whether the swapped binary works.
pub fn apply_staged(home: &TeffHome, answers: &dyn Fn(&Path) -> bool) -> Swap {
    let bin = home.bin();
    let staged_dir = bin.join(STAGED_DIR);
    let staged = staged_dir.join(exe_name());
    if !staged.is_file() {
        return Swap::Nothing;
    }
    let Some(_lock) = Lock::take(&bin) else {
        return Swap::Nothing;
    };
    let live = bin.join(exe_name());
    if live.exists() && fetch::open_retry(&live).is_err() {
        return Swap::Busy;
    }
    let usable = match (staged_info(&staged_dir), owner(home)) {
        (Some((version, archive)), Owner::Ours(old)) if is_newer(&version, &old.version) => Some((version, archive, old)),
        _ => None,
    };
    let Some((version, archive, old)) = usable else {
        let _ = fs::remove_dir_all(&staged_dir);
        return Swap::Nothing;
    };
    let prev = bin.join(PREV_FILE);
    if fetch::rename_retry(&live, &prev).is_err() {
        return Swap::Busy;
    }
    if fetch::rename_retry(&staged, &live).is_err() {
        let _ = fetch::rename_retry(&prev, &live);
        return Swap::Busy;
    }
    let binary_sha256 = fetch::sha256_file(&live).unwrap_or_default();
    let marker = Marker {
        version: version.clone(),
        edition: old.edition,
        archive_sha256: archive,
        binary_sha256,
        source: old.source,
        installed_at: iso_utc(now_ms()),
    };
    if !answers(&live) || write_marker(home, &marker).is_err() {
        let _ = fetch::rename_retry(&prev, &live);
        let _ = fs::remove_dir_all(&staged_dir);
        let mut stamp = read_stamp(home).unwrap_or_default();
        if !stamp.refused.contains(&version) {
            stamp.refused.push(version.clone());
        }
        stamp.reason = format!("{version} refused: it did not answer after the swap");
        let _ = write_stamp(home, &stamp);
        return Swap::RolledBack;
    }
    let _ = fs::remove_dir_all(&staged_dir);
    Swap::Done(version)
}

fn plural(n: i64, unit: &str) -> String {
    if n == 1 { format!("1 {unit} ago") } else { format!("{n} {unit}s ago") }
}

fn ago(age_ms: i64) -> String {
    let minutes = (age_ms / 60_000).max(0);
    match minutes {
        0 => "just now".to_string(),
        1..=59 => plural(minutes, "minute"),
        _ => plural(minutes / 60, "hour"),
    }
}

/// The one line `/help health` shows: version, owner, time of the last check, the last reason when a release was refused.
pub fn health_line(home: &TeffHome, now_ms: i64) -> String {
    match owner(home) {
        Owner::Absent => "rtk is not installed".to_string(),
        Owner::Yours => {
            let version = run_bounded(&home.bin().join(exe_name()), &["--version"], TRIAL_LIMIT)
                .ok()
                .and_then(|(_, out)| version_in(&out))
                .unwrap_or_else(|| "(version unknown)".to_string());
            format!("rtk {version}, installed by you, not updated")
        }
        Owner::Ours(marker) => {
            let mut parts = vec![format!("rtk {}", marker.version), "kept current by teff".to_string()];
            match read_stamp(home) {
                Some(stamp) if stamp.at_ms > 0 => {
                    parts.push(format!("checked {}", ago(now_ms - stamp.at_ms)));
                    if stamp.failed {
                        parts.push(format!("the last check failed: {}", stamp.reason));
                    } else if !stamp.reason.is_empty() {
                        parts.push(stamp.reason);
                    }
                }
                _ => parts.push("not checked yet".to_string()),
            }
            parts.join(", ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_must_be_the_announced_one() {
        assert!(names_version("rtk 1.4.1", "1.4.1"));
        assert!(names_version("rtk v1.4.1\n", "1.4.1"));
        assert!(!names_version("rtk 1.4.10", "1.4.1"));
        assert!(!names_version("rtk 11.4.1", "1.4.1"));
        assert!(!names_version("rtk", "1.4.1"));
    }

    #[test]
    fn only_a_safe_source_starts_a_check() {
        for ok in ["https://github.com/rtk-ai/rtk", "http://127.0.0.1:8080", "http://localhost", "http://localhost:9/x", "http://[::1]:7"] {
            assert!(safe_source(ok), "{ok}");
        }
        for bad in ["http://mirror.example.com", "http://127.0.0.1.example.com", "http://127.0.0.1@example.com/", "ftp://127.0.0.1", "file:///tmp/x", "127.0.0.1", ""] {
            assert!(!safe_source(bad), "{bad}");
        }
    }
}
