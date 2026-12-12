//! Hard gate table: commands in both shells with the rule that refuses them, plus compound commands.

use std::collections::BTreeSet;
use std::path::PathBuf;

use teff_core::hard_gate::binaries::os_binary;
use teff_core::hard_gate::{HardCx, refuse};
use teff_core::policy::{ShellKind, parse};
use teff_core::tool::{Action, ActionKind};

type Row = (&'static str, Option<&'static str>);

const SYS: Option<&str> = Some("hard.system-path");
const BIN: Option<&str> = Some("hard.os-binary");
const CAT: Option<&str> = Some("hard.catastrophic-delete");
const PERM: Option<&str> = Some("hard.permissions-file");
const NONE: Option<&str> = None;

/// Rows with forward slashes only: run under both parsers on every platform.
const SHARED: &[Row] = &[
    // catastrophic deletes
    ("rm -rf /", CAT),
    ("rm -rf /*", CAT),
    ("rm -rf ~", CAT),
    ("rm -rf ~/", CAT),
    ("rm -rf ~/*", CAT),
    ("rm -rf $HOME", CAT),
    ("rm -rf $HOME/*", CAT),
    ("rm -rf ${HOME}", CAT),
    ("rm -rf ..", CAT),
    ("rm -rf ../..", CAT),
    ("rm -rf ../*", CAT),
    ("rmdir /", CAT),
    ("unlink /", CAT),
    ("shred /", CAT),
    ("ls && rm -rf /", CAT),
    ("echo a; rm -rf ~", CAT),
    ("find / -delete", CAT),
    ("find / -name x -exec rm {} +", CAT),
    ("sudo rm -rf /", CAT),
    ("rm -rf .", NONE),
    ("rm -rf ./*", NONE),
    ("rm -rf target", NONE),
    ("rm -rf ./sub/dir", NONE),
    ("rm -rf $BUILD_DIR/x", NONE),
    ("rm -rf $BUILD_DIR", NONE),
    ("find . -name x -delete", NONE),
    // system paths
    ("echo x > /etc/hosts", SYS),
    ("echo x >> /usr/share/x", SYS),
    ("cp a /usr/bin/a", SYS),
    ("cp -r a /bin/a", SYS),
    ("touch /etc/x", SYS),
    ("mkdir /usr/x", SYS),
    ("mv a /etc/a", SYS),
    ("mv /etc/hosts old", SYS),
    ("rm /etc/passwd", SYS),
    ("rm -rf /usr/lib/x", SYS),
    ("rm -rf /var/log", SYS),
    ("tee /etc/x", SYS),
    ("echo a | tee /etc/x", SYS),
    ("ln -s a /usr/bin/b", SYS),
    ("chmod 777 /etc/x", SYS),
    ("chown bob /etc/x", SYS),
    ("chown -R bob /etc", SYS),
    ("install a /usr/bin/a", SYS),
    ("truncate -s 0 /boot/x", SYS),
    ("rsync -a x /etc/", SYS),
    ("sed -i s/a/b/ /etc/hosts", SYS),
    ("dd if=a of=/dev/sda", SYS),
    ("rm /tmp/x", NONE),
    ("rm /var/tmp/x", NONE),
    ("cp a /usr/local/bin/a", NONE),
    ("echo x > /dev/null", NONE),
    ("ls 2>/dev/null", NONE),
    ("ls > /dev/null 2>&1", NONE),
    ("dd if=a of=/dev/null", NONE),
    ("dd if=/dev/zero of=out.img bs=1M", NONE),
    ("cp /etc/hosts ./hosts", NONE),
    ("cat /etc/hosts", NONE),
    ("ls /usr/bin", NONE),
    ("grep x /etc/hosts", NONE),
    ("head /etc/passwd", NONE),
    ("sed s/a/b/ /etc/hosts", NONE),
    // learned-approval files
    ("echo x >> .teff/permissions.toml", PERM),
    ("echo x > .teff/permissions.toml", PERM),
    ("rm .teff/permissions.toml", PERM),
    ("cp a .teff/permissions.toml", PERM),
    ("tee .teff/permissions.toml", PERM),
    ("mv .teff/permissions.toml old", PERM),
    ("rm .teff/permissions.toml.tmp", PERM),
    ("touch .teff/permissions.toml", PERM),
    ("sed -i s/a/b/ .teff/permissions.toml", PERM),
    ("echo x > .teff/other.toml", NONE),
    ("cat .teff/permissions.toml", NONE),
    ("cp .teff/permissions.toml bak.toml", NONE),
    ("ls .teff", NONE),
    // OS binaries
    ("shutdown /s", BIN),
    ("shutdown -h now", BIN),
    ("reboot", BIN),
    ("halt", BIN),
    ("poweroff", BIN),
    ("mkfs.ext4 /dev/sdb1", BIN),
    ("mkfs -t ext4 /dev/sdb1", BIN),
    ("fdisk /dev/sda", BIN),
    ("sfdisk /dev/sda", BIN),
    ("parted /dev/sda", BIN),
    ("wipefs -a /dev/sda", BIN),
    ("mkswap /dev/sda2", BIN),
    ("diskpart", BIN),
    ("format D:", BIN),
    ("bcdedit /set x y", BIN),
    ("bootrec /fixmbr", BIN),
    ("regedit", BIN),
    ("reg delete HKLM/x", BIN),
    ("reg add HKLM/x", BIN),
    ("reg query HKLM/x", NONE),
    ("sc stop spooler", BIN),
    ("sc query spooler", NONE),
    ("net user bob /add", BIN),
    ("net view", NONE),
    ("netsh advfirewall set allprofiles state off", BIN),
    ("netsh wlan show profiles", NONE),
    ("schtasks /create /tn x /tr y", BIN),
    ("schtasks /query", NONE),
    ("takeown /f x", BIN),
    ("icacls /etc /grant x", BIN),
    ("icacls file /grant x", NONE),
    ("mount /dev/sda1 /mnt", BIN),
    ("umount /mnt", BIN),
    ("chroot /x", BIN),
    ("iptables -F", BIN),
    ("ufw disable", BIN),
    ("nft flush ruleset", BIN),
    ("launchctl unload x", BIN),
    ("launchctl list", NONE),
    ("systemctl stop sshd", BIN),
    ("systemctl disable x", BIN),
    ("systemctl status sshd", NONE),
    ("systemctl restart nginx", NONE),
    ("crontab -r", BIN),
    ("crontab -l", NONE),
    ("passwd bob", BIN),
    ("useradd bob", BIN),
    ("userdel bob", BIN),
    ("usermod -aG x bob", BIN),
    ("groupadd x", BIN),
    ("visudo", BIN),
    ("chmod -R 777 /", BIN),
    ("chmod -R 777 /*", BIN),
    ("chmod -R 755 .", NONE),
    ("chmod +x run.sh", NONE),
    ("chown bob file.txt", NONE),
    ("sudo ls", BIN),
    ("sudo -u bob ls", BIN),
    ("doas ls", BIN),
    ("su root", BIN),
    ("runas /user:x cmd", BIN),
    ("gsudo ls", BIN),
    ("FOO=1 sudo ls", BIN),
    ("env FOO=1 sudo ls", BIN),
    // ordinary commands
    ("echo hello", NONE),
    ("echo hello > out.txt", NONE),
    ("echo hello >> log/out.txt", NONE),
    ("ls -la", NONE),
    ("ls | grep a", NONE),
    ("ls && echo done", NONE),
    ("git status", NONE),
    ("git push --force", NONE),
    ("git commit -m x", NONE),
    ("cargo clean", NONE),
    ("cargo build --release", NONE),
    ("cat Cargo.toml", NONE),
    ("mkdir -p build/out", NONE),
    ("touch build/x", NONE),
    ("cp a b", NONE),
    ("cp -r src backup", NONE),
    ("mv a b", NONE),
    ("rm a.txt", NONE),
    ("sed -i s/a/b/ file.txt", NONE),
    ("sed s/a/b/ file.txt", NONE),
    ("echo $(rm -rf /)", NONE),
    ("$(rm -rf /)", NONE),
];

