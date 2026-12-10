use std::path::Path;

use sha2::{Digest, Sha256};
use teff_core::judge_context::{
    ActionKind, ContextInputs, RecentAction, build, drop_outside_root, redact_secrets,
};

fn full() -> ContextInputs {
    ContextInputs {
        root: "/project".into(),
        branch: Some("feat/judge".into()),
        linked_worktree: true,
        dirty_files: Some(3),
        phase: Some("12".into()),
        wave: Some("W2".into()),
        permission_mode: "auto".into(),
        plan_enforce: true,
        git_policy: "enabled base=main push=main-only".into(),
        write_set: vec!["src/b.rs".into(), "src/a.rs".into()],
        recent: vec![
            RecentAction {
                kind: ActionKind::Tool,
                text: "shell ok exit=0".into(),
            },
            RecentAction {
                kind: ActionKind::Approval,
                text: "deny shell".into(),
            },
            RecentAction {
                kind: ActionKind::Gate,
                text: "task t3 yes 0.82 proceed".into(),
            },
        ],
        decisions: vec![
            ("0009".into(), "Scope checks".into()),
            (
                "0012".into(),
                "Typed judge through any provider, local fallback".into(),
            ),
        ],
        memory: vec![
            ("m-ab12cd".into(), "decision".into()),
            ("m-9f01aa".into(), "fact".into()),
        ],
    }
}

#[test]
fn golden_hash_and_unordered_arrivals_are_stable() {
    let mut inputs = full();
    let block = build(&inputs, usize::MAX, &str::len, &[]);
    let expected = include_str!("../fixtures/judge_context/full.txt").replace("\r\n", "\n");
    assert_eq!(block.text, expected);
    assert_eq!(
        block.sha,
        Sha256::digest(expected.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    inputs.decisions.reverse();
    inputs.memory.reverse();
    inputs.write_set.reverse();
    assert_eq!(block, build(&inputs, usize::MAX, &str::len, &[]));
}

#[test]
fn cap_removes_evidence_in_order_and_counts_omissions() {
    let inputs = full();
    let full = build(&inputs, usize::MAX, &str::len, &[]).text;
    let memory_cut = full.replace("m-9f01aa fact, m-ab12cd decision", "m-9f01aa fact, +1 more");
    let block = build(&inputs, memory_cut.len(), &str::len, &[]);
    assert_eq!(block.text, memory_cut);
    let decision_cut = full
        .replace("m-9f01aa fact, m-ab12cd decision", "+2 more")
        .replace("0009 Scope checks", "+1 more");
    assert_eq!(
        build(&inputs, decision_cut.len(), &str::len, &[]).text,
        decision_cut
    );
    let recent_cut = decision_cut
        .replace(
            "0012 Typed judge through any provider, local fallback\n+1 more",
            "+2 more",
        )
        .replace("tool shell ok exit=0 | ", "")
        .replace(
            "gate task t3 yes 0.82 proceed",
            "gate task t3 yes 0.82 proceed | +1 more",
        );
    assert_eq!(
        build(&inputs, recent_cut.len(), &str::len, &[]).text,
        recent_cut
    );
    let writes_cut = recent_cut
        .replace(
            "approval deny shell | gate task t3 yes 0.82 proceed | +1 more",
            "+3 more",
        )
        .replace(
            "write_set: src/a.rs, src/b.rs",
            "write_set: src/a.rs, +1 more",
        );
    assert_eq!(
        build(&inputs, writes_cut.len(), &str::len, &[]).text,
        writes_cut
    );
}

#[test]
fn large_and_tiny_caps_are_hard_limits() {
    let mut inputs = full();
    inputs.recent = (0..500)
        .map(|i| RecentAction {
            kind: ActionKind::Tool,
            text: format!(
                "shell ok exit=0 action {i} inspect project state and verify the requested changes"
            ),
        })
        .collect();
    inputs.write_set = (0..50).map(|i| format!("src/file{i}.rs")).collect();
    assert!(
        teff_core::tokens::count(&build(&inputs, usize::MAX, &teff_core::tokens::count, &[]).text)
            >= 6000
    );
    for cap in [1500, 300] {
        let block = build(&inputs, cap, &teff_core::tokens::count, &[]);
        assert!(teff_core::tokens::count(&block.text) <= cap);
        for header in [
            "[project]",
            "[settings]",
            "[recent]",
            "[decisions]",
            "[memory]",
        ] {
            assert!(block.text.contains(header));
        }
        assert!(block.text.contains("+2 more"));
    }
    for cap in 0..80 {
        let block = build(&inputs, cap, &str::len, &[]);
        assert!(block.text.len() <= cap);
    }
}

#[test]
fn redaction_masks_patterns_and_preserves_plain_text() {
    let fixture = include_str!("../fixtures/judge_context/redaction.txt");
    let text = redact_secrets(fixture, &["explicit-private-value".into()]);
    for secret in [
        "header-private-value",
        "abc123\n",
        "private password",
        "sk-private",
        "eyJhbGci",
        "0123456789abcdef0123456789abcdef01234567",
    ] {
        assert!(!text.contains(secret), "surviving pattern: {secret}");
    }
    assert_eq!(text.matches("<redacted>").count(), 6);
    assert!(text.contains("ordinary words abc1234 deadbee"));
    for prefix in [
        "ghp_",
        "gho_",
        "github_pat_",
        "AKIA",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxs-",
    ] {
        assert_eq!(
            redact_secrets(&format!("{prefix}private_value"), &[]),
            "<redacted>"
        );
    }
    let mut inputs = full();
    inputs.branch = Some("explicit-private-value".into());
    inputs.recent[0].text = "password=hidden /etc/passwd".into();
    inputs.write_set.push("/etc/passwd".into());
    inputs
        .decisions
        .push(("0099".into(), "token=private".into()));
    let block = build(
        &inputs,
        1500,
        &teff_core::tokens::count,
        &["explicit-private-value".into()],
    );
    assert!(!block.text.contains("explicit-private-value"));
    assert!(!block.text.contains("hidden"));
    assert!(!block.text.contains("/etc/passwd"));
    assert!(!block.text.contains("token=private"));
}

#[test]
fn redacts_provider_environment() {
    const VALUE: &str = "provider-private-environment-value";
    if std::env::var_os("JUDGE_CONTEXT_CHILD").is_some() {
        assert_eq!(redact_secrets(VALUE, &[]), "<redacted>");
    } else {
        let name = format!("{}::redacts_provider_environment", module_path!().split_once("::").map_or(module_path!(), |(_, m)| m));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name.as_str(), "--nocapture"])
            .env("JUDGE_CONTEXT_CHILD", "1")
            .env("JUDGE_CONTEXT_FIXTURE_KEY", VALUE)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
        assert!(stdout.contains("running 1 test"), "{stdout}");
    }
}

#[test]
fn lexical_paths_never_escape_the_root() {
    let root = Path::new("/project");
    for outside in [
        r"C:\Users\x\.ssh\id_rsa",
        "/etc/passwd",
        "../../other/file",
        "~/private/file",
        r"\\server\share\file",
        "/project-other/file",
    ] {
        assert_eq!(drop_outside_root(outside, root), "<outside>");
    }
    assert_eq!(
        drop_outside_root("/project/src/a.rs src/../b.rs", root),
        "src/a.rs b.rs"
    );
    assert_eq!(
        drop_outside_root(r"C:/Work\project/src\a.rs", Path::new(r"C:\Work\project")),
        "src/a.rs"
    );
    assert_eq!(
        drop_outside_root(r"C:\Work\project-other\a.rs", Path::new(r"C:\Work\project")),
        "<outside>"
    );
}
