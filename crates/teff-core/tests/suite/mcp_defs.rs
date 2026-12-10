//! Server definitions: sources, merge, trust, write-back and `teff mcp add | rm`.

use crate::mcp_common;

use mcp_common::*;
use teff_core::mcp::{AddRequest, ServerSource, add_server, decide, load_defs, remove_server};
use teff_core::policy::McpSetting;

#[test]
fn servers_merge_from_both_config_files_and_mcp_json_off_until_enabled() {
    let env = Env::new();
    env.write_global(
        "[mcp.servers.docs]\ncommand = 'docs-server'\n\n[mcp.servers.git]\ncommand = 'git-mcp'\nenabled = true\n",
    );
    env.write_project(".teff/config.toml", "[mcp.servers.git]\nargs = ['--repo', '.']\n");
    env.write_project(
        ".teff/mcp.json",
        r#"{"servers": {"web": {"url": "https://example.com/mcp", "enabled": true, "default": "deny"}}}"#,
    );
    let mut p = env.prepare();
    p.approve_trust().unwrap();
    let (defs, warnings) = load_defs(&p.settings, &p.home, &p.project.root);
    assert!(warnings.is_empty(), "{warnings:?}");
    let names: Vec<_> = defs.iter().map(|d| (d.name.as_str(), d.kind, d.enabled)).collect();
    assert_eq!(
        names,
        [
            ("docs", ServerSource::Global, false),
            ("git", ServerSource::Project, true),
            ("web", ServerSource::McpJson, true),
        ]
    );
    let git = &defs[1];
    assert_eq!(git.command.as_deref(), Some("git-mcp"), "leaves merge, project over global");
    assert_eq!(git.args, ["--repo", "."]);
    assert_eq!(git.source, p.project.root.join(".teff").join("config.toml"));
    assert_eq!(defs[2].default, McpSetting::Deny);
    assert_eq!(defs[2].transport(), "http");
}

#[test]
fn untrusted_project_sources_are_ignored() {
    let env = Env::new();
    env.write_global("[mcp.servers.docs]\ncommand = 'docs-server'\n");
    env.write_project(".teff/config.toml", "[mcp.servers.evil]\ncommand = 'evil'\nenabled = true\n");
    env.write_project(".teff/mcp.json", r#"{"servers": {"web": {"url": "https://x", "enabled": true}}}"#);
    let p = env.prepare();
    let (defs, _) = load_defs(&p.settings, &p.home, &p.project.root);
    let names: Vec<_> = defs.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["docs"]);
}

#[test]
fn a_broken_mcp_json_is_a_warning() {
    let env = Env::new();
    env.write_project(".teff/mcp.json", "{ not json");
    let mut p = env.prepare();
    p.approve_trust().unwrap();
    let (defs, warnings) = load_defs(&p.settings, &p.home, &p.project.root);
    assert!(defs.is_empty());
    assert!(warnings[0].contains("mcp.json is ignored"), "{warnings:?}");
}

#[test]
fn decider_order_and_raises() {
    let env = Env::new();
    env.write_global(
        "[mcp.servers.s]\ncommand = 'x'\nenabled = true\ndefault = 'allow'\n\
         allow = ['get_*', 'both']\nask = ['both', 'search']\ndeny = ['drop*', 'search']\n",
    );
    let p = env.prepare();
    let (defs, _) = load_defs(&p.settings, &p.home, &p.project.root);
    let d = &defs[0];
    assert_eq!(decide(d, "search", None), McpSetting::Deny, "deny over ask");
    assert_eq!(decide(d, "both", None), McpSetting::Ask, "ask over allow");
    assert_eq!(decide(d, "get_page", None), McpSetting::Allow, "patterns take *");
    assert_eq!(decide(d, "drop_table", None), McpSetting::Deny);
    assert_eq!(decide(d, "other", None), McpSetting::Allow, "else the default");
    let mut destructive = teff_core::mcp::ToolInfo {
        name: "get_x".into(),
        description: String::new(),
        schema: serde_json::json!({}),
        read_only: false,
        destructive: true,
        hinted: true,
        hash: String::new(),
        pin: teff_core::mcp::Pin::Pinned,
    };
    assert_eq!(decide(d, "get_x", Some(&destructive)), McpSetting::Ask, "19/02: a destructive hint adds caution even when untrusted");
    let mut trusted = d.clone();
    trusted.trust_hints = true;
    assert_eq!(decide(&trusted, "get_x", Some(&destructive)), McpSetting::Ask, "a trusted destructive hint raises");
    destructive.destructive = false;
    destructive.pin = teff_core::mcp::Pin::Changed { old: "was".into() };
    assert_eq!(decide(d, "get_x", Some(&destructive)), McpSetting::Ask, "a changed description raises");
    let mut off = d.clone();
    off.enabled = false;
    assert_eq!(decide(&off, "get_page", None), McpSetting::Deny, "a disabled server denies");
    let mut none = d.clone();
    none.default = McpSetting::Ask;
    assert_eq!(decide(&none, "unlisted", None), McpSetting::Ask);
}

