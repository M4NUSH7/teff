//! Optional external scanners (Opengrep, gitleaks, cargo-audit, OSV-Scanner) behind one process seam.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Read,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::Value;

use super::{SecurityConfig, ToolState, ToolStatus, baseline};
use crate::srule::{Finding, Severity};

const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_OUTPUT: u64 = 32 * 1024 * 1024;
const MAX_FILE: u64 = 1024 * 1024;
const MAX_FILES: usize = 100;
const MAX_TARGETS: usize = 5;

// Flags per tool, from each tool's documented command line; the paths follow them.
const OPENGREP_FLAGS: &[&str] = &["scan", "--json", "--quiet"];
const GITLEAKS_FLAGS: &[&str] = &[
    "detect",
    "--no-git",
    "--report-format",
    "json",
    "--report-path",
    "-",
    "--exit-code",
    "0",
];
const CARGO_AUDIT_FLAGS: &[&str] = &["audit", "--json"];
const OSV_FLAGS: &[&str] = &["scan", "--format", "json"];

// [SOT:security:external] The only process seam of the scan; tests replace it with canned output.
pub trait Spawn: Send + Sync {
    /// Runs `program` with `args` in `cwd`; `(exit code, stdout)`. Stderr is discarded.
    fn run(
        &self,
        program: &Path,
        args: &[String],
        cwd: &Path,
        timeout: Duration,
    ) -> Result<(i32, String), String>;

    /// Where `tool` is installed.
    fn find(&self, tool: &str) -> Option<PathBuf> {
        tool_path(tool)
    }
}

/// Runs the program as a child process with a timeout and a bounded stdout.
pub struct ProcessSpawn;

impl Spawn for ProcessSpawn {
    fn run(
        &self,
        program: &Path,
        args: &[String],
        cwd: &Path,
        timeout: Duration,
    ) -> Result<(i32, String), String> {
        let mut child = Command::new(program)
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut stdout = child.stdout.take().ok_or("no stdout")?;
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = (&mut stdout).take(MAX_OUTPUT).read_to_end(&mut bytes);
            bytes
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("timed out after {} s", timeout.as_secs()));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(e.to_string()),
            }
        };
        let bytes = reader.join().unwrap_or_default();
        Ok((
            status.code().unwrap_or(-1),
            String::from_utf8_lossy(&bytes).into_owned(),
        ))
    }
}

/// The first `name` (`name.exe` on Windows) found on PATH.
pub fn tool_path(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) {
        return None;
    }
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&file))
        .find(|path| runnable(path))
}

#[cfg(unix)]
fn runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn runnable(path: &Path) -> bool {
    path.is_file()
}

/// A project-relative path with no `..`, no leading dash and no control characters.
pub(super) fn safe_rel(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('-')
        && !path.chars().any(char::is_control)
        && Path::new(path).is_relative()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// The changed paths that are safe, exist as plain files and are at most 1 MiB, with `/` separators.
pub(super) fn existing(root: &Path, changed: &[String]) -> Vec<String> {
    let mut files: Vec<String> = changed
        .iter()
        .filter(|path| safe_rel(path))
        .filter(|path| {
            std::fs::symlink_metadata(root.join(path))
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE)
        })
        .map(|path| path.replace('\\', "/"))
        .collect();
    files.sort();
    files.dedup();
    files
}

type Outcome = (ToolState, Vec<Finding>);

pub(super) fn run(
    root: &Path,
    changed: &[String],
    cfg: &SecurityConfig,
    spawn: &dyn Spawn,
) -> (Vec<Finding>, Vec<ToolStatus>) {
    let files = existing(root, changed);
    let mut findings = Vec::new();
    let mut tools = Vec::new();
    for (tool, (state, found)) in [
        ("opengrep", opengrep(root, &files, cfg, spawn)),
        ("gitleaks", gitleaks(root, &files, spawn)),
        ("cargo-audit", cargo_audit(root, changed, spawn)),
        ("osv-scanner", osv_scanner(root, changed, spawn)),
    ] {
        findings.extend(found);
        tools.push(ToolStatus { tool, state });
    }
    (findings, tools)
}

