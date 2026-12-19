//! `teff doctor`.
//!
//! Checks binary path, PATH, layout, config, trust, RTK, role
//! models, and git. Prints one line per check:
//! `ok | warn | fail  <name>  <detail>`, exiting 1 if any check fails.

use std::path::PathBuf;
use std::process::ExitCode;

use teff_core::config::{self, Role, TeffHome, Workflow};

use crate::cmd::setup;
use crate::rtk_update;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

impl std::fmt::Display for CheckStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CheckStatus::Ok => write!(f, "ok"),
            CheckStatus::Warn => write!(f, "warn"),
            CheckStatus::Fail => write!(f, "fail"),
        }
    }
}

pub struct CheckResult {
    pub status: CheckStatus,
    pub name: String,
    pub detail: String,
}

impl CheckResult {
    pub fn ok(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status: CheckStatus::Ok,
            name: name.into(),
            detail: detail.into(),
        }
    }

    pub fn warn(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status: CheckStatus::Warn,
            name: name.into(),
            detail: detail.into(),
        }
    }

    pub fn fail(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status: CheckStatus::Fail,
            name: name.into(),
            detail: detail.into(),
        }
    }
}

pub struct DoctorContext {
    pub home: TeffHome,
    pub launch: PathBuf,
    /// `--deep` is accepted and has no effect; the field stays because the command list builds the context.
    #[allow(dead_code)]
    pub deep: bool,
}

pub trait DoctorCheck: Send + Sync {
    fn name(&self) -> &'static str;
    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult>;
}

pub struct BinaryAndPathCheck;
impl DoctorCheck for BinaryAndPathCheck {
    fn name(&self) -> &'static str {
        "binary"
    }

    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("teff"));
        let bin_dir = ctx.home.bin();
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        let is_on_path = std::env::split_paths(&path_var).any(|p| p == bin_dir);

        let detail = if is_on_path {
            format!("{} ({} is on PATH)", exe.display(), bin_dir.display())
        } else {
            format!("{} ({} is not on PATH)", exe.display(), bin_dir.display())
        };

        if is_on_path {
            vec![CheckResult::ok(self.name(), detail)]
        } else {
            vec![CheckResult::warn(self.name(), detail)]
        }
    }
}

pub struct LayoutCheck;
impl DoctorCheck for LayoutCheck {
    fn name(&self) -> &'static str {
        "layout"
    }

    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        let dirs = [
            ("root", ctx.home.root().to_path_buf()),
            ("bin", ctx.home.bin()),
            ("skills", ctx.home.skills()),
            ("agents", ctx.home.agents()),
            ("hooks", ctx.home.hooks()),
            ("library", ctx.home.library()),
            ("cache", ctx.home.cache()),
            ("logs", ctx.home.logs()),
        ];

        let missing: Vec<&str> = dirs
            .iter()
            .filter(|(_, p)| !p.is_dir())
            .map(|(name, _)| *name)
            .collect();

        if missing.is_empty() {
            vec![CheckResult::ok(
                self.name(),
                format!("all directories present in {}", ctx.home.root().display()),
            )]
        } else {
            vec![CheckResult::fail(
                self.name(),
                format!("missing directories: {}", missing.join(", ")),
            )]
        }
    }
}

pub struct ConfigAndWorkflowCheck;
impl DoctorCheck for ConfigAndWorkflowCheck {
    fn name(&self) -> &'static str {
        "config"
    }

    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        let config_path = ctx.home.config_toml();
        let workflow_path = ctx.home.workflow_json();

        let mut results = Vec::new();
        if !config_path.exists() && !workflow_path.exists() {
            return vec![CheckResult::warn(
                self.name(),
                "config.toml and workflow.json not yet written (run `teff setup`)",
            )];
        }

        if config_path.exists() {
            match std::fs::read_to_string(&config_path) {
                Ok(text) => match toml::from_str::<toml::Value>(&text) {
                    Ok(_) => results.push(CheckResult::ok("config.toml", "loaded successfully")),
                    Err(e) => results.push(CheckResult::fail("config.toml", format!("parse error: {e}"))),
                },
                Err(e) => results.push(CheckResult::fail("config.toml", format!("read error: {e}"))),
            }
        } else {
            results.push(CheckResult::warn("config.toml", "file missing"));
        }

        if workflow_path.exists() {
            match std::fs::read_to_string(&workflow_path) {
                Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(_) => results.push(CheckResult::ok("workflow.json", "loaded successfully")),
                    Err(e) => results.push(CheckResult::fail("workflow.json", format!("parse error: {e}"))),
                },
                Err(e) => results.push(CheckResult::fail("workflow.json", format!("read error: {e}"))),
            }
        } else {
            results.push(CheckResult::warn("workflow.json", "file missing"));
        }

        results
    }
}