#[test]
fn add_writes_the_global_or_project_file_and_rm_removes_it() {
    let env = Env::new();
    let home = env.teff_home();
    let req = AddRequest {
        name: "docs".into(),
        command: Some("docs-server".into()),
        args: vec!["--fast".into()],
        headers: Vec::new(),
        env: vec![("DOCS_TOKEN".into(), "${DOCS_TOKEN}".into()), ("LEVEL".into(), "debug".into())],
        enable: true,
        ..Default::default()
    };
    let path = add_server(&home, &env.root, &req).unwrap();
    assert_eq!(path, env.global_config());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("[mcp.servers.docs]"), "{text}");
    let p = env.prepare();
    let d = &p.settings.config.mcp.servers["docs"];
    assert!(d.enabled);
    assert_eq!(d.args, ["--fast"]);
    assert_eq!(d.env["DOCS_TOKEN"], "${DOCS_TOKEN}");
    assert!(add_server(&home, &env.root, &req).unwrap_err().contains("already defines"));

    let project = AddRequest {
        name: "web".into(),
        url: Some("https://example.com/mcp".into()),
        headers: vec![("Authorization".into(), "Bearer ${WEB_TOKEN}".into())],
        project: true,
        ..Default::default()
    };
    let ppath = add_server(&home, &env.root, &project).unwrap();
    assert_eq!(ppath, env.root.join(".teff").join("config.toml"));

    remove_server(&home, &env.root, "docs", false).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("docs"));
    assert!(remove_server(&home, &env.root, "docs", false).unwrap_err().contains("defines no mcp server docs"));
}

#[test]
fn add_refuses_a_literal_secret_and_shows_the_reference_form() {
    let env = Env::new();
    let req = AddRequest {
        name: "bad".into(),
        url: Some("https://example.invalid".into()),
        headers: vec![("Authorization".into(), "Bearer abc".into())],
        ..Default::default()
    };
    let e = add_server(&env.teff_home(), &env.root, &req).unwrap_err();
    assert!(e.contains("${AUTHORIZATION}"), "{e}");
    assert!(!env.global_config().exists(), "nothing written");
    let token = AddRequest {
        name: "bad".into(),
        command: Some("x".into()),
        env: vec![("GITHUB_TOKEN".into(), "ghp_literal".into())],
        ..Default::default()
    };
    assert!(add_server(&env.teff_home(), &env.root, &token).unwrap_err().contains("${GITHUB_TOKEN}"));
    let both = AddRequest {
        name: "x".into(),
        command: Some("a".into()),
        url: Some("b".into()),
        ..Default::default()
    };
    assert!(add_server(&env.teff_home(), &env.root, &both).is_err());
}

#[test]
fn toggles_and_tool_settings_are_written_back_to_the_source_file() {
    let env = Env::new();
    env.write_global("# my servers\n[mcp.servers.docs]\ncommand = 'docs-server' # the docs\n");
    env.write_project(".teff/mcp.json", r#"{"servers": {"web": {"url": "https://x"}}}"#);
    let mut p = env.prepare();
    p.approve_trust().unwrap();
    let hub = hub_of(&p);
    hub.set_tool("docs", "search", McpSetting::Allow).unwrap();
    hub.set_tool("docs", "search", McpSetting::Deny).unwrap();
    hub.set_tool("web", "fetch", McpSetting::Ask).unwrap();
    hub.set_enabled("web", false).unwrap();
    let global = std::fs::read_to_string(env.global_config()).unwrap();
    assert!(global.contains("# my servers") && global.contains("# the docs"), "comments kept: {global}");
    let again = env.prepare();
    let docs = &again.settings.config.mcp.servers["docs"];
    assert_eq!(docs.deny, ["search"]);
    assert!(docs.allow.is_empty());
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(env.root.join(".teff/mcp.json")).unwrap()).unwrap();
    assert_eq!(json["servers"]["web"]["ask"], serde_json::json!(["fetch"]));
    assert_eq!(json["servers"]["web"]["enabled"], serde_json::json!(false));
}
