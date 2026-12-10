//! The contract and its shell list (phase 15 unit 02, acceptance 1 and 2).

use std::sync::Arc;

use serde_json::json;
use teff_core::contract::{Contract, ContractBook};
use teff_core::protocol::{AgentId, SessionId};
use teff_core::subagents::{SpawnRequest, SubRole};
use teff_store::Db;

fn request(role: SubRole, goal: &str) -> SpawnRequest {
    SpawnRequest {
        role,
        task: Some("t1".into()),
        goal: goal.into(),
        context: Vec::new(),
        write_set: vec!["src/".into(), "docs/a.md".into()],
        checks: vec!["cargo test -p core".into(), "npm run lint".into()],
        commands: Vec::new(),
        agent: None,
    }
}

fn tools() -> Vec<String> {
    ["read", "write", "shell"].map(String::from).to_vec()
}

fn contract_with(acceptance: &[&str]) -> Contract {
    let mut req = request(SubRole::Worker, "goal");
    req.checks = acceptance.iter().map(|s| s.to_string()).collect();
    Contract::from_request(&AgentId("worker-1".into()), &SessionId("s1".into()), &req, &tools())
}

#[test]
fn from_request_copies_the_request_cuts_the_intent_and_empties_a_reader_set() {
    let agent = AgentId("worker-1".into());
    let parent = SessionId("s1".into());
    let long = "x".repeat(500);
    let c = Contract::from_request(&agent, &parent, &request(SubRole::Worker, &long), &tools());
    assert_eq!((c.agent.clone(), c.session.clone(), c.task.clone()), (agent.clone(), parent.clone(), Some("t1".into())));
    assert_eq!(c.intent.chars().count(), 400);
    assert_eq!(c.write_set, ["src/", "docs/a.md"]);
    assert_eq!(c.acceptance, ["cargo test -p core", "npm run lint"]);
    assert_eq!(c.tools, tools());
    assert!(c.grants.is_empty());
    assert!(c.allows_write("src/deep/x.rs") && c.allows_write("docs/a.md"));
    assert!(!c.allows_write("docs/b.md") && !c.allows_write("srcx/a.rs"));

    for role in [SubRole::Reviewer, SubRole::Explore] {
        let c = Contract::from_request(&agent, &parent, &request(role, "look"), &tools());
        assert!(c.write_set.is_empty(), "{role:?}");
        assert!(!c.allows_write("src/a.rs"));
    }
}

