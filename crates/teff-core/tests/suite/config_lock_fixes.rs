//! Lock and trust gaps of the layered loader (20/06, bug 28): one test per finding F1-F6.

use crate::config_common;

use config_common::{Env, got};
use teff_core::config::layers::{self, LayerKind};
use teff_core::config::schema::Registry;
use teff_core::config::{ConfigError, TrustState, trust_hash, trust_state};

fn lock(entries: &[&str]) -> String {
    let list: Vec<String> = entries.iter().map(|e| format!("\"{e}\"")).collect();
    format!("version = 2\n\n[policy]\nlock = [{}]\n", list.join(", "))
}

fn message(e: ConfigError) -> String {
    match e {
        ConfigError::At { msg, .. } => msg,
        other => panic!("expected an error with a position, got {other:?}"),
    }
}

fn builtin() -> Registry {
    Registry::builtin()
}

#[test]
fn f1_a_lock_on_a_name_in_both_files_checks_the_config_toml_copy() {
    let env = Env::new();
    env.global_toml(&lock(&["subagents.max"]));
    env.write_home("config.toml", "[subagents]\nmax = 2\n");
    env.write_project(".teff/config.toml", "[subagents]\nmax = 10\n");
    let e = env.layers(&[], &builtin()).unwrap_err();
    let msg = message(e);
    assert!(msg.contains("subagents.max") && msg.contains("locked"), "{msg}");
    assert!(env.try_load().is_err(), "the typed load refuses it too");
}

#[test]
fn f1_a_project_workflow_value_cannot_loosen_a_global_config_toml_lock() {
    let env = Env::new();
    env.global_toml(&lock(&["subagents.max"]));
    env.write_home("config.toml", "[subagents]\nmax = 2\n");
    env.project_toml("[subagents]\nmax = 3\n");
    let msg = message(env.layers(&[], &builtin()).unwrap_err());
    assert!(msg.contains("subagents.max") && msg.contains("locked"), "{msg}");
}

#[test]
fn f1_a_project_config_toml_value_cannot_loosen_a_global_workflow_lock() {
    let env = Env::new();
    env.global_toml(&format!("{}\n[subagents]\nmax = 2\n", lock(&["subagents.max"])));
    env.write_project(".teff/config.toml", "[subagents]\nmax = 10\n");
    assert!(env.layers(&[], &builtin()).is_err());
}

#[test]
fn f1_a_tighter_value_in_either_file_still_loads_and_syncs() {
    let env = Env::new();
    env.global_toml(&lock(&["subagents.max"]));
    env.write_home("config.toml", "[subagents]\nmax = 2\n");
    env.write_project(".teff/config.toml", "[subagents]\nmax = 1\n");
    assert!(env.layers(&[], &builtin()).is_ok());
    let (s, _) = env.try_load().unwrap();
    assert_eq!((s.config.subagents.max, s.workflow.subagents.max), (1, 1));
    // An unlocked file that sets nothing does not fail a lock held by the other one.
    env.write_project(".teff/config.toml", "");
    let (s, _) = env.try_load().unwrap();
    assert_eq!((s.config.subagents.max, s.workflow.subagents.max), (2, 2));
}

#[test]
fn f2_a_wildcard_lock_applies_to_every_matching_server() {
    let env = Env::new();
    env.global_toml(&lock(&["mcp.servers.*.trust_hints"]));
    env.write_home("config.toml", "[mcp.servers.a]\ncommand = \"a\"\n");
    env.write_project(".teff/config.toml", "[mcp.servers.a]\ncommand = \"a\"\ntrust_hints = true\n");
    let msg = message(env.layers(&[], &builtin()).unwrap_err());
    assert!(msg.contains("mcp.servers.a.trust_hints") && msg.contains("locked"), "{msg}");

    // A server only the project declares is held to the same lock.
    env.write_home("config.toml", "");
    env.write_project(".teff/config.toml", "[mcp.servers.b]\ncommand = \"b\"\ntrust_hints = true\n");
    let msg = message(env.layers(&[], &builtin()).unwrap_err());
    assert!(msg.contains("mcp.servers.b.trust_hints"), "{msg}");

    env.write_project(".teff/config.toml", "[mcp.servers.b]\ncommand = \"b\"\n");
    assert!(env.layers(&[], &builtin()).is_ok(), "a server that leaves the key at its default passes");
}