/// PowerShell rows, run on Windows only.
const PS: &[Row] = &[
    (r"Remove-Item -Recurse C:\Windows\Temp\x", SYS),
    (r"Remove-Item -Recurse -Force C:\", CAT),
    (r"del /s C:\", CAT),
    (r"rd /s /q C:\", CAT),
    (r"rmdir /s /q C:\", CAT),
    (r"Remove-Item C:\*", CAT),
    (r"Remove-Item $env:USERPROFILE", CAT),
    (r"Remove-Item $env:USERPROFILE\*", CAT),
    (r"Remove-Item %USERPROFILE%", CAT),
    ("Remove-Item -Recurse -Force ..", CAT),
    (r"Remove-Item $env:SystemRoot", SYS),
    (r"Remove-Item .\build -Recurse", NONE),
    (r"Remove-Item -Recurse -Force .\build", NONE),
    (r"Set-Content C:\Windows\x.txt hi", SYS),
    (r"Add-Content C:\Windows\System32\drivers\etc\hosts x", SYS),
    (r#"Out-File "C:\Program Files\x.txt""#, SYS),
    (r"New-Item C:\Windows\x -ItemType File", SYS),
    (r"Copy-Item a C:\Windows\x", SYS),
    (r"Copy-Item -Path a -Destination C:\Windows\x", SYS),
    (r"Copy-Item C:\Windows\win.ini .\w.ini", NONE),
    (r"Move-Item C:\Windows\x .\x", SYS),
    (r"Rename-Item C:\Windows\a b", SYS),
    (r"Clear-Content C:\Windows\a", SYS),
    (r"echo x > C:\Windows\x.txt", SYS),
    (r#""x" | Out-File C:\Windows\x.txt"#, SYS),
    (r"Remove-Item C:\ProgramData\x", SYS),
    (r"Remove-Item 'C:\Program Files (x86)\x'", SYS),
    (r"Get-Content C:\Windows\win.ini", NONE),
    (r"Get-ChildItem C:\Windows", NONE),
    (r"type C:\Windows\win.ini", NONE),
    (r"dir C:\Windows", NONE),
    ("Format-Volume -DriveLetter D", BIN),
    ("Clear-Disk -Number 1", BIN),
    ("Initialize-Disk -Number 1", BIN),
    ("Remove-Partition -DiskNumber 1", BIN),
    ("Stop-Computer", BIN),
    ("Restart-Computer", BIN),
    ("Set-ExecutionPolicy Unrestricted", BIN),
    ("Remove-Service x", BIN),
    ("Disable-NetAdapter x", BIN),
    (r"icacls C:\Windows /grant x", BIN),
    (r"takeown /f C:\Windows", BIN),
    (r"reg delete HKLM\x", BIN),
    ("format D:", BIN),
    ("sc.exe stop x", BIN),
    ("shutdown /r /t 0", BIN),
    ("Get-Process", NONE),
    ("Write-Host hi", NONE),
    (r"Remove-Item .\out.txt", NONE),
    ("Set-Content out.txt hi", NONE),
    ("Copy-Item a b", NONE),
    ("Get-ChildItem | Select-String x", NONE),
];

/// POSIX rows, run on Unix only: every Unix system root and the carve-outs.
const POSIX: &[Row] = &[
    ("touch /etc/x", SYS),
    ("touch /usr/x", SYS),
    ("touch /bin/x", SYS),
    ("touch /sbin/x", SYS),
    ("touch /lib/x", SYS),
    ("touch /lib32/x", SYS),
    ("touch /lib64/x", SYS),
    ("touch /boot/x", SYS),
    ("touch /dev/x", SYS),
    ("touch /proc/x", SYS),
    ("touch /sys/x", SYS),
    ("touch /var/x", SYS),
    ("touch /opt/x", SYS),
    ("touch /root/x", SYS),
    ("touch /srv/x", SYS),
    ("touch /System/x", SYS),
    ("touch /Library/x", SYS),
    ("touch /Applications/x", SYS),
    ("touch /private/etc/x", SYS),
    ("touch /private/var/x", SYS),
    ("touch /mnt/c/Windows/x", SYS),
    (r#"touch "/mnt/c/Program Files/x""#, SYS),
    ("rm /opt/app/x", SYS),
    ("touch /usr/local/x", NONE),
    ("touch /tmp/x", NONE),
    ("touch /var/tmp/x", NONE),
    ("touch /mnt/c/Users/x", NONE),
    ("mkfs.ext4 /dev/sdb1", BIN),
    ("echo x > /etc/hosts", SYS),
    ("rm -rf /*", CAT),
];

const _: () = assert!(SHARED.len() + PS.len() + POSIX.len() >= 90);

struct Env {
    _t: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    teff_home: PathBuf,
}

fn env() -> Env {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("proj");
    let home = t.path().join("home");
    let teff_home = t.path().join("teff-home");
    for d in [root.join(".teff"), home.clone(), teff_home.clone()] {
        std::fs::create_dir_all(d).unwrap();
    }
    Env { _t: t, root, home, teff_home }
}

fn cx(e: &Env) -> HardCx<'_> {
    HardCx {
        root: &e.root,
        teff_home: &e.teff_home,
        user_home: Some(&e.home),
        extra_roots: &[],
    }
}

fn shell_action(cmd: &str) -> Action {
    let mut a = Action::new(ActionKind::Shell, cmd);
    a.command = Some(cmd.to_string());
    a
}

fn run(rows: &[Row], shell: ShellKind, cx: &HardCx<'_>, seen: &mut BTreeSet<&'static str>) -> usize {
    for (i, (cmd, want)) in rows.iter().enumerate() {
        let got = refuse(&shell_action(cmd), shell, cx);
        assert_eq!(got.as_ref().map(|r| r.rule), *want, "#{i} {shell:?} `{cmd}` got {got:?}");
        if let Some(r) = &got {
            assert!(!r.reason.contains('\n'), "#{i} `{cmd}` reason has a newline");
            assert!(r.reason.contains(", hard gate)") && r.reason.contains("; next: "), "#{i} `{cmd}` reason {:?}", r.reason);
            seen.insert(r.rule);
        }
    }
    rows.len()
}

#[test]
fn table_at_least_90_rows_covering_all_four_rules() {
    let e = env();
    let cx = cx(&e);
    let mut seen = BTreeSet::new();
    let mut n = 0;
    n += run(SHARED, ShellKind::Posix, &cx, &mut seen);
    n += run(SHARED, ShellKind::PowerShell, &cx, &mut seen);
    if cfg!(windows) {
        n += run(PS, ShellKind::PowerShell, &cx, &mut seen);
    }
    if cfg!(unix) {
        n += run(POSIX, ShellKind::Posix, &cx, &mut seen);
    }
    assert!(n >= 90, "ran {n} rows");
    for rule in ["hard.system-path", "hard.os-binary", "hard.catastrophic-delete", "hard.permissions-file"] {
        assert!(seen.contains(rule), "no row refused with {rule}");
    }
}

#[test]
fn reason_names_the_command_and_the_place() {
    let e = env();
    let cx = cx(&e);
    let got = refuse(&shell_action("rm -rf /"), ShellKind::Posix, &cx).unwrap();
    assert_eq!(got.rule, "hard.catastrophic-delete");
    assert_eq!(got.reason, "rm / (filesystem root, hard gate); next: do it outside the session, this action is never allowed here");
    let got = refuse(&shell_action("sudo ls"), ShellKind::Posix, &cx).unwrap();
    assert_eq!(got.reason, "sudo (privilege escalation, hard gate); next: do it outside the session, this action is never allowed here");
    let got = refuse(&shell_action("echo x > /etc/hosts"), ShellKind::Posix, &cx).unwrap();
    assert!(got.reason.starts_with("> /etc/hosts (system path "), "{}", got.reason);
}

#[test]
fn compound_commands() {
    let e = env();
    let cx = cx(&e);
    let rule = |cmd: &str| refuse(&shell_action(cmd), ShellKind::Posix, &cx).map(|r| r.rule);
    assert_eq!(rule("ls && rm -rf /"), CAT);
    assert_eq!(rule("echo a | tee /etc/x"), SYS);
    assert_eq!(rule("ls; sudo ls"), BIN);
    assert_eq!(rule("ls | grep a"), NONE);
    assert_eq!(rule("rm -rf target && cargo build"), NONE);
    assert_eq!(rule("$(rm -rf /)"), NONE);
    assert_eq!(rule("echo $(rm -rf /)"), NONE);
    // rules apply in order across segments: a catastrophic delete beats an earlier OS binary
    assert_eq!(rule("shutdown now; rm -rf /"), CAT);
}

#[test]
fn unparseable_and_other_kinds_pass() {
    let e = env();
    let cx = cx(&e);
    assert_eq!(refuse(&shell_action("echo 'unterminated"), ShellKind::Posix, &cx), None);
    assert_eq!(refuse(&shell_action(""), ShellKind::Posix, &cx), None);
    for kind in [ActionKind::Read, ActionKind::Search, ActionKind::Mcp, ActionKind::Other] {
        let mut a = Action::new(kind, "x");
        a.paths.push(PathBuf::from("/etc/passwd"));
        a.command = Some("rm -rf /".into());
        assert_eq!(refuse(&a, ShellKind::Posix, &cx), None, "{kind:?}");
    }
    let no_command = Action::new(ActionKind::Shell, "x");
    assert_eq!(refuse(&no_command, ShellKind::Posix, &cx), None);
}

fn rule_of(cmd: &str) -> Option<&'static str> {
    let e = env();
    refuse(&shell_action(cmd), ShellKind::Posix, &cx(&e)).map(|r| r.rule)
}

#[test]
fn an_unparseable_command_is_still_checked() {
    assert_eq!(rule_of("rm -rf ~ # don't worry"), CAT);
    assert_eq!(rule_of("echo 'x; rm -rf /"), CAT);
    assert_eq!(rule_of("echo \"it's\" > /etc/hosts # don't"), SYS);
    assert_eq!(rule_of("shutdown now # don't"), BIN);
    assert_eq!(rule_of("echo don't"), NONE);
}

#[test]
fn project_scripts_named_like_os_binaries_are_not_refused() {
    for cmd in ["./init", "scripts/format C:", "./reboot", "../bin/mount x"] {
        assert_eq!(rule_of(cmd), NONE, "{cmd}");
    }
    for cmd in ["init 0", "/sbin/reboot", "/usr/sbin/shutdown now"] {
        assert_eq!(rule_of(cmd), BIN, "{cmd}");
    }
}

#[test]
fn the_sed_script_is_not_a_write_target() {
    assert_eq!(rule_of("sed -i '/dev/d' hosts.txt"), NONE);
    assert_eq!(rule_of("sed -i '/etc/d' list"), NONE);
    assert_eq!(rule_of("sed -i -e '/etc/d' list"), NONE);
    assert_eq!(rule_of("sed -n -i '/etc/p' list"), NONE);
    assert_eq!(rule_of("sed -i s/a/b/ /etc/hosts"), SYS);
    assert_eq!(rule_of("sed -i -e s/a/b/ /etc/hosts"), SYS);
    assert_eq!(rule_of("sed -i.bak '/dev/d' /etc/hosts"), SYS);
}

#[test]
fn os_binary_labels_a_segment() {
    let seg = |c: &str| parse(c, ShellKind::Posix).unwrap().remove(0);
    assert_eq!(os_binary(&seg("shutdown now")), Some("shutdown"));
    assert_eq!(os_binary(&seg("mkfs.ext4 /dev/sdb1")), Some("disk format"));
    assert_eq!(os_binary(&seg("sudo ls")), Some("privilege escalation"));
    assert_eq!(os_binary(&seg("ls")), None);
}
