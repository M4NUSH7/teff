//! OS, disk and account binaries that no mode may run.

use super::paths::{absolute_system_target, benign_device};
use crate::policy::Segment;

const ESCALATION: &[&str] = &["sudo", "doas", "su", "runas", "gsudo"];
const WRAPPERS: &[&str] = &["env", "command", "time", "nohup", "exec", "&", "."];

/// Lower-cased basename without a Windows executable extension.
fn base(word: &str) -> String {
    let w = word.trim_matches(['"', '\'']);
    let name = w.rsplit(['/', '\\']).next().unwrap_or(w).to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stem) = name.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    name
}

fn is_assignment(w: &str) -> bool {
    w.split_once('=')
        .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// The first raw word past assignments, options and wrappers, as written.
fn written_program(raw: &str) -> &str {
    raw.split_whitespace()
        .find(|w| !is_assignment(w) && !w.starts_with('-') && !WRAPPERS.contains(&base(w).as_str()))
        .unwrap_or("")
}

/// The raw first word (past assignments and wrappers) names a privilege-escalation tool.
fn escalation(raw: &str) -> bool {
    let w = written_program(raw);
    !w.is_empty() && ESCALATION.contains(&base(w).as_str())
}

fn recursive(a: &str) -> bool {
    a == "--recursive" || (a.starts_with('-') && !a.starts_with("--") && a[1..].chars().any(|c| matches!(c, 'R' | 'r')))
}

// [SOT:perm:hard-binaries] a short label when the segment runs an OS or disk binary, else None.
pub fn os_binary(seg: &Segment) -> Option<&'static str> {
    if escalation(&seg.raw) {
        return Some("privilege escalation");
    }
    let program = written_program(&seg.raw).trim_matches(['"', '\'']);
    if let Some((dir, _)) = program.rsplit_once(['/', '\\'])
        && !absolute_system_target(if dir.is_empty() { "/" } else { dir })
    {
        return None;
    }
    let name = base(&seg.program);
    let args = &seg.args;
    let has = |words: &[&str]| args.iter().any(|a| words.iter().any(|w| a.eq_ignore_ascii_case(w)));
    let label = match name.as_str() {
        "format" | "format-volume" | "mkswap" => "disk format",
        n if n.starts_with("mkfs") => "disk format",
        "diskpart" | "fdisk" | "sfdisk" | "parted" | "clear-disk" | "initialize-disk" | "remove-partition" => {
            "disk partitioning"
        }
        "wipefs" => "disk wipe",
        "shutdown" | "halt" | "poweroff" | "stop-computer" => "shutdown",
        "reboot" | "restart-computer" => "reboot",
        "init" | "telinit" => "runlevel change",
        "bcdedit" | "bootrec" => "boot configuration",
        "regedit" => "registry editor",
        "reg" if has(&["add", "delete", "import", "load", "unload", "restore"]) => "registry change",
        "sc" if has(&["create", "delete", "config", "stop"]) => "service control",
        "remove-service" => "service control",
        "net" if has(&["user", "localgroup", "accounts"]) => "account management",
        "netsh" if has(&["advfirewall", "interface"]) => "network configuration",
        "schtasks" if has(&["/create", "/delete", "/change"]) => "scheduled task",
        "takeown" => "ownership change",
        "icacls" | "cacls" if args.iter().any(|a| absolute_system_target(a)) => "permission change",
        "mount" | "umount" => "mount",
        "chroot" => "chroot",
        "iptables" | "ip6tables" | "nft" | "ufw" => "firewall",
        "launchctl" if has(&["load", "unload", "bootout", "disable"]) => "service control",
        "systemctl" if has(&["stop", "disable", "mask", "poweroff", "reboot", "halt", "isolate"]) => {
            "service control"
        }
        "crontab" if has(&["-r"]) => "crontab removal",
        "passwd" | "useradd" | "userdel" | "usermod" | "groupadd" | "visudo" => "account management",
        "dd" if dd_device(seg) => "disk write",
        "chmod" | "chown" if args.iter().any(|a| recursive(a)) && args.iter().any(|a| absolute_system_target(a)) => {
            "recursive permission change"
        }
        "set-executionpolicy" => "execution policy",
        "disable-netadapter" => "network adapter",
        _ => return None,
    };
    Some(label)
}

/// `dd` writing to a block device (`/dev/...`) or a raw Windows device (`\\.\...`).
fn dd_device(seg: &Segment) -> bool {
    let to_dev = seg.args.iter().any(|a| {
        a.strip_prefix("of=").is_some_and(|v| {
            let v = v.trim_matches(['"', '\'']);
            (v.starts_with("/dev/") && !benign_device(v)) || v.starts_with(r"\\.\")
        })
    });
    to_dev || (seg.raw.contains("of=") && seg.raw.contains(r"\\.\"))
}
