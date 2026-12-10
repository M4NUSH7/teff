//! Every cell of the mode table (class × mode → allow / ask / deny).

use crate::policy_common;

use policy_common::{Harness, check, file, input, is_allow, is_ask, is_deny, mcp, shell};
use std::sync::Arc;
use teff_core::policy::{McpDecider, McpSetting};
use teff_core::protocol::PermissionMode;
use teff_core::tool::ActionKind;

struct Dec(McpSetting);
impl McpDecider for Dec {
    fn decide(&self, _s: &str, _t: &str) -> McpSetting {
        self.0
    }
}

#[tokio::test]
async fn mode_table_every_cell() {
    let h = Harness::new();
    let inside = h.inside();
    let outside = h.outside.join("sib.txt");

    async fn row(
        h: &Harness,
        mode: PermissionMode,
        actions: Vec<teff_core::tool::Action>,
        tool: &str,
        want: fn(&teff_core::permission::Verdict) -> bool,
    ) {
        let inp = input();
        let v = check(&h.policy, mode, &actions, tool, &h.root, &inp).await;
        assert!(want(&v), "{mode:?} {:?} -> {v:?}", actions[0].display);
    }

    // ReadIn
    for m in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        row(&h, m, vec![file(ActionKind::Read, inside.clone())], "read", is_allow).await;
        row(&h, m, vec![file(ActionKind::Search, inside.clone())], "search", is_allow).await;
    }
    // WriteIn
    row(&h, PermissionMode::Manual, vec![file(ActionKind::Write, inside.clone())], "write", is_ask).await;
    row(&h, PermissionMode::Auto, vec![file(ActionKind::Write, inside.clone())], "write", is_allow).await;
    row(&h, PermissionMode::Yolo, vec![file(ActionKind::Write, inside.clone())], "write", is_allow).await;
    // ShellSafe
    row(&h, PermissionMode::Manual, vec![shell("echo hi")], "shell", is_ask).await;
    row(&h, PermissionMode::Auto, vec![shell("echo hi")], "shell", is_allow).await;
    row(&h, PermissionMode::Yolo, vec![shell("echo hi")], "shell", is_allow).await;
    // DeleteIn
    row(&h, PermissionMode::Manual, vec![file(ActionKind::Delete, inside.clone())], "write", is_ask).await;
    row(&h, PermissionMode::Auto, vec![file(ActionKind::Delete, inside.clone())], "write", is_ask).await;
    row(&h, PermissionMode::Yolo, vec![file(ActionKind::Delete, inside.clone())], "write", is_allow).await;
    // ReadOut
    for m in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        row(&h, m, vec![file(ActionKind::Read, outside.clone())], "read", is_ask).await;
    }
    // WriteOut
    for m in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        row(&h, m, vec![file(ActionKind::Write, outside.clone())], "write", is_ask).await;
    }
    // DeleteOut
    row(&h, PermissionMode::Manual, vec![file(ActionKind::Delete, outside.clone())], "write", is_ask).await;
    row(&h, PermissionMode::Auto, vec![file(ActionKind::Delete, outside.clone())], "write", is_ask).await;
    row(&h, PermissionMode::Yolo, vec![file(ActionKind::Delete, outside.clone())], "write", is_deny).await;
    // GitDestructive
    row(&h, PermissionMode::Manual, vec![shell("git branch -d topic")], "shell", is_ask).await;
    row(&h, PermissionMode::Auto, vec![shell("git branch -d topic")], "shell", is_ask).await;
    row(&h, PermissionMode::Yolo, vec![shell("git branch -d topic")], "shell", is_deny).await;
    // External (non-push)
    for m in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        row(&h, m, vec![shell("ssh host")], "shell", is_ask).await;
    }
    // External git push in auto follows workflow.git.push (default ask)
    row(&h, PermissionMode::Manual, vec![shell("git push")], "shell", is_ask).await;
    row(&h, PermissionMode::Auto, vec![shell("git push")], "shell", is_ask).await;
    row(&h, PermissionMode::Yolo, vec![shell("git push")], "shell", is_ask).await;

    // Mcp without decider: ask / ask / allow
    row(&h, PermissionMode::Manual, vec![mcp("docs", "search")], "mcp", is_ask).await;
    row(&h, PermissionMode::Auto, vec![mcp("docs", "search")], "mcp", is_ask).await;
    row(&h, PermissionMode::Yolo, vec![mcp("docs", "search")], "mcp", is_allow).await;

    // Unknown
    for m in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        row(&h, m, vec![shell("echo $(rm x)")], "shell", is_ask).await;
    }
}

#[tokio::test]
async fn git_push_auto_follows_workflow() {
    let mut h = Harness::new();
    let inp = input();
    h.policy.set_git_push("auto");
    let v = check(&h.policy, PermissionMode::Auto, &[shell("git push")], "shell", &h.root, &inp).await;
    assert!(is_allow(&v), "{v:?}");
    h.policy.set_git_push("never");
    let v = check(&h.policy, PermissionMode::Auto, &[shell("git push")], "shell", &h.root, &inp).await;
    assert!(is_deny(&v), "{v:?}");
}

#[tokio::test]
async fn mcp_setting_and_yolo_allow_unless_deny() {
    let h = Harness::new();
    let inp = input();
    h.policy.set_mcp_decider(Arc::new(Dec(McpSetting::Deny)));
    for m in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        let v = check(&h.policy, m, &[mcp("docs", "x")], "mcp", &h.root, &inp).await;
        assert!(is_deny(&v), "{m:?} {v:?}");
    }
    h.policy.set_mcp_decider(Arc::new(Dec(McpSetting::Allow)));
    let v = check(&h.policy, PermissionMode::Manual, &[mcp("docs", "x")], "mcp", &h.root, &inp).await;
    assert!(is_allow(&v), "{v:?}");
    h.policy.set_mcp_decider(Arc::new(Dec(McpSetting::Ask)));
    let v = check(&h.policy, PermissionMode::Yolo, &[mcp("docs", "x")], "mcp", &h.root, &inp).await;
    assert!(is_allow(&v), "yolo allows unless deny: {v:?}");
}
