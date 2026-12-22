//! Permission policy: modes, classification, rules, allow-always, yolo (plan 13, 14, 27).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_store::{Library, TeffHome};

use crate::engine::EngineBuilder;
use crate::hard_gate::{self, HardCx};
use crate::hooks::HookDecision;
use crate::learned::{LearnError, LearnedStore, signature_of};
use crate::overrides::{OverrideGate, Refused, RuleId};
use crate::permission::{Approval, PermissionRequest, Permissions, Verdict};
use crate::protocol::{ApprovalDecision, PermissionMode};
use crate::session::Prepared;
use crate::tool::{Action, ActionKind};

mod classify;
mod git_commit;
mod git_push;
mod learn;
mod parse;
pub(crate) mod paths;
mod refusal;
mod rules;
mod seen;
mod store;

pub use classify::{Cell, Class, PathCx, cell, classify_command};
pub use parse::{Segment, ShellKind, Unparseable, parse};
pub(crate) use parse::split_hook_args;
pub(crate) use seen::{dynamic_texts as seen_dynamic_texts, judged_segments as seen_judged, segments as seen_segments};

pub(crate) fn rules_glob(pat: &str, text: &str) -> bool {
    rules::glob_match(pat, text, false)
}

use classify::{known_program, stricter};
use parse::parse as parse_shell;
use rules::Rule;