pub struct ProjectTrustCheck;
impl DoctorCheck for ProjectTrustCheck {
    fn name(&self) -> &'static str {
        "trust"
    }

    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        match teff_store::project::discover(&ctx.launch) {
            Ok(proj) => {
                match teff_store::Library::open(&ctx.home) {
                    Ok(library) => match config::trust_state(&library, &proj) {
                        Ok(config::TrustState::Trusted) => {
                            vec![CheckResult::ok(self.name(), format!("project '{}' is trusted", proj.name))]
                        }
                        Ok(config::TrustState::NotNeeded) => {
                            vec![CheckResult::ok(self.name(), format!("project '{}' trust not needed", proj.name))]
                        }
                        Ok(config::TrustState::NeedsApproval { summary }) => {
                            vec![CheckResult::warn(
                                self.name(),
                                format!(
                                    "project '{}' has {} unapproved item(s) in .teff/",
                                    proj.name,
                                    summary.len()
                                ),
                            )]
                        }
                        Err(e) => vec![CheckResult::fail(self.name(), format!("failed to check trust: {e}"))],
                    },
                    Err(e) => vec![CheckResult::fail(self.name(), format!("library open error: {e}"))],
                }
            }
            Err(_) => vec![CheckResult::ok(self.name(), "outside any project")],
        }
    }
}

pub struct RtkCheck;
impl DoctorCheck for RtkCheck {
    fn name(&self) -> &'static str {
        "rtk"
    }

    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        let pins = setup::load_rtk_pins();
        let bin_name = setup::rtk_binary_name();
        let rtk_path = ctx.home.bin().join(bin_name);

        if !rtk_path.is_file() {
            return vec![CheckResult::fail(
                self.name(),
                format!("not found at {}", rtk_path.display()),
            )];
        }

        match std::process::Command::new(&rtk_path).arg("--version").output() {
            Ok(out) if out.status.success() => {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
                let line = rtk_update::health_line(&ctx.home, now_ms);
                let detail = format!("{line} at {}", rtk_path.display());
                // A newer rtk is never a fault; only one of teff's own that is older than the pin is.
                match rtk_update::owner(&ctx.home) {
                    rtk_update::Owner::Ours(marker) if !rtk_update::at_least(&marker.version, &pins.version) => {
                        vec![CheckResult::warn(
                            self.name(),
                            format!("{detail}; older than the pinned {}, run `teff setup`", pins.version),
                        )]
                    }
                    _ => vec![CheckResult::ok(self.name(), detail)],
                }
            }
            Ok(out) => vec![CheckResult::fail(
                self.name(),
                format!("failed with status {}", out.status),
            )],
            Err(e) => vec![CheckResult::fail(
                self.name(),
                format!("failed to execute: {e}"),
            )],
        }
    }
}

pub struct RoleModelsCheck;
impl DoctorCheck for RoleModelsCheck {
    fn name(&self) -> &'static str {
        "roles"
    }

    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        let workflow_path = ctx.home.workflow_json();
        if !workflow_path.is_file() {
            return vec![CheckResult::warn(self.name(), "workflow.json missing")];
        }

        let text = match std::fs::read_to_string(&workflow_path) {
            Ok(t) => t,
            Err(e) => return vec![CheckResult::warn(self.name(), format!("could not read workflow.json: {e}"))],
        };

        let workflow = match serde_json::from_str(&text).and_then(serde_json::from_value::<Workflow>) {
            Ok(v) => v,
            Err(e) => return vec![CheckResult::warn(self.name(), format!("could not parse workflow.json: {e}"))],
        };

        let expected_roles = [
            Role::Orchestrator,
            Role::Implementor,
            Role::Worker,
            Role::Reviewer,
            Role::Utility,
        ];
        let mut results = Vec::new();

        for role in expected_roles {
            if workflow.models_for(role).is_err() {
                results.push(CheckResult::warn(
                    self.name(),
                    format!("role '{role}' has no model (set roles.{role} or roles.default; /model default)"),
                ));
            }
        }

        if results.is_empty() {
            let mut detail = "every role resolves to a model".to_string();
            if let Some(model) = workflow.roles.default.first() {
                detail.push_str(&format!(" (default: {model})"));
            }
            vec![CheckResult::ok(self.name(), detail)]
        } else {
            results
        }
    }
}

