//! `teff doctor`.
//!
//! Checks binary path, PATH, layout, config, trust, RTK, leftover model files, role
//! models, and git. Prints one line per check:
//! `ok | warn | fail  <name>  <detail>`, exiting 1 if any check fails.

use std::path::PathBuf;
use std::process::ExitCode;

use teff_core::config::{self, Role, TeffHome, Workflow};

use crate::cmd::setup;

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
                let ver_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if ver_str.contains(&pins.version) {
                    vec![CheckResult::ok(
                        self.name(),
                        format!("{} at {}", ver_str, rtk_path.display()),
                    )]
                } else {
                    vec![CheckResult::fail(
                        self.name(),
                        format!(
                            "version mismatch (expected {}, found '{}')",
                            pins.version, ver_str
                        ),
                    )]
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

/// Local model files from before 0.2.0: reported with their size, never deleted here.
pub struct ModelLeftoversCheck;
impl DoctorCheck for ModelLeftoversCheck {
    fn name(&self) -> &'static str {
        "models"
    }

    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        let dir = ctx.home.models();
        let bytes: u64 = model_leftovers(&dir).iter().map(|(_, size)| size).sum();
        if bytes == 0 {
            return vec![CheckResult::ok(self.name(), "no local model files")];
        }
        vec![CheckResult::warn(
            self.name(),
            format!(
                "{} of unused local model files in {}; remove them with teff models prune",
                format_bytes(bytes),
                dir.display()
            ),
        )]
    }
}

/// The old local model entries (`laya*`) directly under `models/`, with their sizes.
pub(crate) fn model_leftovers(models_dir: &std::path::Path) -> Vec<(std::path::PathBuf, u64)> {
    let mut found: Vec<_> = std::fs::read_dir(models_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("laya"))
        .map(|e| (e.path(), tree_size(&e.path())))
        .collect();
    found.sort();
    found
}

