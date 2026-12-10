//! Shell and MCP planning classification, independent of permission approval.

use crate::loop_common;

use std::path::Path;
use std::sync::Arc;

use loop_common::*;
use serde_json::json;
use teff_core::plan_gate::{McpReadOnly, PlanGate, read_only_command};
use teff_core::policy::ShellKind;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_core::tool::{Action, ActionKind, ToolDef};

#[test]
fn plan_gate_read_only_table_both_shells() {
    let cases = [
        ("git status", true),
        ("git diff --output=out.txt", false),
        ("git log --output out.txt", false),
        ("git show --output=out.txt", false),
        ("rg --pre helper foo", false),
        ("rg --pre=helper foo", false),
        ("tree -o out.txt", false),
        ("rtk git diff", true),
        ("rtk proxy git log", true),
        ("rg foo", true),
        ("rtk read a.rs", true),
        ("cargo test", true),
        ("cargo check --offline", true),
        ("cargo clippy -- -D warnings", true),
        ("cargo clippy --fix", false),
        ("cargo test --fix", false),
        ("cargo fmt", false),
        ("cargo build", true),
        ("cargo doc", true),
        ("cargo metadata", true),
        ("cargo tree", true),
        ("cargo --version", true),
        ("cargo clean", false),
        ("go test ./...", true),
        ("go vet ./...", true),
        ("go build ./...", true),
        ("go get example.com/lib", false),
        ("pytest -q", true),
        ("python -m pytest", true),
        ("python -c 'print(1)'", false),
        ("tsc --noEmit", true),
        ("npx tsc --noEmit", true),
        ("tsc", false),
        ("npm test", false),
        ("npm run fixture-check", true),
        ("echo x", true),
        ("echo x > f", false),
        ("Remove-Item a", false),
        ("Get-Content x", true),
        ("Get-ChildItem", true),
        ("Get-Item x", true),
        ("Select-String foo a", true),
        ("Get-Location", true),
        ("Test-Path a", true),
        ("Get-Command git", true),
        ("Measure-Object", true),
        ("Select-Object Name", true),
        ("Sort-Object Name", true),
        ("Format-List", true),
        ("Format-Table", true),
        ("Resolve-Path a", true),
        ("find . -name a", true),
        ("find . -delete", false),
        ("find . -exec echo x", false),
        ("find . -fprint out", false),
        ("find . -fls out", false),
        ("find . -okdir echo x", false),
        ("git branch", true),
        ("git branch -a -vv", true),
        ("git branch new", false),
        ("git remote -v", true),
        ("git remote add origin here", false),
        ("git tag --list", true),
        ("git tag v1", false),
        ("git config --get user.name", true),
        ("git config user.name new", false),
        ("git reflog", true),
        ("git reflog show", true),
        ("git reflog expire", false),
        ("git show HEAD", true),
        ("git push", false),
        ("git reset --hard", false),
        ("cat a | rg foo", true),
        ("cat a; echo x > f", false),
        ("unknowncmd x", false),
        ("cat 'unterminated", false),
        ("env", true),
        ("printenv PATH", true),
        ("whoami", true),
        ("pwd", true),
        ("head a", true),
        ("tail a", true),
        ("wc a", true),
        ("ls", true),
        ("rtk cargo fmt", false),
        ("rtk proxy cargo test", true),
    ];
    assert!(cases.len() >= 40);
    for shell in [ShellKind::Posix, ShellKind::PowerShell] {
        for (command, expected) in cases {
            assert_eq!(
                read_only_command(
                    command,
                    shell,
                    Path::new("/project"),
                    Path::new("/home/test"),
                    &["npm run fixture-check".into()]
                ),
                expected,
                "{shell:?}: {command}"
            );
        }
    }
}

struct Hints(Option<bool>);
impl McpReadOnly for Hints {
    fn read_only(&self, server: &str, tool: &str) -> Option<bool> {
        assert_eq!((server, tool), ("fixture", "search"));
        self.0
    }
}

#[tokio::test]
async fn plan_gate_mutating_actions_and_mcp_hints() {
    let env = Env::new();
    let (send, recv) = std::sync::mpsc::channel();
    let (mut front, handle) = engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        move |b| {
            send.send(b.get::<PlanGate>().unwrap()).unwrap();
        },
    );
    let gate = recv.recv().unwrap();
    started(&mut front).await;
    let mut def = ToolDef {
        name: "write".into(),
        description: String::new(),
        schema: json!({}),
        read_only: false,
    };
    for kind in [ActionKind::Write, ActionKind::Delete, ActionKind::Other] {
        assert!(gate.is_mutating(&def, &[Action::new(kind, "target")]));
    }
    assert!(gate.is_mutating(&def, &[]));
    for (command, mutating) in [
        ("cargo fmt", true),
        ("cargo test", false),
        ("rtk git diff", false),
    ] {
        let mut shell = Action::new(ActionKind::Shell, command);
        shell.command = Some(command.into());
        assert_eq!(gate.is_mutating(&def, &[shell]), mutating);
    }
    let mut mcp = Action::new(ActionKind::Mcp, "search");
    mcp.server = Some("fixture".into());
    mcp.tool = Some("search".into());
    assert!(gate.is_mutating(&def, &[mcp.clone()]));
    for hint in [None, Some(false), Some(true)] {
        gate.set_mcp_read_only(Arc::new(Hints(hint)));
        assert_eq!(gate.is_mutating(&def, &[mcp.clone()]), hint != Some(true));
    }
    assert!(gate.is_mutating(
        &def,
        &[mcp.clone(), Action::new(ActionKind::Other, "spawn")]
    ));
    def.read_only = true;
    assert!(!gate.is_mutating(&def, &[Action::new(ActionKind::Write, "ignored")]));
    finish(front, handle).await;
}