pub trait RiskOracle: Send + Sync {
    fn shell_risk<'a>(&'a self, command: &'a str) -> BoxFuture<'a, Option<Risk>>;
    /// False while nothing can answer; the reader then acts as if no oracle is set.
    fn ready(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Risk {
    ReadOnly,
    Writes,
    Destructive,
}

pub trait McpDecider: Send + Sync {
    fn decide(&self, server: &str, tool: &str) -> McpSetting;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpSetting {
    Allow,
    Ask,
    Deny,
}

/// What the class table and the manual lists made of one action.
struct Step {
    cell: Cell,
    used_rule: bool,
    /// A Never cell from a yolo limit or an MCP deny; not overridable.
    hard_never: bool,
}

pub struct Policy {
    root: PathBuf,
    home: TeffHome,
    project_id: String,
    project_name: String,
    deny: Vec<Rule>,
    ask: Vec<Rule>,
    allow: Vec<Rule>,
    git_push: String,
    git: crate::config::Git,
    warnings: Vec<String>,
    mode: Mutex<PermissionMode>,
    yolo_confirmed_at: Mutex<Option<i64>>,
    remembered: Mutex<Vec<String>>,
    risk: Mutex<Option<Arc<dyn RiskOracle>>>,
    mcp: Mutex<Option<Arc<dyn McpDecider>>>,
    learned: Mutex<Option<Arc<LearnedStore>>>,
    overrides: Mutex<Option<Arc<OverrideGate>>>,
    learn_unpinned: AtomicBool,
}

pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let policy = Arc::new(Policy::from_prepared(p));
    b.permissions(policy.clone());
    b.put(policy);
    let runner = Arc::new(crate::hookrun::HookRunner::from_prepared(p, b.db().cloned()));
    b.hook(runner.clone());
    b.put(runner);
}

/// After `commands::install`: opens the learned store, installs the override gate, hands both to the policy.
pub fn install_late(b: &mut EngineBuilder, p: &Prepared) {
    let store = Arc::new(LearnedStore::open(&p.project.root, &p.home, &p.project.id));
    let gate = crate::overrides::install(b, p);
    if let Some(policy) = b.get::<Policy>() {
        policy.set_learned(store.clone());
        policy.set_override_gate(gate);
    }
    b.put(store);
}

impl Policy {
    pub fn from_prepared(p: &Prepared) -> Self {
        let stored = p.library.mode(&p.project.id).ok().flatten();
        let (mode, yolo_at) = match stored {
            Some((m, at)) => (
                store::parse_mode(&m).unwrap_or(config_mode(&p.settings.config.permissions.mode)),
                at,
            ),
            None => (config_mode(&p.settings.config.permissions.mode), None),
        };
        let remembered = p.library.rules(&p.project.id).unwrap_or_default();
        let mut warnings = Vec::new();
        let perms = &p.settings.config.permissions;
        Self {
            root: p.project.root.clone(),
            home: p.home.clone(),
            project_id: p.project.id.clone(),
            project_name: p.project.name.clone(),
            deny: parse_list(&perms.deny, &mut warnings),
            ask: parse_list(&perms.ask, &mut warnings),
            allow: parse_list(&perms.allow, &mut warnings),
            git_push: p.settings.workflow.git.push.clone(),
            git: p.settings.workflow.git.clone(),
            warnings,
            mode: Mutex::new(mode),
            yolo_confirmed_at: Mutex::new(yolo_at),
            remembered: Mutex::new(remembered),
            risk: Mutex::new(None),
            mcp: Mutex::new(None),
            learned: Mutex::new(None),
            overrides: Mutex::new(None),
            learn_unpinned: AtomicBool::new(false),
        }
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn set_learned(&self, s: Arc<LearnedStore>) {
        *self.learned.lock().unwrap_or_else(|p| p.into_inner()) = Some(s);
    }

    pub fn set_override_gate(&self, g: Arc<OverrideGate>) {
        *self.overrides.lock().unwrap_or_else(|p| p.into_inner()) = Some(g);
    }

    pub fn learned(&self) -> Option<Arc<LearnedStore>> {
        self.learned.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// True once an approval could not be learned because the project file is unpinned.
    pub fn learn_unpinned(&self) -> bool {
        self.learn_unpinned.load(Ordering::SeqCst)
    }

    pub fn set_risk_oracle(&self, o: Arc<dyn RiskOracle>) {
        *self.risk.lock().unwrap_or_else(|p| p.into_inner()) = Some(o);
    }

    pub fn set_mcp_decider(&self, d: Arc<dyn McpDecider>) {
        *self.mcp.lock().unwrap_or_else(|p| p.into_inner()) = Some(d);
    }

    pub fn classify(&self, a: &Action) -> Vec<Class> {
        classify::classify_action(a, ShellKind::native(), &self.cx())
    }

    fn cx(&self) -> PathCx<'_> {
        PathCx {
            root: &self.root,
            home: self.home.root(),
        }
    }

    fn mode(&self) -> PermissionMode {
        *self.mode.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn lib(&self) -> teff_store::Result<Library> {
        Library::open(&self.home)
    }
}

#[cfg(any(test, feature = "testing"))]
impl Policy {
    pub fn set_lists(&mut self, deny: &[&str], ask: &[&str], allow: &[&str]) {
        let mut warnings = Vec::new();
        self.deny = parse_list(&owned(deny), &mut warnings);
        self.ask = parse_list(&owned(ask), &mut warnings);
        self.allow = parse_list(&owned(allow), &mut warnings);
        self.warnings.extend(warnings);
    }

    pub fn set_git_push(&mut self, v: &str) {
        self.git_push = v.into();
    }

    pub fn force_mode(&self, mode: PermissionMode) {
        *self.mode.lock().unwrap_or_else(|p| p.into_inner()) = mode;
    }

    pub fn home_root(&self) -> &Path {
        self.home.root()
    }

    pub fn project_root(&self) -> &Path {
        &self.root
    }
}

#[cfg(any(test, feature = "testing"))]
fn owned(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

impl Permissions for Policy {
    fn check<'a>(&'a self, req: &'a PermissionRequest<'a>) -> BoxFuture<'a, Verdict> {
        Box::pin(async move { self.check_inner(req, None).await })
    }

    fn check_in<'a>(&'a self, session: &'a str, req: &'a PermissionRequest<'a>) -> BoxFuture<'a, Verdict> {
        Box::pin(async move { self.check_inner(req, Some(session)).await })
    }

    // [SOT:perm:observe] an approval answer feeds the learned store, except for overridable refusals.
    fn observe(&self, req: &PermissionRequest<'_>, decision: ApprovalDecision) {
        let Some(store) = self.learned() else {
            return;
        };
        let (shell, cx) = (ShellKind::native(), self.cx());
        for a in req.actions {
            if !self.refusals_for(a, req, shell, &cx).is_empty() {
                continue;
            }
            let Some(sig) = signature_of(a, req.tool, shell, &cx) else {
                continue;
            };
            if let Err(LearnError::Unpinned) = store.observe(&sig, decision) {
                self.learn_unpinned.store(true, Ordering::SeqCst);
            }
        }
    }

    fn remember(&self, req: &PermissionRequest<'_>) {
        if self.learned().is_some() {
            return;
        }
        let (shell, cx) = (ShellKind::native(), self.cx());
        let mut rec = self.remembered.lock().unwrap_or_else(|p| p.into_inner());
        for a in req.actions {
            if !self.refusals_for(a, req, shell, &cx).is_empty() {
                continue;
            }
            for rule in store::remember_rules(a, req.tool, req.root) {
                rec.push(rule.clone());
                if let Ok(lib) = self.lib() {
                    let _ = lib.add_rule(&self.project_id, &rule);
                }
            }
        }
    }

    fn initial_mode(&self) -> PermissionMode {
        self.mode()
    }

    fn set_mode(&self, mode: PermissionMode) -> Result<(), String> {
        if mode == PermissionMode::Yolo
            && self
                .yolo_confirmed_at
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none()
        {
            return Err(format!(
                "yolo was never confirmed for {}; next: run /mode yolo and confirm once",
                self.project_name
            ));
        }
        let confirmed = self
            .yolo_confirmed_at
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some();
        if let Ok(lib) = self.lib() {
            lib.set_mode(&self.project_id, store::mode_str(mode), confirmed)
                .map_err(|e| e.to_string())?;
        }
        *self.mode.lock().unwrap_or_else(|p| p.into_inner()) = mode;
        Ok(())
    }

    fn needs_confirm(&self, mode: PermissionMode) -> Option<String> {
        if mode != PermissionMode::Yolo {
            return None;
        }
        if self
            .yolo_confirmed_at
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
        {
            return None;
        }
        Some(format!(
            "yolo: no prompts inside {}; deletes outside it and branch deletion stay refused. enter yolo?",
            self.project_name
        ))
    }

    fn confirm_mode(&self, mode: PermissionMode) {
        if mode != PermissionMode::Yolo {
            return;
        }
        let now = teff_store::now_ms();
        *self.yolo_confirmed_at.lock().unwrap_or_else(|p| p.into_inner()) = Some(now);
        let current = self.mode();
        if let Ok(lib) = self.lib() {
            let _ = lib.set_mode(&self.project_id, store::mode_str(current), true);
        }
    }
}

impl Policy {
    // [SOT:perm:order] protected, hard gate, hook deny, class table with learned approvals, deny rules, then overridable refusals.
    async fn check_inner(&self, req: &PermissionRequest<'_>, session: Option<&str>) -> Verdict {
        let mode = req.mode;
        let shell = ShellKind::native();
        let cx = self.cx();

        // 1. non-overridable denials: protected paths, hard gate, hook deny
        for a in req.actions {
            if let Some(reason) = protected_reason(a, &self.root, self.home.root(), shell, &cx) {
                return Verdict::Deny { reason };
            }
        }
        let user_home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from);
        let hard_cx = HardCx {
            root: &self.root,
            teff_home: self.home.root(),
            user_home: user_home.as_deref(),
            extra_roots: &[],
        };
        for a in req.actions {
            if let Some(hard) = hard_gate::refuse(a, shell, &hard_cx) {
                return Verdict::Deny { reason: hard.reason };
            }
        }
        if req.hook == Some(HookDecision::Deny) {
            return Verdict::Deny {
                reason: "denied by a hook".into(),
            };
        }

        let mut worst = Cell::Allow;
        let mut never_why: Option<String> = None;
        let mut ask_why = String::new();
        let mut by = Approval::Mode;
        let mut refusals: Vec<Refused> = Vec::new();

        for a in req.actions {
            let mut classes = classify::classify_for_tool(a, req.tool, shell, &cx);
            let (ask_before, by_before) = (ask_why.clone(), by);
            let v = self.steps_3_to_6(a, req, mode, shell, &classes, &mut never_why, &mut ask_why, &mut by);

            // 3. overridable refusals wait for `settle`; a grant makes the action's cell Allow
            let found = self.refusals_for(a, req, shell, &cx);
            if !found.is_empty() && !v.hard_never {
                (ask_why, by) = (ask_before, by_before);
                refusals.extend(found);
                continue;
            }
            worst = stricter(worst, v.cell);
            if v.used_rule {
                by = Approval::Rule;
            }

            // 7. oracle
            if let Some(cmd) = a.command.as_deref()
                && needs_oracle(a, shell, &cx)
                && !self.learned_allows(a, req.tool, mode, shell, &cx)
            {
                    let risk = self.risk.lock().unwrap_or_else(|p| p.into_inner()).clone();
                    if let Some(oracle) = risk.filter(|o| o.ready()) {
                        match oracle.shell_risk(cmd).await {
                            Some(Risk::Destructive) => {
                                if let Ok(segs) = seen::judged_segments(cmd, shell) {
                                    classes = segs
                                        .iter()
                                        .map(|s| classify::as_delete(s, &cx))
                                        .collect();
                                    let raised = self.steps_3_to_6(
                                        a,
                                        req,
                                        mode,
                                        shell,
                                        &classes,
                                        &mut never_why,
                                        &mut ask_why,
                                        &mut by,
                                    );
                                    worst = stricter(worst, raised.cell);
                                }
                            }
                            None => {
                                worst = stricter(worst, Cell::Ask);
                                if ask_why.is_empty() {
                                    ask_why = refusal::ask_phrase(&Class::Unknown, a, shell, &cx);
                                }
                            }
                            Some(Risk::ReadOnly | Risk::Writes) => {}
                        }
                    }
            }
        }

        // 4. a Never cell from any other class is a plain Deny, before any token is consumed
        if worst == Cell::Never {
            return Verdict::Deny {
                reason: never_why.unwrap_or_else(|| "yolo limit; next: switch to manual or auto mode with /mode, or ask the user to run it".into()),
            };
        }

        // a deny rule is final: refused before the gate, so nobody is asked and no token or grant applies
        if let Some(r) = refusals.iter().find(|r| matches!(r.rule, RuleId::DenyRule(_))) {
            return Verdict::Deny { reason: r.detail.clone() };
        }

        // 5. overridable refusals go through the override gate; a grant makes those actions Allow
        if !refusals.is_empty() {
            let gate = self.overrides.lock().unwrap_or_else(|p| p.into_inner()).clone();
            match refusal::settle(gate.as_deref(), refusals, req.role, session).await {
                refusal::Settled::Deny(reason) => return Verdict::Deny { reason },
                refusal::Settled::Ask(reason) => return Verdict::Ask { reason },
                refusal::Settled::Proceed => by = Approval::Rule,
            }
        }

        let mut verdict = match worst {
            Cell::Allow => Verdict::Allow { by },
            Cell::Ask => Verdict::Ask {
                reason: if ask_why.is_empty() {
                    "ask".into()
                } else {
                    ask_why
                },
            },
            Cell::Never => unreachable!(),
        };

        // 6. hook ask / Action::ask
        if req.hook == Some(HookDecision::Ask) {
            verdict = Verdict::Ask {
                reason: match verdict {
                    Verdict::Ask { reason } => reason,
                    _ => "a hook asked for approval".into(),
                },
            };
        }
        for a in req.actions {
            if let Some(reason) = a.ask.clone() {
                let inside = action_inside(a, &self.root, shell, &cx);
                if mode != PermissionMode::Yolo || !inside {
                    verdict = Verdict::Ask { reason };
                }
            }
        }
        verdict
    }

    #[allow(clippy::too_many_arguments)]
    fn steps_3_to_6(
        &self,
        a: &Action,
        req: &PermissionRequest<'_>,
        mode: PermissionMode,
        shell: ShellKind,
        classes: &[Class],
        never_why: &mut Option<String>,
        ask_why: &mut String,
        by: &mut Approval,
    ) -> Step {
        let ask_was_empty = ask_why.is_empty();
        let mut cell = Cell::Allow;
        let mut hard_never = false;
        for c in classes {
            let this = class_cell(c, mode, a, &self.git_push);
            // The External Never is `git.push = never`, an overridable refusal reported by `refusals_for`.
            if this == Cell::Never && !matches!(c, Class::External) {
                hard_never = true;
                if never_why.is_none() {
                    *never_why = Some(never_reason(c, a));
                }
            }
            if this == Cell::Ask && ask_why.is_empty() {
                *ask_why = refusal::ask_phrase(c, a, shell, &self.cx());
            }
            cell = stricter(cell, this);
        }

        // MCP deny is a Deny, expressed as Never here then rewritten by caller? Use Ask/Allow
        // from mcp setting instead of the table.
        for c in classes {
            if let Class::Mcp { server, tool } = c {
                match self.mcp_cell(server, tool, mode) {
                    Cell::Never => {
                        cell = Cell::Never;
                        hard_never = true;
                        *never_why = Some(format!("mcp {server}/{tool} denied; next: allow it with permissions.mcp in config.toml or use another tool"));
                    }
                    other => {
                        if other == Cell::Ask && ask_why.is_empty() {
                            *ask_why = refusal::ask_phrase(c, a, shell, &self.cx());
                        }
                        cell = stricter(cell, other);
                    }
                }
            }
        }

        let mut used_rule = false;
        if cell == Cell::Never {
            return Step { cell, used_rule, hard_never };
        }

        // learned approvals lower a first-time Ask; a bare `*` ask rule is a default, not a decision
        let learned = cell == Cell::Ask && self.learned_allows(a, req.tool, mode, shell, &self.cx());
        if learned {
            cell = Cell::Allow;
        }

        // 5. manual-only ask/allow lists
        if mode == PermissionMode::Manual {
            if self.matching_ask(a, req.tool, shell, learned).is_some() {
                cell = Cell::Ask;
                if ask_why.is_empty() {
                    *ask_why = classes
                        .first()
                        .map_or_else(|| "ask".to_string(), |c| refusal::ask_phrase(c, a, shell, &self.cx()));
                }
            } else if cell == Cell::Ask
                && (self.matching_allow(a, req.tool, shell).is_some() || self.remembered_match(a, req.tool))
            {
                cell = Cell::Allow;
                used_rule = true;
                *by = Approval::Rule;
            }
        }
        if learned && cell == Cell::Allow {
            used_rule = true;
            *by = Approval::Rule;
            if ask_was_empty {
                ask_why.clear();
            }
        }
        Step { cell, used_rule, hard_never }
    }

    fn learned_allows(&self, a: &Action, tool: &str, mode: PermissionMode, shell: ShellKind, cx: &PathCx<'_>) -> bool {
        if mode == PermissionMode::Yolo {
            return false;
        }
        self.learned().is_some_and(|store| learn::learned_hit(&store, a, tool, shell, cx))
    }

    /// True when any action of the request meets a deny rule or an overridable refusal (push kind, default branch, `git.push = never`).
    pub(crate) fn refuses(&self, req: &PermissionRequest<'_>) -> bool {
        let (shell, cx) = (ShellKind::native(), self.cx());
        req.actions.iter().any(|a| !self.refusals_for(a, req, shell, &cx).is_empty())
    }

    /// The refusals of one action: a deny rule, which is final, then the overridable push kind, default branch and `git.push = never`.
    fn refusals_for(&self, a: &Action, req: &PermissionRequest<'_>, shell: ShellKind, cx: &PathCx<'_>) -> Vec<Refused> {
        let mut out = Vec::new();
        let mut add = |rule: RuleId, detail: String| out.push(refusal::refused(a, &self.root, rule, detail));
        if let Some(rule) = self.matching_deny(a, req.tool, shell) {
            add(RuleId::DenyRule(rule.clone()), format!("deny rule {rule}; next: remove the rule from permissions.deny in config.toml, or choose another action"));
        }
        if let Some(reason) = git_push::refuse(a, shell, &self.root, &self.git) {
            add(RuleId::GitPushKind, reason);
        }
        if let Some(reason) = git_commit::refuse(a, shell, &self.root, &self.git) {
            add(RuleId::GitProtectDefault, reason);
        }
        let push_never = classify::classify_action(a, shell, cx)
            .iter()
            .any(|c| matches!(c, Class::External) && class_cell(c, req.mode, a, &self.git_push) == Cell::Never);
        if push_never {
            add(RuleId::GitPushNever, "git push is refused (workflow.git.push = never)".into());
        }
        out
    }

    fn mcp_for(&self, server: &str, tool: &str) -> McpSetting {
        match self.mcp.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            Some(d) => d.decide(server, tool),
            None => McpSetting::Ask,
        }
    }

    fn mcp_cell(&self, server: &str, tool: &str, mode: PermissionMode) -> Cell {
        match (mode, self.mcp_for(server, tool)) {
            (_, McpSetting::Deny) => Cell::Never,
            (PermissionMode::Yolo, _) => Cell::Allow,
            (_, McpSetting::Allow) => Cell::Allow,
            (_, McpSetting::Ask) => Cell::Ask,
        }
    }

    fn matching_deny(&self, a: &Action, tool: &str, shell: ShellKind) -> Option<String> {
        self.deny.iter().find(|r| rule_matches(r, a, tool, shell, true, &self.root)).map(|r| r.raw.clone())
    }

    fn matching_ask(&self, a: &Action, tool: &str, shell: ShellKind, skip_bare: bool) -> Option<String> {
        self.ask
            .iter()
            .filter(|r| !(skip_bare && learn::bare_star(r)))
            .find(|r| rule_matches(r, a, tool, shell, true, &self.root))
            .map(|r| r.raw.clone())
    }

    fn matching_allow(&self, a: &Action, tool: &str, shell: ShellKind) -> Option<String> {
        self.allow.iter().find(|r| rule_matches(r, a, tool, shell, false, &self.root)).map(|r| r.raw.clone())
    }

    fn remembered_match(&self, a: &Action, tool: &str) -> bool {
        let rec = self.remembered.lock().unwrap_or_else(|p| p.into_inner());
        store::remembered_by(&rec, a, tool, &self.root)
    }
}

fn config_mode(m: &crate::config::PermissionMode) -> PermissionMode {
    match m {
        crate::config::PermissionMode::Manual => PermissionMode::Manual,
        crate::config::PermissionMode::Auto => PermissionMode::Auto,
    }
}

fn parse_list(list: &[String], warnings: &mut Vec<String>) -> Vec<Rule> {
    let mut out = Vec::new();
    for raw in list {
        match rules::parse_rule(raw) {
            Some(r) => out.push(r),
            None => warnings.push(format!("unparseable permission rule: {raw}")),
        }
    }
    out
}

fn class_cell(c: &Class, mode: PermissionMode, a: &Action, git_push: &str) -> Cell {
    if matches!(c, Class::External) && matches!(a.kind, ActionKind::Repo | ActionKind::Ci) {
        return if a.tool.as_deref() == Some("status") { Cell::Allow } else { Cell::Ask };
    }
    if matches!(c, Class::External) && is_git_push(a) && mode == PermissionMode::Auto {
        return classify::git_push_cell(git_push);
    }
    if let Class::Mcp { .. } = c {
        return Cell::Allow;
    }
    classify::cell(c, mode)
}

fn is_git_push(a: &Action) -> bool {
    [a.command.as_deref(), a.source_command.as_deref()]
        .into_iter()
        .flatten()
        .any(|cmd| classify::is_git_push_cmd(cmd, ShellKind::native()))
}

// [SOT:help:refusal] a refusal reads `{reason}; next: {step}`; the transcript prints `denied  <target> (<reason>)`.
fn never_reason(c: &Class, a: &Action) -> String {
    match c {
        Class::DeleteOut => "outside project, yolo limit; next: run the delete yourself outside the session".into(),
        Class::GitDestructive => {
            let label = a
                .command
                .as_deref()
                .map_or("history rewrite", |cmd| classify::git_destructive_label(cmd, ShellKind::native()));
            format!("{label}, yolo limit; next: ask the user to run it")
        }
        _ => "yolo limit; next: switch to manual or auto mode with /mode, or ask the user to run it".into(),
    }
}

fn action_inside(a: &Action, root: &Path, shell: ShellKind, cx: &PathCx<'_>) -> bool {
    if a.paths.iter().any(|p| !paths::is_inside(&paths::resolve(p, root), root)) {
        return false;
    }
    let classes = classify::classify_action(a, shell, cx);
    !classes.iter().any(|c| {
        matches!(
            c,
            Class::ReadOut | Class::WriteOut | Class::DeleteOut | Class::External | Class::Unknown
        )
    })
}

fn needs_oracle(a: &Action, shell: ShellKind, cx: &PathCx<'_>) -> bool {
    let Some(cmd) = a.command.as_deref() else {
        return false;
    };
    let Ok(segs) = seen::judged_segments(cmd, shell) else {
        return false;
    };
    segs.iter().any(|s| {
        let classes = classify::classify_segment(s, cx);
        classes.contains(&Class::ShellSafe) && !known_program(&s.program)
    })
}

/// Why an agent may not Read or Search the credentials file.
const CREDENTIALS_REASON: &str = "the credentials file is not readable by agents";

// [SOT:creds:agent-guard] Read and Search never reach the credentials file, in every mode, before any rule.
fn protected_reason(a: &Action, root: &Path, home: &Path, shell: ShellKind, cx: &PathCx<'_>) -> Option<String> {
    if matches!(a.kind, ActionKind::Read | ActionKind::Search) {
        let search = a.kind == ActionKind::Search;
        return a
            .paths
            .iter()
            .any(|p| paths::credentials_guarded(p, search, root, home))
            .then(|| CREDENTIALS_REASON.to_string());
    }
    if !matches!(a.kind, ActionKind::Write | ActionKind::Delete | ActionKind::Shell) {
        return None;
    }
    let mut paths: Vec<PathBuf> = a.paths.clone();
    if a.kind == ActionKind::Shell
        && let Some(cmd) = a.command.as_deref()
        && let Ok(segs) = seen::segments(cmd, shell)
    {
                for s in segs {
                    for r in &s.redir_writes {
                        paths.push(PathBuf::from(r));
                    }
                    if classify::classify_segment(&s, cx)
                        .iter()
                        .any(|c| matches!(c, Class::DeleteIn | Class::DeleteOut | Class::WriteIn | Class::WriteOut))
                    {
                        for arg in &s.args {
                            if paths::looks_like_path(arg) {
                                paths.push(PathBuf::from(arg));
                            }
                        }
                    }
                }
    }
    for p in paths {
        if let Some(why) = paths::write_denied(&p, root, home) {
            return Some(format!("{why} is not writable"));
        }
    }
    None
}

fn rule_matches(rule: &Rule, a: &Action, tool: &str, shell: ShellKind, deny: bool, root: &Path) -> bool {
    if !tool_applies(&rule.tool, a, tool) {
        return false;
    }
    let ci = cfg!(windows) && a.kind != ActionKind::Shell && a.kind != ActionKind::Mcp;
    match a.kind {
        ActionKind::Shell => {
            let lines = command_lines(a, shell);
            if deny {
                rules::shell_deny(&rule.pattern, &lines)
            } else {
                rules::shell_allow(&rule.pattern, &lines)
            }
        }
        ActionKind::Mcp => {
            let t = format!(
                "{}/{}",
                a.server.as_deref().unwrap_or(""),
                a.tool.as_deref().unwrap_or("")
            );
            rules::glob_match(&rule.pattern, &t, false)
        }
        ActionKind::Repo | ActionKind::Ci => {
            rules::glob_match(&rule.pattern, a.tool.as_deref().unwrap_or(""), false)
        }
        _ => file_targets_match(rule, a, root, ci),
    }
}

// A rule reads the command that runs and the one the model wrote, each as written and as it runs.
fn command_lines(a: &Action, shell: ShellKind) -> Vec<rules::Line> {
    let mut cmds: Vec<&str> = a.command.as_deref().into_iter().collect();
    if let Some(source) = a.source_command.as_deref()
        && !cmds.contains(&source)
    {
        cmds.push(source);
    }
    if cmds.is_empty() {
        cmds.push("");
    }
    cmds.into_iter()
        .map(|cmd| rules::Line {
            whole: cmd.to_string(),
            written: parse_shell(cmd, shell).unwrap_or_default(),
            seen: seen::entries(cmd, shell, true).unwrap_or_default(),
        })
        .collect()
}

fn file_targets_match(rule: &Rule, a: &Action, root: &Path, ci: bool) -> bool {
    if a.paths.is_empty() {
        return rule.pattern == "*";
    }
    a.paths.iter().any(|p| {
        let abs = paths::resolve(p, root).display().to_string().replace('\\', "/");
        let rel = paths::rel_path(p, root).unwrap_or_else(|| abs.clone());
        rules::glob_match(&rule.pattern, &abs, ci) || rules::glob_match(&rule.pattern, &rel, ci)
    })
}

fn tool_applies(rule_tool: &str, a: &Action, req_tool: &str) -> bool {
    if a.kind == ActionKind::Internal {
        return false;
    }
    let t = rule_tool.to_ascii_lowercase();
    match t.as_str() {
        "read" => a.kind == ActionKind::Read,
        "search" => a.kind == ActionKind::Search,
        "edit" | "write" => matches!(a.kind, ActionKind::Write | ActionKind::Delete),
        "shell" => a.kind == ActionKind::Shell,
        "mcp" => a.kind == ActionKind::Mcp,
        "repo" => a.kind == ActionKind::Repo,
        "ci" => a.kind == ActionKind::Ci,
        _ => t.eq_ignore_ascii_case(req_tool),
    }
}