fn tree_size(path: &std::path::Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_dir() {
        std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| tree_size(&e.path())).sum()
    } else {
        meta.len()
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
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

pub fn default_checks() -> Vec<Box<dyn DoctorCheck>> {
    vec![
        Box::new(BinaryAndPathCheck),
        Box::new(LayoutCheck),
        Box::new(ConfigAndWorkflowCheck),
        Box::new(ProjectTrustCheck),
        Box::new(RtkCheck),
        Box::new(ModelLeftoversCheck),
        Box::new(RoleModelsCheck),
        Box::new(GitCheck),
        Box::new(crate::provider_cmd::ProviderCheck),
        Box::new(JudgeCheck),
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

#[cfg(test)]
mod leftovers_tests {
    use super::*;

    #[test]
    fn leftover_laya_files_warn_with_their_size_and_name_the_prune_command() {
        let temp = tempfile::tempdir().unwrap();
        let home = TeffHome::at(temp.path());
        let ctx = DoctorContext { home, launch: temp.path().to_path_buf(), deep: false };
        let results = ModelLeftoversCheck.check(&ctx);
        assert_eq!((results.len(), results[0].status), (1, CheckStatus::Ok));
        let dir = ctx.home.models().join("laya-typed-decisions-fp32");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("model.onnx"), vec![0u8; 2048]).unwrap();
        std::fs::write(ctx.home.models().join("other.txt"), vec![0u8; 4096]).unwrap();
        let results = ModelLeftoversCheck.check(&ctx);
        assert_eq!((results.len(), results[0].status), (1, CheckStatus::Warn));
        assert!(results[0].detail.contains("2.0 KB"), "{}", results[0].detail);
        assert!(results[0].detail.contains("teff models prune"), "{}", results[0].detail);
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
    fn check_with(&self, ctx: &DoctorContext, key: &dyn Fn(&teff_provider::ProviderEntry) -> bool) -> Vec<CheckResult> {
        use teff_core::judge_privacy::RegexRedactor;
        use teff_core::gate::view::judge::{rate, stored_tiers};
        use teff_core::config::Config;

        let load = || -> Result<(Config, Workflow), ()> {
            let config = if ctx.home.config_toml().exists() {
                toml::from_str(&std::fs::read_to_string(ctx.home.config_toml()).map_err(|_| ())?).map_err(|_| ())?
            } else { Config::default() };
            let workflow = if ctx.home.workflow_json().exists() {
                serde_json::from_str(&std::fs::read_to_string(ctx.home.workflow_json()).map_err(|_| ())?).map_err(|_| ())?
            } else { Workflow::default() };
            Ok((config, workflow))
        };
        let Ok((config, workflow)) = load() else {
            return vec![CheckResult::fail(self.name(), "could not read global judge settings")];
        };
        let local = &config.local;
        let mut results = Vec::new();
        let valid = match RegexRedactor::new(&local.judge_redact, &ctx.launch, vec![]) {
            Ok(_) => true,
            Err(errors) => {
                let error = &errors[0];
                results.push(CheckResult::fail(self.name(), format!("invalid local.judge_redact pattern {}: {}; remote judge off", error.index + 1, error.message)));
                false
            }
        };
        let registry = match teff_provider::Registry::load(&ctx.home.cache(), &teff_core::providers::provider_settings(&config)) {
            Ok(registry) => registry,
            Err(_) => return vec![CheckResult::fail(self.name(), "could not resolve configured judge providers")],
        };
        let mut active = None;
        for model in workflow.judge_models() {
            let Some(entry) = registry.provider(&model.provider) else {
                results.push(CheckResult::warn(self.name(), format!("{}/{}: judge provider is not configured", model.provider, model.model)));
                continue;
            };
            if !local.judge_remote_ok && !entry.local {
                results.push(CheckResult::warn(self.name(), format!("remote judge configured but not enabled; run teff setup ({}/{})", model.provider, model.model)));
                continue;
            }
            if valid && local.judge_remote_ok && !entry.local && !key(entry) {
                let variables: Vec<_> = entry.key_env.iter().filter(|name| {
                    let mut chars = name.chars();
                    chars.next().is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
                        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
                }).map(String::as_str).collect();
                results.push(CheckResult::warn(self.name(), format!("{}/{}: key missing; checked variables [{}] and key store", model.provider, model.model, variables.join(", "))));
                continue;
            }
            if valid && local.judge_remote_ok && matches!(local.judge.as_str(), "auto" | "remote") && active.is_none() {
                active = Some((model, entry.local));
            }
        }
        if local.judge.as_str() == "remote" && workflow.judge_models().is_empty() {
            results.push(CheckResult::warn(self.name(), "remote mode has no judge model; run teff setup"));
        }
        if let Some((model, is_local)) = active {
            results.push(CheckResult::ok(self.name(), format!("{} (remote {}/{})", local.judge.as_str(), model.provider, model.model)));
            results.push(CheckResult::ok(self.name(), if is_local {
                "local only, nothing leaves this machine".into()
            } else { format!("cards leave this machine for {}/{}", model.provider, model.model) }));
        } else {
            results.push(CheckResult::ok(self.name(), format!("{}; local only, nothing leaves this machine", local.judge.as_str())));
        }
        let history = || -> Result<Option<Vec<teff_core::gate::view::judge::StoredTier>>, String> {
            if !ctx.home.library().join("index.db").is_file() { return Ok(None); }
            let project = teff_store::project::discover(&ctx.launch).map_err(|e| e.to_string())?;
            let library = teff_store::Library::open(&ctx.home).map_err(|e| e.to_string())?;
            let Some(row) = library.get(&project.id).map_err(|e| e.to_string())? else { return Ok(None); };
            let path = library.folder(&row).join("teff.db");
            if !path.is_file() { return Ok(None); }
            let db = teff_store::Db::open(&path).map_err(|e| e.to_string())?;
            stored_tiers(&db, teff_store::now_ms() - 7 * 24 * 60 * 60 * 1000).map(Some)
        };
        match history() {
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

    fn fixture(consent: bool, patterns: &str) -> (tempfile::TempDir, DoctorContext) {
        let temp = tempfile::tempdir().unwrap();
        let home = TeffHome::at(temp.path().join("home"));
        std::fs::create_dir_all(home.root()).unwrap();
        let launch = temp.path().join("project");
        std::fs::create_dir_all(&launch).unwrap();
        std::fs::write(home.config_toml(), format!("[local]\njudge_remote_ok={consent}\njudge_redact={patterns}\n[providers.mock]\nbase_url='https://mock.invalid/v1'\nformat='chat_completions'\nkey_env='MOCK_JUDGE_KEY'\n")).unwrap();
        std::fs::write(home.workflow_json(), r#"{"roles":{"judge":["mock/judge-model"]}}"#).unwrap();
        (temp, DoctorContext { home, launch, deep: false })
    }

    fn assert_result(results: &[CheckResult], status: CheckStatus, text: &str) {
        assert!(results.iter().any(|r| r.status == status && r.detail.contains(text)), "missing {text}");
        for result in results { assert!(!format!("{} {} {}", result.status, result.name, result.detail).contains(KEY)); }
    }

    #[test]
    fn judge_reports_destination_consent_keys_and_bad_patterns() {
        let (_temp, ctx) = fixture(true, "[]");
        let results = JudgeCheck.check_with(&ctx, &|_| !KEY.is_empty());
        assert_result(&results, CheckStatus::Ok, "auto (remote mock/judge-model)");
        assert_result(&results, CheckStatus::Ok, "cards leave this machine for mock/judge-model");
        assert_result(&results, CheckStatus::Ok, "no project here; see /gate judge in a session");
        let results = JudgeCheck.check_with(&ctx, &|_| false);
        assert_result(&results, CheckStatus::Warn, "MOCK_JUDGE_KEY");
        assert!(!results.iter().any(|r| r.detail.contains("cards leave this machine for")));
        let (_temp, ctx) = fixture(false, "[]");
        let results = JudgeCheck.check_with(&ctx, &|_| panic!("no key needed without consent"));
        assert_result(&results, CheckStatus::Warn, "remote judge configured but not enabled; run teff setup");
        let (_temp, ctx) = fixture(true, "['(']");
        let results = JudgeCheck.check_with(&ctx, &|_| panic!("invalid patterns disable remote"));
        assert_result(&results, CheckStatus::Fail, "invalid local.judge_redact pattern 1");
    }

    fn seed(ctx: &DoctorContext, remote: usize, unknown: usize, fallback: usize) {
        let project = teff_store::project::discover(&ctx.launch).unwrap();
        let library = teff_store::Library::open(&ctx.home).unwrap();
        let folder = library.touch(&project).unwrap();
        let db = teff_store::Db::open(&folder.join("teff.db")).unwrap();
        db.write(move |tx| {
            for i in 0..remote + fallback {
                tx.execute("INSERT INTO laya_answers (id,use_no,card_sha,card,question,kind,options,probabilities,decoded,checkpoint,cached,created_at,judge)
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
            let (_temp, ctx) = fixture(true, "[]");
            seed(&ctx, remote, unknown, fallback);
            let results = JudgeCheck.check_with(&ctx, &|_| true);
            assert_result(&results, if warns_remote { CheckStatus::Warn } else { CheckStatus::Ok }, &format!("({remote} questions, 7 days)"));
            assert_eq!(results.iter().any(|r| r.status == CheckStatus::Warn && r.detail.starts_with("fallback answers")), warns_fallback);
        }
    }

    #[test]
    fn judge_remote_without_model_warns_and_registration_is_present() {
        let (_temp, ctx) = fixture(true, "[]");
        std::fs::write(ctx.home.workflow_json(), "{}").unwrap();
        std::fs::write(ctx.home.config_toml(), "[local]\njudge='remote'\n").unwrap();
        assert_result(&JudgeCheck.check_with(&ctx, &|_| false), CheckStatus::Warn, "remote mode has no judge model");
        assert_eq!(default_checks().iter().filter(|check| check.name() == "judge").count(), 1);
    }
}
