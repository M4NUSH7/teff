//! MCP hints may only add caution: the destructive default, the trusted read-only rule, the pin.

use crate::mcp_common;

use std::time::Duration;

use mcp_common::*;
use serde_json::json;
use teff_core::mcp::{Pin, ToolInfo, decide, load_defs, schema_hash, trusted_read_only};
use teff_core::plan_gate::McpReadOnly;
use teff_core::policy::McpSetting;
use teff_store::Db;

const WAIT: Duration = Duration::from_secs(60);

fn rank(s: McpSetting) -> u8 {
    match s {
        McpSetting::Allow => 0,
        McpSetting::Ask => 1,
        McpSetting::Deny => 2,
    }
}

fn info(read_only: bool, destructive: bool, hinted: bool) -> ToolInfo {
    ToolInfo {
        name: "t".into(),
        description: String::new(),
        schema: json!({}),
        read_only,
        destructive,
        hinted,
        hash: String::new(),
        pin: Pin::Pinned,
    }
}

async fn connected(cfg: &str) -> (Env, std::sync::Arc<teff_core::mcp::McpHub>) {
    let env = Env::new();
    env.write_global(cfg);
    let hub = env.hub();
    tokio::time::timeout(WAIT, hub.connect_enabled()).await.expect("connect timed out");
    (env, hub)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unannotated_tool_is_destructive_and_a_read_only_one_is_not() {
    let (_env, hub) = connected(&stdio_server("fake", true, &[])).await;
    let bare = hub.tool("fake", "structured").unwrap();
    assert!(bare.destructive && !bare.read_only && !bare.hinted, "no annotations: destructive by default");
    let ro = hub.tool("fake", "search").unwrap();
    assert!(ro.read_only && !ro.destructive && ro.hinted);
    let wipe = hub.tool("fake", "wipe").unwrap();
    assert!(wipe.destructive && wipe.hinted);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_allow_is_raised_by_a_destructive_tool_trusted_or_not() {
    for trusted in [false, true] {
        let mut cfg = stdio_server("fake", true, &[]);
        cfg.push_str("allow = ['structured', 'search', 'wipe']\n");
        if trusted {
            cfg.push_str("trust_hints = true\n");
        }
        let (env, hub) = connected(&cfg).await;
        let p = env.prepare();
        let (defs, _) = load_defs(&p.settings, &p.home, &p.project.root);
        let def = &defs[0];
        for (tool, want) in [("structured", McpSetting::Ask), ("search", McpSetting::Allow), ("wipe", McpSetting::Ask)] {
            let info = hub.tool("fake", tool);
            assert_eq!(decide(def, tool, info.as_ref()), want, "trusted={trusted} {tool}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_hint_skips_the_plan_step_only_on_a_trusted_server() {
    let (_env, hub) = connected(&stdio_server("fake", true, &[])).await;
    assert_eq!(hub.read_only("fake", "search"), Some(false), "untrusted server: still mutating");
    assert_eq!(hub.read_only("fake", "nope"), None);
    drop(hub);

    let mut cfg = stdio_server("fake", true, &[]);
    cfg.push_str("trust_hints = true\n");
    let (env, hub) = connected(&cfg).await;
    assert_eq!(hub.read_only("fake", "search"), Some(true), "trusted and read-only");
    assert_eq!(hub.read_only("fake", "wipe"), Some(false), "trusted but destructive");
    assert_eq!(hub.read_only("fake", "structured"), Some(false), "trusted but unannotated");
    let p = env.prepare();
    let (defs, _) = load_defs(&p.settings, &p.home, &p.project.root);
    assert!(defs[0].trust_hints);
}

#[test]
fn trust_hints_is_off_unless_the_server_sets_it() {
    let env = Env::new();
    env.write_global("[mcp.servers.a]\ncommand = 'x'\n\n[mcp.servers.b]\ncommand = 'y'\ntrust_hints = true\n");
    let p = env.prepare();
    let (defs, _) = load_defs(&p.settings, &p.home, &p.project.root);
    assert!(!defs[0].trust_hints && defs[1].trust_hints);
    let ro = info(true, false, true);
    assert!(!trusted_read_only(&defs[0], &ro));
    assert!(trusted_read_only(&defs[1], &ro));
    assert!(!trusted_read_only(&defs[1], &info(false, true, false)));
}

#[test]
fn no_combination_of_hints_lowers_a_permission() {
    let env = Env::new();
    env.write_global(
        "[mcp.servers.s]\ncommand = 'x'\nenabled = true\ndefault = 'ask'\nallow = ['a']\nask = ['k']\ndeny = ['d']\n",
    );
    let p = env.prepare();
    let (defs, _) = load_defs(&p.settings, &p.home, &p.project.root);
    let def = &defs[0];
    for tool in ["a", "k", "d", "other"] {
        let base = decide(def, tool, None);
        for read_only in [false, true] {
            for destructive in [false, true] {
                for hinted in [false, true] {
                    let t = info(read_only, destructive, hinted);
                    assert!(
                        rank(decide(def, tool, Some(&t))) >= rank(base),
                        "{tool} ro={read_only} destructive={destructive} hinted={hinted}"
                    );
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pin_hash_covers_the_annotations() {
    let (_env, hub) = connected(&stdio_server("fake", true, &[])).await;
    let hashes = |name: &str| {
        let t = hub.tool("fake", name).unwrap();
        (t.hash.clone(), schema_hash(&t.name, &t.description, &t.schema))
    };
    let (bare, bare_legacy) = hashes("structured");
    assert_eq!(bare, bare_legacy, "no annotations: the old hash");
    let (annotated, annotated_legacy) = hashes("search");
    assert_ne!(annotated, annotated_legacy, "annotations are part of the hash");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pin_saved_under_the_legacy_hash_is_unchanged() {
    let (env, hub) = connected(&stdio_server("fake", true, &[])).await;
    let t = hub.tool("fake", "search").unwrap();
    let legacy = schema_hash(&t.name, &t.description, &t.schema);
    assert_ne!(legacy, t.hash);
    drop(hub);
    let p = env.prepare();
    let db = Db::open(&p.folder.join("teff.db")).unwrap();
    let description = t.description.clone();
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO mcp_pins (server, tool, sha256, description, approved_at) VALUES ('fake', 'search', ?1, ?2, 1)",
            (legacy, description),
        )?;
        Ok(())
    })
    .unwrap();
    db.flush().unwrap();
    drop(db);
    let hub = env.hub();
    tokio::time::timeout(WAIT, hub.connect_enabled()).await.expect("connect timed out");
    assert_eq!(hub.tool("fake", "search").unwrap().pin, Pin::Pinned, "legacy pin: no prompt");
    assert!(hub.take_changed().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tools_menu_rows_say_when_a_hint_is_the_default() {
    let (_env, hub) = connected(&stdio_server("fake", true, &[])).await;
    let rows = hub.tool_rows("fake");
    let tags = |name: &str| rows.iter().find(|r| r.0 == name).unwrap().2.clone();
    assert_eq!(tags("structured"), ["destructive (default)"]);
    assert_eq!(tags("search"), ["read-only"]);
    assert_eq!(tags("wipe"), ["destructive"]);
}
