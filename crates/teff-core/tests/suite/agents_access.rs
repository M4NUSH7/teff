//! Per-agent access (21/04): `tools`, `read`, `write`, `exec` and `network` held at the call site,
//! the brief's write set cut to `write`, and an entry that sets none of them changing nothing.

use crate::mcp_common;
use crate::tools_common;

use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::agents::{self, Access, Network};
use teff_core::mcp::McpTools;
use teff_core::protocol::Role;
use teff_core::testing::EchoTool;
use teff_core::tool::{ActionError, Tool, ToolCx, ToolProvider};
use teff_core::tools::guard::{check_actions, check_lease};
use teff_core::tools::narrow;
use tools_common::{Env, refusal, session_tools, settings, subagent, tool};

fn list(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn access(f: impl FnOnce(&mut Access)) -> Arc<Access> {
    let mut a = Access { tools: list(&["*"]), read: list(&["**"]), write: list(&["**"]), exec: list(&["*"]), network: Network::Hosts(list(&["*"])), mcp: Vec::new() };
    f(&mut a);
    Arc::new(a)
}

fn cx_with(env: &Env, call: &str, a: Arc<Access>) -> ToolCx {
    let mut cx = env.cx(call);
    cx.access = Some(a);
    cx
}

// ---------------------------------------------------------------------------------------
// The matchers

#[test]
fn access_globs_keep_star_inside_a_segment_and_double_star_across() {
    let a = access(|a| {
        a.read = list(&["docs/**", "src/*.rs"]);
        a.write = list(&["docs/**", "notes.txt"]);
    });
    for ok in ["docs/a.md", "docs/x/y/z.md", "src/lib.rs", "./docs/a.md"] {
        assert!(a.allows_read(ok), "{ok}");
    }
    for no in ["src/deep/lib.rs", "other/a.md", "docs", "../docs/a.md", ""] {
        assert!(!a.allows_read(no), "{no}");
    }
    assert!(a.allows_write("docs/a/b.md") && a.allows_write("notes.txt"));
    assert!(!a.allows_write("src/lib.rs") && !a.allows_write("notes.txt.bak"));
    assert!(!access(|a| a.write = Vec::new()).allows_write("x"), "an empty list writes nothing");
    assert!(access(|_| {}).allows_write("anything/at/all"), "`**` is every path");
}

#[test]
fn access_exec_patterns_must_match_every_segment_of_the_command() {
    let a = access(|a| a.exec = list(&["cargo check*", "git status"]));
    assert!(a.allows_exec("cargo check -p teff-core"));
    assert!(a.allows_exec("git status"));
    assert!(a.allows_exec("cargo check && git status"), "each segment may match its own pattern");
    for no in ["cargo build", "git status; rm -rf x", "cargo check && curl evil.example", "git status | sh", ""] {
        assert!(!a.allows_exec(no), "{no:?}");
    }
    assert!(!access(|a| a.exec = Vec::new()).allows_exec("ls"), "an empty list runs nothing");
    assert!(access(|a| a.exec = list(&["*"])).allows_exec("anything; at all"));
}

#[test]
fn access_hosts_are_off_ask_or_a_pattern_list() {
    let a = access(|a| a.network = Network::Off);
    assert!(!a.allows_host("docs.example.com") && !a.allows_host(""));
    let a = access(|a| a.network = Network::Ask);
    assert!(!a.allows_host("docs.example.com"), "ask never passes by itself");
    let a = access(|a| a.network = Network::Hosts(list(&["*.example.com", "api.other.org"])));
    assert!(a.allows_host("docs.example.com") && a.allows_host("API.other.org"));
    assert!(!a.allows_host("example.net") && !a.allows_host("") && !a.allows_host("evil.org"));
    assert_eq!(Access::host_of("https://User@Docs.Example.com:8443/mcp?x=1"), Some("docs.example.com".into()));
    assert_eq!(Access::host_of("http://[::1]:9/x"), Some("::1".into()));
    assert_eq!(Access::host_of("https://"), None);
}

#[test]
fn access_cuts_a_brief_write_set_to_the_write_globs() {
    let a = access(|a| a.write = list(&["docs/**", "src/api/*.rs"]));
    let cut = a.narrow_write_set(&list(&["docs/guide/", "src/", "README.md", "src/api/mod.rs", "lib/"]));
    assert_eq!(cut, list(&["docs/guide/", "src/api/", "src/api/mod.rs"]), "{cut:?}");
    let all = access(|_| {});
    assert_eq!(all.narrow_write_set(&list(&["a/", "b.txt"])), list(&["a/", "b.txt"]));
}

#[test]
fn access_keeps_a_brief_folder_that_a_pattern_glob_allows_files_inside() {
    let a = access(|a| a.write = list(&["src/**/*.rs"]));
    assert_eq!(a.narrow_write_set(&list(&["src/"])), list(&["src/"]), "src/**/*.rs allows src/foo.rs");
    assert_eq!(a.narrow_write_set(&list(&["src/api/"])), list(&["src/api/"]));
    assert!(a.narrow_write_set(&list(&["docs/"])).is_empty());
    let md = access(|a| a.write = list(&["**/*.md"]));
    assert_eq!(md.narrow_write_set(&list(&["docs/", "README.md"])), list(&["docs/", "README.md"]));
    let flat = access(|a| a.write = list(&["src/*.rs"]));
    assert_eq!(flat.narrow_write_set(&list(&["src/"])), list(&["src/"]));
}

// ---------------------------------------------------------------------------------------
// An entry that sets none of the keys changes nothing

#[test]
fn access_is_enforced_only_for_the_keys_a_table_sets() {
    let mut wf = teff_core::config::Workflow::default();
    wf.agent_entries.insert("worker".into(), json!({"models": ["p/m"], "mcp": ["docs"], "max_turns": 9}));
    wf.agent_entries.insert("docs-writer".into(), json!({"base": "worker", "write": ["docs/**"]}));
    let s = settings(wf);
    let worker = agents::resolve("worker", &s).unwrap();
    let def = agents::def_of("worker", &s).unwrap();
    assert!(Access::enforced(&worker, def.as_ref(), 1).is_none(), "models, mcp and max_turns are not access keys");
    assert!(Access::enforced(&agents::resolve("explore", &s).unwrap(), None, 1).is_none());

    let writer = agents::resolve("docs-writer", &s).unwrap();
    let def = agents::def_of("docs-writer", &s).unwrap();
    let a = Access::enforced(&writer, def.as_ref(), 1).expect("write is set");
    assert_eq!(a.write, list(&["docs/**"]));
    assert!(a.read_open() && a.tools == list(&["*"]) && a.network == Network::Hosts(list(&["*"])), "{a:?}");
    assert!(a.exec.is_empty(), "a subagent keeps its base exec (none for a worker)");
    let own = Access::enforced(&writer, def.as_ref(), 0).unwrap();
    assert_eq!(own.exec, list(&["*"]), "the session's own shell stays open when exec is not set");
}

// ---------------------------------------------------------------------------------------
// Tools

#[test]
fn access_tools_narrow_the_five_built_ins_and_leave_other_tools() {
    let env = Env::new();
    let mut tools = session_tools(&env);
    tools.push(Arc::new(EchoTool::default()));
    let kept = narrow(tools.clone(), &access(|a| a.tools = list(&["read", "search"])));
    assert_eq!(tools_common::names(&kept), ["read", "search", "echo"]);
    let all = narrow(tools.clone(), &access(|_| {}));
    assert_eq!(all.len(), tools.len());
    let none = narrow(tools, &access(|a| a.tools = Vec::new()));
    assert_eq!(tools_common::names(&none), ["echo"]);
}

// ---------------------------------------------------------------------------------------
// Write globs sit in the lease

#[tokio::test]
async fn access_write_globs_refuse_through_the_lease_with_the_write_set_prefix() {
    let env = Env::new();
    let tools = session_tools(&env);
    let (write, edit) = (tool(&tools, "write"), tool(&tools, "edit"));
    env.write("src/a.rs", "a\n");
    let cx = cx_with(&env, "c1", access(|a| a.write = list(&["docs/**"])));

    assert!(write.actions(&json!({"path": "docs/new.md", "content": "x"}), &cx).is_ok());
    for path in ["src/a.rs", "notes.txt", "../outside.txt"] {
        let err = refusal(write.actions(&json!({"path": path, "content": "x"}), &cx).unwrap_err());
        assert!(err.starts_with("outside agent write globs:") && err.contains("write globs"), "{path}: {err}");
    }
    let err = refusal(edit.actions(&json!({"path": "src/a.rs", "old": "a", "new": "b"}), &cx).unwrap_err());
    assert!(err.starts_with("outside agent write globs:"), "{err}");
    // The same refusal comes straight from check_lease, so no deviation path is involved.
    assert_eq!(refusal(check_lease(&cx, &env.root.join("src/a.rs")).unwrap_err()), err);
}

#[tokio::test]
async fn access_write_globs_and_the_brief_write_set_both_hold() {
    let env = Env::new();
    let tools = session_tools(&env);
    let write = tool(&tools, "write");
    let mut cx = env.with_write_set("c1", &["docs/", "src/"]);
    cx.access = Some(access(|a| a.write = list(&["docs/**", "notes/**"])));

    assert!(write.actions(&json!({"path": "docs/ok.md", "content": "x"}), &cx).is_ok());
    let outside_glob = refusal(write.actions(&json!({"path": "src/a.rs", "content": "x"}), &cx).unwrap_err());
    assert!(outside_glob.starts_with("outside agent write globs:"), "inside the brief, outside the globs: {outside_glob}");
    let outside_brief = refusal(write.actions(&json!({"path": "notes/a.md", "content": "x"}), &cx).unwrap_err());
    assert!(outside_brief.starts_with("outside write_set:") && !outside_brief.contains("write globs"), "{outside_brief}");
    assert!(check_lease(&cx, &env.root.join("docs/ok.md")).is_ok());

    // Widening the lease (a deviation grant) never widens the globs.
    cx.write_set = Some(Arc::new(teff_core::tool::WriteSet { entries: list(&["docs/", "src/", "lib/"]) }));
    assert!(write.actions(&json!({"path": "lib/a.rs", "content": "x"}), &cx).is_err());
}

#[tokio::test]
async fn access_without_an_entry_leaves_writes_to_the_lease_alone() {
    let env = Env::new();
    let tools = session_tools(&env);
    let write = tool(&tools, "write");
    let cx = env.cx("c1");
    assert!(cx.access.is_none());
    assert!(write.actions(&json!({"path": "src/free.rs", "content": "x"}), &cx).is_ok());
}

// ---------------------------------------------------------------------------------------
// Read globs sit in the guard over the actions

fn read_verdict(tools: &[Arc<dyn Tool>], cx: &ToolCx, name: &str, input: Value) -> Result<(), String> {
    let actions = tool(tools, name).actions(&input, cx).map_err(refusal)?;
    check_actions(cx, &actions).map_err(refusal)
}

#[test]
fn access_read_globs_cover_reads_and_search_folders() {
    let env = Env::new();
    let tools = session_tools(&env);
    let cx = cx_with(&env, "c1", access(|a| a.read = list(&["docs/**"])));

    assert!(read_verdict(&tools, &cx, "read", json!({"path": "docs/a.md"})).is_ok());
    let err = read_verdict(&tools, &cx, "read", json!({"path": "src/a.rs"})).unwrap_err();
    assert!(err.starts_with("outside read:"), "{err}");
    assert!(read_verdict(&tools, &cx, "read", json!({"path": "../up.txt"})).is_err());
    assert!(read_verdict(&tools, &cx, "search", json!({"pattern": "x", "path": "docs"})).is_ok());
    assert!(read_verdict(&tools, &cx, "search", json!({"pattern": "x", "path": "docs/api"})).is_ok());
    assert!(read_verdict(&tools, &cx, "search", json!({"pattern": "x", "path": "src"})).is_err());
    assert!(read_verdict(&tools, &cx, "search", json!({"pattern": "x"})).is_ok(), "the root can hold docs/**; the hits are cut to it");

    let ext = cx_with(&env, "c4", access(|a| a.read = list(&["**/*.rs"])));
    assert!(read_verdict(&tools, &ext, "search", json!({"pattern": "x"})).is_ok(), "the root can hold a .rs file");
    assert!(read_verdict(&tools, &ext, "search", json!({"pattern": "x", "path": "src"})).is_ok());
    let flat = cx_with(&env, "c5", access(|a| a.read = list(&["src/*"])));
    assert!(read_verdict(&tools, &flat, "search", json!({"pattern": "x", "path": "src"})).is_ok());
    assert!(read_verdict(&tools, &flat, "search", json!({"pattern": "x", "path": "docs"})).is_err());

    let open = cx_with(&env, "c2", access(|_| {}));
    assert!(read_verdict(&tools, &open, "read", json!({"path": "src/a.rs"})).is_ok());
    assert!(read_verdict(&tools, &open, "read", json!({"path": "../up.txt"})).is_ok(), "`**` keeps today's reach");
    let none = env.cx("c3");
    assert!(read_verdict(&tools, &none, "read", json!({"path": "src/a.rs"})).is_ok());
}

// ---------------------------------------------------------------------------------------
// Shell patterns

#[test]
fn access_exec_patterns_hold_the_shell() {
    let env = Env::new();
    let tools = session_tools(&env);
    let shell = tool(&tools, "shell");
    let cx = cx_with(&env, "c1", access(|a| a.exec = list(&["cargo check*"])));

    assert!(shell.actions(&json!({"command": "cargo check -p teff-core"}), &cx).is_ok());
    for no in ["cargo build", "cargo check; rm -rf x"] {
        let err = refusal(shell.actions(&json!({"command": no}), &cx).unwrap_err());
        assert!(err.starts_with("not an allowed command (exec):"), "{no}: {err}");
    }
    let closed = cx_with(&env, "c2", access(|a| a.exec = Vec::new()));
    assert!(shell.actions(&json!({"command": "ls"}), &closed).is_err());
    assert!(shell.actions(&json!({"command": "ls"}), &env.cx("c3")).is_ok(), "no entry, no limit");
}

#[test]
fn access_exec_replaces_the_exact_check_list_of_a_reviewer_shell() {
    let env = Env::new();
    let provider = env.provider(env.no_rtk(), &["cargo test"]);
    let tools = provider.tools(&subagent(Role::Reviewer, false));
    let shell = tool(&tools, "shell");
    // No entry: the check list is exact, as before.
    assert!(shell.actions(&json!({"command": "cargo test"}), &env.cx("c1")).is_ok());
    assert!(shell.actions(&json!({"command": "cargo test -p x"}), &env.cx("c2")).is_err());
    // An entry's patterns decide.
    let cx = cx_with(&env, "c3", access(|a| a.exec = list(&["cargo test*"])));
    assert!(shell.actions(&json!({"command": "cargo test -p x"}), &cx).is_ok());
    assert!(shell.actions(&json!({"command": "cargo clean"}), &cx).is_err());
}

#[test]
fn access_a_reviewer_still_runs_its_exact_check_commands_when_exec_is_set() {
    let env = Env::new();
    let provider = env.provider(env.no_rtk(), &["cargo build && cargo test", "make *"]);
    let tools = provider.tools(&subagent(Role::Reviewer, false));
    let shell = tool(&tools, "shell");
    let cx = cx_with(&env, "c1", access(|a| a.exec = list(&["cargo fmt*"])));
    assert!(shell.actions(&json!({"command": "cargo build && cargo test"}), &cx).is_ok(), "an exact check passes before the patterns");
    assert!(shell.actions(&json!({"command": "make *"}), &cx).is_ok(), "a check is never read as a glob");
    assert!(shell.actions(&json!({"command": "make all"}), &cx).is_err(), "a check string is not a pattern");
    assert!(shell.actions(&json!({"command": "cargo build"}), &cx).is_err());
    assert!(shell.actions(&json!({"command": "cargo fmt --check"}), &cx).is_ok(), "the patterns still allow");
}

#[test]
fn access_exec_shell_is_a_provider_tool_that_obeys_the_access() {
    let env = Env::new();
    let provider = env.provider(env.no_rtk(), &[]);
    assert!(!tools_common::names(&provider.tools(&subagent(Role::Worker, true))).contains(&"shell".to_string()));
    let shell = provider.exec_shell();
    assert_eq!(shell.def().name, "shell");
    let cx = cx_with(&env, "c1", access(|a| a.exec = list(&["cargo fmt*"])));
    assert!(shell.actions(&json!({"command": "cargo fmt --check"}), &cx).is_ok());
    assert!(shell.actions(&json!({"command": "cargo run"}), &cx).is_err());
}

// ---------------------------------------------------------------------------------------
// Network applies to MCP tools

fn mcp_call(server: &str, network: Network) -> Result<usize, ActionError> {
    let mcp_env = mcp_common::Env::new();
    mcp_env.write_global(
        "[mcp.servers.web]\nenabled = true\nurl = 'https://docs.example.com:8443/mcp'\n\
         [mcp.servers.local]\nenabled = true\ncommand = 'no-such-server'\n",
    );
    let hub = mcp_env.hub();
    let tools = McpTools::new(hub).tools(&tools_common::session_agent());
    let call = tools.iter().find(|t| t.def().name == "mcp_call").expect("mcp_call").clone();
    let env = Env::new();
    let cx = cx_with(&env, "c1", access(|a| a.network = network));
    call.actions(&json!({"server": server, "tool": "search"}), &cx).map(|a| a.len())
}

#[test]
fn access_network_off_refuses_every_mcp_call() {
    let err = mcp_call("web", Network::Off).unwrap_err();
    assert!(matches!(&err, ActionError::Refused { reason } if reason.contains("network is off")), "{err:?}");
}

#[test]
fn access_network_ask_makes_the_mcp_call_ask() {
    let mcp_env = mcp_common::Env::new();
    mcp_env.write_global("[mcp.servers.web]\nenabled = true\nurl = 'https://docs.example.com/mcp'\n");
    let tools = McpTools::new(mcp_env.hub()).tools(&tools_common::session_agent());
    let call = tools.iter().find(|t| t.def().name == "mcp_call").unwrap();
    let env = Env::new();
    let cx = cx_with(&env, "c1", access(|a| a.network = Network::Ask));
    let actions = call.actions(&json!({"server": "web", "tool": "search"}), &cx).unwrap();
    assert!(actions[0].ask.as_deref().is_some_and(|r| r.contains("network")), "{:?}", actions[0].ask);
    // No entry: no ask from the network.
    let free = call.actions(&json!({"server": "web", "tool": "search"}), &env.cx("c2")).unwrap();
    assert!(free[0].ask.is_none());
}

#[test]
fn access_network_hosts_allow_a_matching_url_and_refuse_the_rest() {
    assert!(mcp_call("web", Network::Hosts(list(&["*.example.com"]))).is_ok());
    assert!(mcp_call("web", Network::Hosts(list(&["*"]))).is_ok());
    let err = mcp_call("web", Network::Hosts(list(&["other.org"]))).unwrap_err();
    assert!(matches!(&err, ActionError::Refused { reason } if reason.contains("docs.example.com")), "{err:?}");
    // A local process has no host: only `*` reaches it.
    let err = mcp_call("local", Network::Hosts(list(&["docs.example.com"]))).unwrap_err();
    assert!(matches!(&err, ActionError::Refused { .. }), "{err:?}");
}