pub struct GitCheck;
impl DoctorCheck for GitCheck {
    fn name(&self) -> &'static str {
        "git"
    }

    fn check(&self, _ctx: &DoctorContext) -> Vec<CheckResult> {
        match std::process::Command::new("git").arg("--version").output() {
            Ok(out) if out.status.success() => {
                let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
                vec![CheckResult::ok(self.name(), ver)]
            }
            Ok(out) => vec![CheckResult::fail(
                self.name(),
                format!("git exited with status {}", out.status),
            )],
            Err(e) => vec![CheckResult::fail(
                self.name(),
                format!("git command not found or failed: {e}"),
            )],
        }
    }
}

/// Built-in security rule count and which optional scanners are installed; absence is never a warning.
pub struct SecurityToolsCheck;
impl DoctorCheck for SecurityToolsCheck {
    fn name(&self) -> &'static str {
        "security"
    }

    fn check(&self, _ctx: &DoctorContext) -> Vec<CheckResult> {
        let state = |tool: &str| match teff_core::security::tool_path(tool) {
            Some(path) => format!("{tool}: found at {}", path.display()),
            None => format!("{tool}: absent (skipped)"),
        };
        let detail = format!(
            "built-in rules: {}; {}; {}; {}; {}",
            teff_core::security::rules().ids().len(),
            state("opengrep"),
            state("gitleaks"),
            state("cargo-audit"),
            state("osv-scanner"),
        );
        vec![CheckResult::ok(self.name(), detail)]
    }
}

/// Names the copy of this project's database that an upgrade left, with its size; only a user deletes it.
pub struct BackupCheck;
impl DoctorCheck for BackupCheck {
    fn name(&self) -> &'static str {
        "backup"
    }

    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        let Some(path) = database_backup(ctx) else {
            return Vec::new();
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            return Vec::new();
        };
        vec![CheckResult::warn(
            self.name(),
            format!(
                "{} ({} bytes) was copied before a database upgrade; delete it when you no longer need it",
                path.display(),
                meta.len()
            ),
        )]
    }
}

/// Where the copy of the launch project's database would be; `None` for a project the library does not know.
fn database_backup(ctx: &DoctorContext) -> Option<PathBuf> {
    if !ctx.home.library().join("index.db").is_file() {
        return None;
    }
    let project = teff_store::project::discover(&ctx.launch).ok()?;
    let library = teff_store::Library::open(&ctx.home).ok()?;
    let row = library.get(&project.id).ok()??;
    let state = teff_store::StorePaths::at(row.path.join(".teff").join("state"));
    Some(state.memory_db().with_extension("teffdb.bak"))
}

/// Shows the project store path and both files with their sizes; warns in a synced folder.
pub struct StoreCheck;
impl DoctorCheck for StoreCheck {
    fn name(&self) -> &'static str {
        "store"
    }

    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        let project = match teff_store::project::discover(&ctx.launch) {
            Ok(project) => project,
            Err(_) => return vec![CheckResult::ok(self.name(), "no project here")],
        };
        let paths = teff_store::Library::open(&ctx.home)
            .ok()
            .and_then(|library| library.get(&project.id).ok().flatten())
            .map_or_else(
                || teff_store::StorePaths::at(project.root.join(".teff").join("state")),
                |row| teff_store::StorePaths::at(row.path.join(".teff").join("state")),
            );
        let size = |path: &std::path::Path| {
            std::fs::metadata(path)
                .map_or_else(|_| "missing".to_string(), |meta| format!("{} bytes", meta.len()))
        };
        let detail = format!(
            "{} (memory.teffdb {}, code.teffdb {})",
            paths.state().display(),
            size(&paths.memory_db()),
            size(&paths.code_db()),
        );
        let mut results = vec![CheckResult::ok(self.name(), detail)];
        if let Some(warning) = teff_core::session::synced_warning(paths.state()) {
            results.push(CheckResult::warn(self.name(), warning));
        }
        results
    }
}

pub fn default_checks() -> Vec<Box<dyn DoctorCheck>> {
    vec![
        Box::new(BinaryAndPathCheck),
        Box::new(LayoutCheck),
        Box::new(StoreCheck),
        Box::new(ConfigAndWorkflowCheck),
        Box::new(ProjectTrustCheck),
        Box::new(RtkCheck),
        Box::new(RoleModelsCheck),
        Box::new(GitCheck),
        Box::new(crate::provider_cmd::ProviderCheck),
        Box::new(JudgeCheck),
        // After the judge check, which opens the database and so may be what makes the copy.
        Box::new(BackupCheck),
        Box::new(SecurityToolsCheck),
    ]
}