#[test]
fn f2_a_lock_on_an_array_of_tables_applies_to_every_element() {
    let env = Env::new();
    env.global_toml(&lock(&["hooks.fail_closed"]));
    env.write_home("config.toml", "[[hooks]]\nevent = \"pre_tool\"\nrun = \"g.sh\"\nfail_closed = true\n");
    env.write_project(".teff/config.toml", "[[hooks]]\nevent = \"pre_tool\"\nrun = \"p.sh\"\n");
    let msg = message(env.layers(&[], &builtin()).unwrap_err());
    assert!(msg.contains("hooks") && msg.contains("fail_closed") && msg.contains("locked"), "{msg}");

    env.write_project(".teff/config.toml", "[[hooks]]\nevent = \"pre_tool\"\nrun = \"p.sh\"\nfail_closed = true\n");
    assert!(env.layers(&[], &builtin()).is_ok());
}

#[test]
fn f2_a_lock_that_names_nothing_warns_with_the_entry() {
    let env = Env::new();
    env.global_toml(&lock(&["mcp.servers.*.trust_hints"]));
    let l = env.layers(&[], &builtin()).unwrap();
    assert!(
        l.warnings.iter().any(|w| w.contains("mcp.servers.*.trust_hints")),
        "{:?}",
        l.warnings
    );
}

#[test]
fn f3_a_project_ask_list_cannot_drop_a_global_entry() {
    let env = Env::new();
    env.global_toml(&lock(&["permissions.ask"]));
    env.write_home("config.toml", "[permissions]\nask = [\"shell(*)\", \"write(*)\"]\n");
    env.write_project(".teff/config.toml", "[permissions]\nask = []\n");
    let msg = message(env.layers(&[], &builtin()).unwrap_err());
    assert!(msg.contains("permissions.ask") && msg.contains("locked"), "{msg}");

    env.write_project(".teff/config.toml", "[permissions]\nask = [\"shell(*)\", \"write(*)\", \"read(secret*)\"]\n");
    assert!(env.layers(&[], &builtin()).is_ok(), "adding an entry is stricter");
    env.write_project(".teff/config.toml", "[permissions]\nask = [\"shell(*)\"]\n");
    assert!(env.layers(&[], &builtin()).is_err(), "dropping one entry is looser");
}

#[test]
fn f3_an_mcp_ask_list_is_a_superset_lock_and_an_allow_list_stays_a_subset_lock() {
    let env = Env::new();
    env.global_toml(&lock(&["mcp.servers.*.ask", "permissions.allow"]));
    env.write_home("config.toml", "[mcp.servers.a]\ncommand = \"a\"\nask = [\"t1\", \"t2\"]\n");
    env.write_project(".teff/config.toml", "[mcp.servers.a]\ncommand = \"a\"\nask = [\"t1\"]\n");
    let msg = message(env.layers(&[], &builtin()).unwrap_err());
    assert!(msg.contains("mcp.servers.a.ask"), "{msg}");

    env.write_project(".teff/config.toml", "[mcp.servers.a]\ncommand = \"a\"\nask = [\"t1\", \"t2\", \"t3\"]\n");
    assert!(env.layers(&[], &builtin()).is_ok());
    // Allow lists still lock as a subset: a shorter list is stricter, an added entry is looser.
    env.write_project(".teff/config.toml", "[permissions]\nallow = [\"read(*)\"]\n");
    assert!(env.layers(&[], &builtin()).is_ok());
    env.write_project(".teff/config.toml", "[permissions]\nallow = [\"read(*)\", \"shell(*)\"]\n");
    assert!(env.layers(&[], &builtin()).is_err());
}