#[test]
fn register_stores_the_json_and_a_grant_extends_the_write_check() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("p").join("teff.db")).unwrap());
    db.write(|tx| {
        tx.execute(
            "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1','orchestrator','manual','efficient',1,1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO sessions (id, parent_id, role, mode, output_style, created_at, updated_at) VALUES ('c1','s1','worker','manual','efficient',1,1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO subagent_runs (agent_id, session_id, parent_session, turn, role, task_id, brief, brief_tokens) VALUES ('worker-1','c1','s1',1,'worker','t1','brief',1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let book = ContractBook::new(db.clone());
    let c = Contract::from_request(&AgentId("worker-1".into()), &SessionId("s1".into()), &request(SubRole::Worker, "goal"), &tools());
    book.register(c.clone());
    db.flush().unwrap();
    let stored: String = db
        .read(|c| Ok(c.query_row("SELECT contract FROM subagent_runs WHERE agent_id = 'worker-1'", [], |r| r.get(0))?))
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(value["agent"], json!("worker-1"));
    assert_eq!(value["session"], json!("s1"));
    assert_eq!(value["write_set"], json!(["src/", "docs/a.md"]));
    assert_eq!(value["acceptance"], json!(["cargo test -p core", "npm run lint"]));
    assert_eq!(value["tools"], json!(["read", "write", "shell"]));
    assert_eq!(value["intent"], json!("goal"));

    // A contract with no stored row is kept in the book and the missing row is ignored.
    let ghost = Contract::from_request(&AgentId("worker-9".into()), &SessionId("s1".into()), &request(SubRole::Worker, "g"), &tools());
    book.register(ghost);
    db.flush().unwrap();
    assert!(book.get(&AgentId("worker-9".into())).is_some());
    assert!(book.get(&AgentId("nobody".into())).is_none());

    let agent = AgentId("worker-1".into());
    book.grant(&agent, "docs/b.md");
    book.grant(&agent, "docs/b.md");
    let got = book.get(&agent).unwrap();
    assert_eq!(got.grants, ["docs/b.md"]);
    assert!(got.allows_write("docs/b.md") && !got.allows_write("docs/c.md"));
    assert_eq!((book.bump_deviations(&agent), book.bump_deviations(&agent)), (1, 2));
    assert_eq!(book.bump_deviations(&AgentId("worker-9".into())), 1);
}

#[test]
fn shell_list_table() {
    let c = contract_with(&["npm run lint", "cargo test -p core"]);
    let inside = [
        "npm run lint",
        "  npm run lint  ",
        "npm run lint -- src",
        "cargo test -p core --lib",
        "ls -la",
        "cat src/a.rs | head -n 3",
        "rg foo src && ls",
        "echo hi",
        "echo hi &",
        "git status",
        "git diff --stat",
        "git log -n 3",
        "git show HEAD",
        "git rev-parse HEAD",
        "git branch --list",
        "cargo check --workspace",
        "cargo clippy --workspace -- -D warnings",
        "cargo test",
        "cargo build --release",
        "cargo fmt --check",
        "cargo metadata --format-version 1",
        "cargo test 2>&1",
        "cargo test 2>&1 | tail -n 20",
        "find . -name '*.rs'",
        "grep -o foo f",
        "wc -l a.rs",
        "pwd",
    ];
    for command in inside {
        assert!(c.shell_in_contract(command), "should be in contract: {command:?}");
    }
    let outside = [
        "",
        "   ",
        "echo hi > out.txt",
        "cat a >> b",
        "cat a | tee b",
        "ls; rm x",
        "echo `rm x`",
        "echo $(rm x)",
        "rg foo && rm -rf x",
        "git branch",
        "git branch -D x",
        "git commit -m x",
        "git push",
        "git diff --output=x",
        "cargo fmt",
        "cargo run",
        "cargo install x",
        "cargo clippy --fix",
        "cargo testx",
        "rm -rf target",
        "curl http://example.invalid",
        "find . -delete",
        "find . -exec rm {} ;",
        "tree -o out.txt",
        "cargo test > log.txt",
        "npm run linter",
        "npm run lint2",
        "npm run lint --fix",
        "npm run lint -- src && rm x",
        "npm install",
    ];
    for command in outside {
        assert!(!c.shell_in_contract(command), "should not be in contract: {command:?}");
    }
}

#[test]
fn a_harmless_redirection_is_removed_only_as_a_whole_token() {
    let c = contract_with(&[]);
    for command in ["echo x >/dev/null", "cat a 2>&1 | head", "echo x >/dev/null; ls", "(echo x >/dev/null)"] {
        assert!(c.shell_in_contract(command), "should be in contract: {command:?}");
    }
    for command in ["echo x >nulx.rs", "cat a >/dev/null.sh", "echo x >/dev/nullx"] {
        assert!(!c.shell_in_contract(command), "should not be in contract: {command:?}");
    }
}

#[test]
fn read_only_powershell_cmdlets_are_in_contract_case_insensitively() {
    let c = contract_with(&[]);
    for command in ["Get-ChildItem src", "get-childitem src", "gci src", "Select-String foo *.rs", "SLS foo", "Get-Content a.rs | Measure-Object"] {
        assert!(c.shell_in_contract(command), "should be in contract: {command:?}");
    }
    for command in ["Set-Content a b", "Get-ChildItem src | Remove-Item", "Out-File a"] {
        assert!(!c.shell_in_contract(command), "should not be in contract: {command:?}");
    }
}

#[test]
fn a_compound_acceptance_command_is_in_contract_only_whole() {
    let c = contract_with(&["cargo check && cargo test"]);
    assert!(c.shell_in_contract("cargo check && cargo test"));
    assert!(c.shell_in_contract("cargo check"));
    assert!(!c.shell_in_contract("cargo check && cargo test && rm x"));
}

#[test]
fn an_acceptance_prefix_needs_the_following_space() {
    let c = contract_with(&["make verify"]);
    assert!(c.shell_in_contract("make verify"));
    assert!(c.shell_in_contract("make verify all"));
    assert!(!c.shell_in_contract("make verifyall"));
    assert!(!c.shell_in_contract("make verify && make clean"));
    assert!(!c.shell_in_contract("make"));
}