pub fn run(deep: bool) -> ExitCode {
    let launch = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = match TeffHome::resolve() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("fail  home  failed to resolve TEFF_HOME: {e}");
            return ExitCode::FAILURE;
        }
    };

    let ctx = DoctorContext { home, launch, deep };
    let checks = default_checks();

    let mut any_fail = false;
    for check in checks {
        for res in check.check(&ctx) {
            println!("{:<4}  {:<10}  {}", res.status, res.name, res.detail);
            if res.status == CheckStatus::Fail {
                any_fail = true;
            }
        }
    }

    let overrides = teff_core::config::layers::session_overrides();
    if !overrides.is_empty() {
        println!("overrides for this run:");
        for (key, value) in overrides {
            println!("  {key} = {value}");
        }
    }

    if any_fail {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod role_models_tests {
    use super::*;

    fn roles_check(text: &str) -> Vec<CheckResult> {
        let temp = tempfile::tempdir().unwrap();
        let home = TeffHome::at(temp.path());
        std::fs::write(home.workflow_json(), text).unwrap();
        let ctx = DoctorContext {
            home,
            launch: temp.path().to_path_buf(),
            deep: false,
        };
        RoleModelsCheck.check(&ctx)
    }

    #[test]
    fn roles_check_accepts_default_for_every_role() {
        let results = roles_check(r#"{"roles":{"default":["gateway/model"]}}"#);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, CheckStatus::Ok);
        assert_eq!(results[0].name, "roles");
        assert_eq!(
            results[0].detail,
            "every role resolves to a model (default: gateway/model)"
        );
    }

    #[test]
    fn roles_check_warns_for_each_role_without_any_model() {
        let results = roles_check("{}");
        let roles = [
            "orchestrator",
            "implementor",
            "worker",
            "reviewer",
            "utility",
        ];
        assert_eq!(results.len(), roles.len());
        for (result, role) in results.iter().zip(roles) {
            assert_eq!(result.status, CheckStatus::Warn);
            assert_eq!(result.name, "roles");
            assert_eq!(result.detail, format!("role '{role}' has no model (set roles.{role} or roles.default; /model default)"));
        }
    }

    #[test]
    fn roles_check_uses_the_orchestrator_to_implementor_fallback() {
        let results = roles_check(r#"{"roles":{"implementor":["gateway/build"],"worker":["gateway/work"],"reviewer":["gateway/review"]}}"#);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, CheckStatus::Ok);
        assert_eq!(results[0].detail, "every role resolves to a model");
    }

    #[test]
    fn roles_check_reports_unparseable_workflow_json() {
        for text in ["{not json", r#"{"roles":{"default":[12]}}"#] {
            let results = roles_check(text);
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].status, CheckStatus::Warn);
            assert!(results[0].detail.starts_with("could not parse workflow.json: "));
        }
    }
}

pub struct JudgeCheck;

impl DoctorCheck for JudgeCheck {
    fn name(&self) -> &'static str { "judge" }
    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        self.check_with(ctx, &|entry| teff_provider::keys::lookup(&entry.id, &entry.key_env).is_some())
    }
}