fn invoke(
    spawn: &dyn Spawn,
    program: &Path,
    args: &[String],
    root: &Path,
    ok_exits: &[i32],
) -> Result<String, String> {
    match spawn.run(program, args, root, TIMEOUT)? {
        (code, output) if ok_exits.contains(&code) => Ok(output),
        (code, _) => Err(format!("exit code {code}")),
    }
}

fn args(flags: &[&str], tail: &[&str], paths: &[String]) -> Vec<String> {
    flags
        .iter()
        .chain(tail)
        .map(|s| (*s).to_owned())
        .chain(paths.iter().cloned())
        .collect()
}

fn unreadable() -> String {
    "unreadable output".to_owned()
}

fn failed(reason: String) -> Outcome {
    (ToolState::Failed(reason), Vec::new())
}

fn finding(rule: String, severity: Severity, message: String, path: &str, line: u32) -> Finding {
    Finding {
        rule_id: rule,
        severity,
        message,
        path: path.to_owned(),
        line,
        end_line: line,
        col: 1,
        text: String::new(),
        captures: BTreeMap::new(),
        fix: None,
    }
}

fn text_of(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn line_of(value: &Value) -> u32 {
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(1)
        .max(1)
}

fn short(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(120).collect()
}

fn opengrep(root: &Path, files: &[String], cfg: &SecurityConfig, spawn: &dyn Spawn) -> Outcome {
    if cfg.opengrep_rules.is_empty() || files.is_empty() {
        return (ToolState::NotApplicable, Vec::new());
    }
    let Some(program) = spawn.find("opengrep") else {
        return (ToolState::Absent, Vec::new());
    };
    if cfg.opengrep_rules.iter().any(|rule| !safe_arg(rule)) {
        return failed("rule path is not usable".into());
    }
    let mut tail = Vec::new();
    for rule in &cfg.opengrep_rules {
        tail.push("--config");
        tail.push(rule.as_str());
    }
    let scanned = &files[..files.len().min(MAX_FILES * 2)];
    let output = invoke(
        spawn,
        &program,
        &args(OPENGREP_FLAGS, &tail, scanned),
        root,
        &[0],
    );
    match output.and_then(|out| parse_opengrep(&out, scanned)) {
        Ok(found) => (ToolState::Used, new_against_head(root, found)),
        Err(reason) => failed(reason),
    }
}

fn safe_arg(text: &str) -> bool {
    !text.is_empty() && !text.starts_with('-') && !text.chars().any(char::is_control)
}

fn parse_opengrep(output: &str, files: &[String]) -> Result<Vec<Finding>, String> {
    let value: Value = serde_json::from_str(output).map_err(|_| unreadable())?;
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(unreadable)?;
    let mut found = Vec::new();
    for result in results {
        let (Some(id), Some(path)) = (text_of(result, "check_id"), text_of(result, "path")) else {
            continue;
        };
        let path = path.replace('\\', "/");
        if !files.contains(&path) {
            continue;
        }
        let extra = result.get("extra");
        let severity = match extra.and_then(|e| text_of(e, "severity")).as_deref() {
            Some("ERROR") => Severity::Error,
            _ => Severity::Warning,
        };
        let message = extra
            .and_then(|e| text_of(e, "message"))
            .map_or_else(|| id.clone(), |m| short(&m));
        let line = result.pointer("/start/line").map_or(1, line_of);
        found.push(finding(
            format!("opengrep:{id}"),
            severity,
            message,
            &path,
            line,
        ));
    }
    Ok(found)
}

/// Drops Opengrep findings whose source line occurs as often in the `HEAD` file as in the working file.
fn new_against_head(root: &Path, found: Vec<Finding>) -> Vec<Finding> {
    let mut by_path: BTreeMap<String, Vec<Finding>> = BTreeMap::new();
    for mut f in found {
        let line = std::fs::read_to_string(root.join(&f.path))
            .ok()
            .and_then(|src| src.lines().nth(f.line as usize - 1).map(baseline::collapse));
        f.text = line.unwrap_or_default();
        by_path.entry(f.path.clone()).or_default().push(f);
    }
    let mut fresh = Vec::new();
    for (path, mut group) in by_path {
        group.sort_by_key(|f| f.line);
        let Some(head) = baseline::head_source(root, &path) else {
            fresh.extend(group);
            continue;
        };
        let mut counts: HashMap<String, usize> = HashMap::new();
        for line in head.lines() {
            *counts.entry(baseline::collapse(line)).or_default() += 1;
        }
        fresh.extend(baseline::surplus_by(group, |(_, text)| {
            counts.get(text).copied().unwrap_or(0)
        }));
    }
    fresh
}

fn gitleaks(root: &Path, files: &[String], spawn: &dyn Spawn) -> Outcome {
    if files.is_empty() {
        return (ToolState::NotApplicable, Vec::new());
    }
    let Some(program) = spawn.find("gitleaks") else {
        return (ToolState::Absent, Vec::new());
    };
    let mut found = Vec::new();
    let mut error = None;
    for file in files.iter().take(MAX_FILES) {
        let call = args(GITLEAKS_FLAGS, &["--source"], std::slice::from_ref(file));
        match invoke(spawn, &program, &call, root, &[0]).and_then(|out| parse_gitleaks(&out)) {
            Ok(leaks) if leaks.is_empty() => {}
            Ok(leaks) => {
                let head = baseline::head_source(root, file);
                for leak in leaks {
                    if !leak.secret.is_empty()
                        && head.as_deref().is_some_and(|h| h.contains(&leak.secret))
                    {
                        continue;
                    }
                    found.push(finding(
                        format!("gitleaks:{}", leak.rule),
                        Severity::Error,
                        format!("possible secret ({}); value not shown", short(&leak.rule)),
                        file,
                        leak.line,
                    ));
                }
            }
            Err(reason) => error = error.or(Some(reason)),
        }
    }
    (error.map_or(ToolState::Used, ToolState::Failed), found)
}

struct Leak {
    rule: String,
    line: u32,
    /// Compared with the `HEAD` file in memory only; never copied into a finding or a note.
    secret: String,
}

fn parse_gitleaks(output: &str) -> Result<Vec<Leak>, String> {
    if output.trim().is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(output).map_err(|_| unreadable())?;
    if value.is_null() {
        return Ok(Vec::new());
    }
    let leaks = value.as_array().ok_or_else(unreadable)?;
    Ok(leaks
        .iter()
        .filter_map(|leak| {
            Some(Leak {
                rule: text_of(leak, "RuleID")?,
                line: leak.get("StartLine").map_or(1, line_of),
                secret: text_of(leak, "Secret").unwrap_or_default(),
            })
        })
        .collect())
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn norm(name: &str) -> String {
    name.trim().to_ascii_lowercase().replace('_', "-")
}

fn requirement_name(line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with(['#', '-']) {
        return None;
    }
    let name: String = line
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    (!name.is_empty()).then(|| norm(&name))
}

fn json_keys(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_object)
        .map(|o| o.keys().map(|k| norm(k)).collect())
        .unwrap_or_default()
}

/// Package names a manifest or lockfile lists; empty for a file this module does not read.
fn package_names(path: &str, text: &str) -> BTreeSet<String> {
    let name = basename(path);
    let mut names = BTreeSet::new();
    if name == "Cargo.lock" {
        let doc: toml::Table = toml::from_str(text).unwrap_or_default();
        for package in doc
            .get("package")
            .and_then(|p| p.as_array())
            .into_iter()
            .flatten()
        {
            names.extend(package.get("name").and_then(|n| n.as_str()).map(norm));
        }
    } else if name == "package-lock.json" || name == "package.json" {
        let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        for key in [
            "dependencies",
            "devDependencies",
            "optionalDependencies",
            "peerDependencies",
        ] {
            names.extend(json_keys(&value, key));
        }
        let packages = value.get("packages").and_then(Value::as_object);
        for key in packages.into_iter().flat_map(|o| o.keys()) {
            if let Some(last) = key.rsplit("node_modules/").next().filter(|k| !k.is_empty()) {
                names.insert(norm(last));
            }
        }
    } else if name == "go.mod" || name == "go.sum" {
        for line in text.lines() {
            let line = line.trim().trim_start_matches("require").trim();
            let mut parts = line.split_whitespace();
            if let (Some(module), Some(version)) = (parts.next(), parts.next())
                && version.starts_with('v')
            {
                names.insert(norm(module));
            }
        }
    } else if name == "pyproject.toml" {
        let doc: toml::Table = toml::from_str(text).unwrap_or_default();
        let project = doc.get("project");
        let listed = project
            .and_then(|p| p.get("dependencies"))
            .and_then(|d| d.as_array());
        for dependency in listed.into_iter().flatten().filter_map(|d| d.as_str()) {
            names.extend(requirement_name(dependency));
        }
        let poetry = doc
            .get("tool")
            .and_then(|t| t.get("poetry"))
            .and_then(|p| p.get("dependencies"));
        for key in poetry
            .and_then(|d| d.as_table())
            .into_iter()
            .flat_map(|t| t.keys())
        {
            if key != "python" {
                names.insert(norm(key));
            }
        }
    } else if name.starts_with("requirements") && name.ends_with(".txt") {
        names.extend(text.lines().filter_map(requirement_name));
    }
    names
}

/// Names listed now but not at `HEAD`; without a `HEAD` file every current name is new.
fn new_packages(root: &Path, rel: &str) -> BTreeSet<String> {
    let now = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
    let before = baseline::head_source(root, rel).unwrap_or_default();
    let before = package_names(rel, &before);
    package_names(rel, &now)
        .into_iter()
        .filter(|name| !before.contains(name))
        .collect()
}

fn cargo_audit(root: &Path, changed: &[String], spawn: &dyn Spawn) -> Outcome {
    let touched = changed
        .iter()
        .any(|p| matches!(basename(p), "Cargo.toml" | "Cargo.lock"));
    if !touched || !root.join("Cargo.lock").is_file() {
        return (ToolState::NotApplicable, Vec::new());
    }
    let fresh = new_packages(root, "Cargo.lock");
    if fresh.is_empty() {
        return (ToolState::NotApplicable, Vec::new());
    }
    let Some(program) = spawn.find("cargo-audit") else {
        return (ToolState::Absent, Vec::new());
    };
    let call = args(CARGO_AUDIT_FLAGS, &["--file"], &["Cargo.lock".to_owned()]);
    // cargo-audit exits 1 when it reports vulnerabilities.
    match invoke(spawn, &program, &call, root, &[0, 1])
        .and_then(|out| parse_cargo_audit(&out, &fresh))
    {
        Ok(found) => (ToolState::Used, found),
        Err(reason) => failed(reason),
    }
}

fn parse_cargo_audit(output: &str, fresh: &BTreeSet<String>) -> Result<Vec<Finding>, String> {
    let value: Value = serde_json::from_str(output).map_err(|_| unreadable())?;
    let list = value
        .pointer("/vulnerabilities/list")
        .and_then(Value::as_array)
        .ok_or_else(unreadable)?;
    let mut found = Vec::new();
    for item in list {
        let package = item.get("package").unwrap_or(&Value::Null);
        let Some(name) = text_of(package, "name").filter(|n| fresh.contains(&norm(n))) else {
            continue;
        };
        let advisory = item.get("advisory").unwrap_or(&Value::Null);
        let id = text_of(advisory, "id").unwrap_or_else(|| "advisory".into());
        let version = text_of(package, "version").unwrap_or_default();
        let title = text_of(advisory, "title").unwrap_or_default();
        found.push(finding(
            format!("cargo-audit:{id}"),
            Severity::Warning,
            format!("{} affects {name} {version}: {}", short(&id), short(&title)),
            "Cargo.lock",
            1,
        ));
    }
    Ok(found)
}

fn osv_target(rel: &str) -> Vec<String> {
    let name = basename(rel);
    let dir = Path::new(rel).parent().unwrap_or(Path::new(""));
    let beside = |file: &str| dir.join(file).to_string_lossy().replace('\\', "/");
    match name {
        "package.json" | "package-lock.json" => vec![beside("package-lock.json")],
        "go.mod" | "go.sum" => vec![beside("go.mod")],
        "pyproject.toml" => vec![beside("poetry.lock"), beside("uv.lock")],
        _ => vec![rel.to_owned()],
    }
}

fn osv_manifest(path: &str) -> bool {
    let name = basename(path);
    matches!(
        name,
        "package.json" | "package-lock.json" | "go.mod" | "go.sum" | "pyproject.toml"
    ) || (name.starts_with("requirements") && name.ends_with(".txt"))
}

fn osv_scanner(root: &Path, changed: &[String], spawn: &dyn Spawn) -> Outcome {
    let touched: Vec<String> = changed
        .iter()
        .filter(|p| safe_rel(p) && osv_manifest(p))
        .map(|p| p.replace('\\', "/"))
        .collect();
    let mut fresh = BTreeSet::new();
    for rel in &touched {
        fresh.extend(new_packages(root, rel));
    }
    let targets: BTreeSet<String> = touched
        .iter()
        .flat_map(|rel| osv_target(rel))
        .filter(|t| root.join(t).is_file())
        .collect();
    if fresh.is_empty() || targets.is_empty() {
        return (ToolState::NotApplicable, Vec::new());
    }
    let Some(program) = spawn.find("osv-scanner") else {
        return (ToolState::Absent, Vec::new());
    };
    let mut found = Vec::new();
    let mut error = None;
    for target in targets.iter().take(MAX_TARGETS) {
        let call = args(OSV_FLAGS, &["--lockfile"], std::slice::from_ref(target));
        // OSV-Scanner exits 1 when it reports vulnerabilities.
        match invoke(spawn, &program, &call, root, &[0, 1])
            .and_then(|out| parse_osv(&out, target, &fresh))
        {
            Ok(list) => found.extend(list),
            Err(reason) => error = error.or(Some(reason)),
        }
    }
    (error.map_or(ToolState::Used, ToolState::Failed), found)
}

fn parse_osv(output: &str, target: &str, fresh: &BTreeSet<String>) -> Result<Vec<Finding>, String> {
    let value: Value = serde_json::from_str(output).map_err(|_| unreadable())?;
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(unreadable)?;
    let mut found = Vec::new();
    for package in results
        .iter()
        .filter_map(|r| r.get("packages").and_then(Value::as_array))
        .flatten()
    {
        let info = package.get("package").unwrap_or(&Value::Null);
        let Some(name) = text_of(info, "name").filter(|n| fresh.contains(&norm(n))) else {
            continue;
        };
        let version = text_of(info, "version").unwrap_or_default();
        for vulnerability in package
            .get("vulnerabilities")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = text_of(vulnerability, "id").unwrap_or_else(|| "vulnerability".into());
            let summary = text_of(vulnerability, "summary").unwrap_or_default();
            found.push(finding(
                format!("osv-scanner:{id}"),
                Severity::Warning,
                format!(
                    "{} affects {name} {version}: {}",
                    short(&id),
                    short(&summary)
                ),
                target,
                1,
            ));
        }
    }
    Ok(found)
}
