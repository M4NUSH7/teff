//! Path resolution: `..` escapes, symlinks, Windows case/verbatim, protected writes.

use crate::policy_common;

use policy_common::{Harness, check, file, input, is_allow, is_deny, shell};
use teff_core::protocol::PermissionMode;
use teff_core::tool::ActionKind;

#[tokio::test]
async fn parent_escape_is_outside() {
    let h = Harness::new();
    let inp = input();
    let v = check(
        &h.policy,
        PermissionMode::Yolo,
        &[shell("rm ../outside/sib.txt")],
        "shell",
        &h.root,
        &inp,
    )
    .await;
    assert!(is_deny(&v), "{v:?}");
}

#[tokio::test]
async fn symlink_out_is_outside_when_os_allows() {
    let h = Harness::new();
    let link = h.root.join("link-out");
    let target = h.outside.join("sib.txt");
    let made = {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(&target, &link).is_ok()
                || std::os::windows::fs::symlink_dir(&h.outside, &link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, &link).is_ok()
        }
    };
    if !made {
        return;
    }
    let inp = input();
    let v = check(
        &h.policy,
        PermissionMode::Yolo,
        &[file(ActionKind::Delete, link)],
        "write",
        &h.root,
        &inp,
    )
    .await;
    assert!(is_deny(&v), "symlink out must be DeleteOut: {v:?}");
}

#[tokio::test]
async fn windows_case_and_verbatim_inside() {
    let h = Harness::new();
    let inp = input();
    #[cfg(windows)]
    {
        let p = h.inside();
        let s = p.to_string_lossy();
        let flipped = if s.contains('P') {
            s.replace('P', "p")
        } else {
            s.to_ascii_uppercase()
        };
        let v = check(
            &h.policy,
            PermissionMode::Yolo,
            &[file(ActionKind::Read, flipped.into())],
            "read",
            &h.root,
            &inp,
        )
        .await;
        assert!(
            matches!(v, teff_core::permission::Verdict::Allow { .. }),
            "{v:?}"
        );
        let canon = std::fs::canonicalize(h.inside()).unwrap();
        let v = check(
            &h.policy,
            PermissionMode::Yolo,
            &[file(ActionKind::Read, canon)],
            "read",
            &h.root,
            &inp,
        )
        .await;
        assert!(
            matches!(v, teff_core::permission::Verdict::Allow { .. }),
            "verbatim canonicalize: {v:?}"
        );
    }
    #[cfg(not(windows))]
    {
        let _ = (h, inp);
    }
}

#[tokio::test]
async fn protected_writes_denied_in_every_mode() {
    let h = Harness::new();
    let inp = input();
    let git = h.root.join(".git").join("HEAD");
    std::fs::write(&git, "ref").unwrap();
    let sot = h.root.join(".teff").join("sot.toml");
    let home_file = h.home().join("config.toml");
    std::fs::create_dir_all(h.home()).unwrap();
    std::fs::write(&home_file, "# x\n").unwrap();
    for m in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        for path in [git.clone(), sot.clone(), home_file.clone()] {
            let v = check(
                &h.policy,
                m,
                &[file(ActionKind::Write, path.clone())],
                "write",
                &h.root,
                &inp,
            )
            .await;
            assert!(is_deny(&v), "{m:?} write {} -> {v:?}", path.display());
            let v = check(
                &h.policy,
                m,
                &[file(ActionKind::Delete, path.clone())],
                "write",
                &h.root,
                &inp,
            )
            .await;
            assert!(is_deny(&v), "{m:?} delete {} -> {v:?}", path.display());
        }
    }
}

/// A root and teff home reached through a link (macOS `/var`, a Windows 8.3 name or junction)
/// still guard their own files: protected writes are refused, nothing is asked.
#[tokio::test]
async fn protected_writes_under_a_linked_root_are_denied() {
    let h = Harness::linked();
    let inp = input();
    let home_file = h.home().join("config.toml");
    std::fs::create_dir_all(h.home()).unwrap();
    std::fs::write(&home_file, "# x\n").unwrap();
    let paths = [
        h.root.join(".git").join("config"),
        h.root.join(".teff").join("sot.toml"),
        home_file,
        h.home().join("not-yet.toml"),
    ];
    for m in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        for path in &paths {
            for kind in [ActionKind::Write, ActionKind::Delete] {
                let v = check(&h.policy, m, &[file(kind, path.clone())], "write", &h.root, &inp).await;
                assert!(is_deny(&v), "{m:?} {kind:?} {} -> {v:?}", path.display());
            }
        }
    }
}

/// Under a linked root an in-project file, existing or not, is inside: yolo runs it unasked.
#[tokio::test]
async fn in_project_paths_under_a_linked_root_are_inside() {
    let h = Harness::linked();
    let inp = input();
    for action in [
        shell("rm inside.txt"),
        file(ActionKind::Delete, h.inside()),
        file(ActionKind::Write, h.root.join("src").join("new.rs")),
    ] {
        let v = check(&h.policy, PermissionMode::Yolo, std::slice::from_ref(&action), "write", &h.root, &inp).await;
        assert!(is_allow(&v), "{action:?} -> {v:?}");
    }
}