impl JudgeCheck {
    pub(crate) fn check_with(&self, ctx: &DoctorContext, key: &dyn Fn(&teff_provider::ProviderEntry) -> bool) -> Vec<CheckResult> {
        use teff_core::config::Config;
        use teff_core::gate::store::rate_limited_share;
        use teff_core::gate::view::judge::{rate, row_text, source_rows, stored_tiers};
        use teff_core::judge_privacy::RegexRedactor;
        use teff_core::judge_router::{CALIBRATED, LaneReport, LaneReportState};
        use teff_core::judge_transport::Source;

        let load = || -> Result<Config, ()> {
            if !ctx.home.config_toml().exists() { return Ok(Config::default()); }
            toml::from_str(&std::fs::read_to_string(ctx.home.config_toml()).map_err(|_| ())?).map_err(|_| ())
        };
        let Ok(config) = load() else {
            return vec![CheckResult::fail(self.name(), "could not read global judge settings")];
        };
        let judge = &config.judge;
        let mut results = Vec::new();
        let valid = match RegexRedactor::new(&judge.redact, &ctx.launch, vec![]) {
            Ok(_) => true,
            Err(errors) => {
                let error = &errors[0];
                results.push(CheckResult::fail(self.name(), format!("invalid judge.redact pattern {}: {}; remote judge off", error.index + 1, error.message)));
                false
            }
        };
        let registry = match teff_provider::Registry::load(&ctx.home.cache(), &teff_core::providers::provider_settings(&config)) {
            Ok(registry) => registry,
            Err(_) => return vec![CheckResult::fail(self.name(), "could not resolve configured judge providers")],
        };
        let configured = |source: Source| match source {
            Source::Google => registry.provider("google").is_some_and(key),
            Source::Jev => teff_core::judge_source::jev_configured(&registry, key),
        };
        let open_db = || -> Result<Option<teff_store::Db>, String> {
            if !ctx.home.library().join("index.db").is_file() { return Ok(None); }
            let project = teff_store::project::discover(&ctx.launch).map_err(|e| e.to_string())?;
            let library = teff_store::Library::open(&ctx.home).map_err(|e| e.to_string())?;
            let Some(row) = library.get(&project.id).map_err(|e| e.to_string())? else { return Ok(None); };
            let path = teff_store::StorePaths::at(row.path.join(".teff").join("state")).memory_db();
            if !path.is_file() { return Ok(None); }
            teff_store::Db::open(&path).map(Some).map_err(|e| e.to_string())
        };
        let db = open_db();
        let shares = |source: Source| match &db {
            Ok(Some(db)) => rate_limited_share(db, source, teff_store::now_ms() - 24 * 60 * 60 * 1000).unwrap_or((0, 0)),
            _ => (0, 0),
        };
        let report: Vec<LaneReport> = [Source::Google, Source::Jev]
            .into_iter()
            .filter(|source| configured(*source))
            .map(|source| LaneReport {
                source,
                provider: source.as_str().to_string(),
                model: String::new(),
                state: LaneReportState::Closed,
                calibrated: CALIBRATED.iter().filter(|(calibrated, _)| *calibrated == source).map(|(_, use_)| *use_).collect(),
            })
            .collect();
        let rows = source_rows(&report, None, &shares);
        for row in &rows {
            let detail = row_text(row);
            let limited = row.requests >= 20 && u128::from(row.rate_limited) * 100 >= u128::from(row.requests) * 50;
            let result = if row.configured && limited {
                CheckResult::warn(self.name(), detail)
            } else {
                CheckResult::ok(self.name(), detail)
            };
            results.push(result);
        }
        let sources: Vec<Source> = rows.iter().filter(|row| row.configured).map(|row| row.source).collect();
        if judge.mode.as_str() == "off" {
            results.push(CheckResult::ok(self.name(), "judge off: rules and fallbacks answer"));
        } else if !valid || sources.is_empty() {
            results.push(CheckResult::ok(self.name(), "no source in use: rules and fallbacks answer"));
        } else {
            let detail = match sources.as_slice() {
                [Source::Google] => "cards leave this machine for Gemini Decision on Google",
                [Source::Jev] => "cards leave this machine for Jev",
                _ => "cards leave this machine for both",
            };
            results.push(CheckResult::ok(self.name(), detail));
        }
        let history = match &db {
            Ok(Some(db)) => stored_tiers(db, teff_store::now_ms() - 7 * 24 * 60 * 60 * 1000).map(Some),
            Ok(None) => Ok(None),
            Err(e) => Err(e.clone()),
        };
        match history {
            Ok(Some(rows)) => {
                let (mut remote, mut unknown, mut fallback, mut total) = (0_u64, 0_u64, 0_u64, 0_u64);
                for row in rows {
                    let questions = row.questions.max(0) as u64;
                    total += questions;
                    if row.judge == "remote" { remote += questions; unknown += row.unknown.max(0) as u64; }
                    if row.judge == "fallback" { fallback += questions; }
                }
                let detail = format!("unknown rate remote {} ({remote} questions, 7 days)", rate(unknown, remote));
                results.push(if remote >= 20 && u128::from(unknown) * 100 > u128::from(remote) * 40 {
                    CheckResult::warn(self.name(), detail)
                } else { CheckResult::ok(self.name(), detail) });
                if total > 0 && u128::from(fallback) * 4 > u128::from(total) {
                    results.push(CheckResult::warn(self.name(), format!("fallback answers {} ({fallback}/{total} questions, 7 days)", rate(fallback, total))));
                }
            }
            Ok(None) => results.push(CheckResult::ok(self.name(), "no project here; see /gate judge in a session")),
            Err(_) => results.push(CheckResult::warn(self.name(), "could not read judge counts for this project")),
        }
        results
    }
}