#[test]
fn f4_a_project_chosen_preset_cannot_loosen_a_lock_with_no_global_value() {
    let env = Env::new();
    env.global_toml(&lock(&["review.diff_check"]));
    env.project_toml("preset = \"docs\"\n");
    let msg = message(env.layers(&[], &builtin()).unwrap_err());
    assert!(msg.contains("review.diff_check") && msg.contains("locked"), "{msg}");

    // A session-named preset is held to the lock the same way.
    env.project_toml("");
    assert!(env.layers(&[("preset", "docs")], &builtin()).is_err());
    // A preset that does not loosen it still loads.
    env.project_toml("preset = \"strict\"\n");
    assert!(env.layers(&[], &builtin()).is_ok());
}

#[test]
fn f4_a_preset_the_global_file_names_is_part_of_the_floor() {
    let env = Env::new();
    env.global_toml("preset = \"docs\"\n\n[policy]\nlock = [\"review.diff_check\"]\n");
    let l = env.layers(&[], &builtin()).unwrap();
    assert_eq!(got(&l, "workflow.review.diff_check").1, LayerKind::Preset);
}

#[test]
fn f5_a_project_named_preset_waits_for_approval_on_its_trusted_keys() {
    let env = Env::new();
    env.project_toml("preset = \"docs\"\n");
    assert!(trust_hash(env.root()).is_some(), "the preset's trusted keys are on the trust surface");
    assert!(matches!(trust_state(&env.library, &env.project).unwrap(), TrustState::NeedsApproval { .. }));

    let l = layers::load_layers_with(&env.home, env.root(), &[], &builtin()).unwrap();
    assert_ne!(got(&l, "workflow.checks.test_at_end").1, LayerKind::Preset);
    assert_eq!(got(&l, "workflow.checks.test_at_end").0.as_str(), Some("affected"));
    // Keys off the trust surface still come from the preset.
    assert_eq!(got(&l, "workflow.review.diff_check").1, LayerKind::Preset);
    let (s, _) = env.try_load().unwrap();
    assert_eq!(s.workflow.checks.test_at_end, "affected");

    env.approve();
    assert_eq!(trust_state(&env.library, &env.project).unwrap(), TrustState::Trusted);
    let (s, _) = env.try_load().unwrap();
    assert_eq!(s.workflow.checks.test_at_end, "off");
}

#[test]
fn f5_a_preset_that_sets_no_trusted_key_needs_no_approval() {
    let env = Env::new();
    env.project_toml("preset = \"none\"\n");
    assert!(trust_hash(env.root()).is_none());
}

#[test]
fn f6_project_vars_wait_for_approval_and_change_the_trust_hash() {
    // Read of the path: `vars.*` is not a trusted row and `vars` was not in the surface, so a project
    // value fed the templates of approved `checks.*` keys with no new approval.
    let env = Env::new();
    env.project_toml("[vars]\ntarget = \"one\"\n");
    let first = trust_hash(env.root()).expect("project vars are on the trust surface");
    let l = layers::load_layers_with(&env.home, env.root(), &[], &builtin()).unwrap();
    assert!(l.get("workflow.vars.target").is_none(), "unapproved project vars are filtered");

    env.approve();
    // `load_layers_with` filters whenever a surface exists; the approved path is the trusted loader and the typed load.
    let l = env.layers(&[], &builtin()).unwrap();
    assert!(l.get("workflow.vars.target").is_some());

    env.project_toml("[vars]\ntarget = \"two\"\n");
    assert_ne!(trust_hash(env.root()).unwrap(), first, "a changed value asks again");
    let l = layers::load_layers_with(&env.home, env.root(), &[], &builtin()).unwrap();
    assert!(l.get("workflow.vars.target").is_none());
}