#[cfg(test)]
mod judge_tests {
    use super::*;

    const KEY: &str = "fake-key-must-never-appear";

    fn fixture(redact: &str, mode: &str) -> (tempfile::TempDir, DoctorContext) {
        let temp = tempfile::tempdir().unwrap();
        let home = TeffHome::at(temp.path().join("home"));
        std::fs::create_dir_all(home.root()).unwrap();
        let launch = temp.path().join("project");
        std::fs::create_dir_all(&launch).unwrap();
        let mode = if mode.is_empty() { String::new() } else { format!("mode='{mode}'\n") };
        std::fs::write(home.config_toml(), format!("[judge]\nredact={redact}\n{mode}")).unwrap();
        (temp, DoctorContext { home, launch, deep: false })
    }

    fn assert_result(results: &[CheckResult], status: CheckStatus, text: &str) {
        assert!(results.iter().any(|r| r.status == status && r.detail.contains(text)), "missing {text}");
        for result in results { assert!(!format!("{} {} {}", result.status, result.name, result.detail).contains(KEY)); }
    }

    #[test]
    fn judge_reports_each_source_and_the_leaving_line() {
        let (_temp, ctx) = fixture("[]", "");
        let results = JudgeCheck.check_with(&ctx, &|entry| entry.id == "google");
        assert_result(&results, CheckStatus::Ok, "google: configured, calibrated for");
        assert_result(&results, CheckStatus::Ok, "jev: not configured");
        assert_result(&results, CheckStatus::Ok, "cards leave this machine for Gemini Decision on Google");
    }

    #[test]
    fn judge_off_says_rules_and_fallbacks_answer() {
        let (_temp, ctx) = fixture("[]", "off");
        let results = JudgeCheck.check_with(&ctx, &|_| true);
        assert_result(&results, CheckStatus::Ok, "judge off: rules and fallbacks answer");
        assert_result(&results, CheckStatus::Ok, "google: configured");
        assert_result(&results, CheckStatus::Ok, "jev: configured");
        assert!(!results.iter().any(|r| r.detail.starts_with("cards leave this machine")));
    }

    #[test]
    fn judge_reports_an_invalid_redact_pattern() {
        let (_temp, ctx) = fixture("['(']", "");
        let results = JudgeCheck.check_with(&ctx, &|_| true);
        assert_result(&results, CheckStatus::Fail, "invalid judge.redact pattern 1");
    }

    fn seed(ctx: &DoctorContext, remote: usize, unknown: usize, fallback: usize) {
        let project = teff_store::project::discover(&ctx.launch).unwrap();
        let library = teff_store::Library::open(&ctx.home).unwrap();
        library.touch(&project).unwrap();
        let folder = project.root.join(".teff").join("state");
        let db = teff_store::Db::open(&teff_store::memory_db(&folder)).unwrap();
        db.write(move |tx| {
            for i in 0..remote + fallback {
                tx.execute("INSERT INTO judge_answers (id,use_no,card_sha,card,question,kind,options,probabilities,decoded,checkpoint,cached,created_at,judge)
                    VALUES (?1,1,'sha','card','q','noul','[]','[]',?2,'none',0,?3,?4)",
                    rusqlite::params![format!("q{i}"), if i < unknown { "\"unknown\"" } else { "true" }, teff_store::now_ms(), if i < remote { "remote" } else { "fallback" }])?;
            }
            Ok(())
        }).unwrap();
    }

    #[test]
    fn judge_warns_on_high_unknown_and_fallback_rates_with_strict_boundaries() {
        for (remote, unknown, fallback, warns_remote, warns_fallback) in [
            (20, 9, 7, true, true), (20, 8, 0, false, false),
            (19, 19, 0, false, false), (21, 0, 7, false, false),
        ] {
            let (_temp, ctx) = fixture("[]", "");
            seed(&ctx, remote, unknown, fallback);
            let results = JudgeCheck.check_with(&ctx, &|_| true);
            assert_result(&results, if warns_remote { CheckStatus::Warn } else { CheckStatus::Ok }, &format!("({remote} questions, 7 days)"));
            assert_eq!(results.iter().any(|r| r.status == CheckStatus::Warn && r.detail.starts_with("fallback answers")), warns_fallback);
        }
    }

    #[test]
    fn judge_registration_is_present() {
        assert_eq!(default_checks().iter().filter(|check| check.name() == "judge").count(), 1);
    }
}
