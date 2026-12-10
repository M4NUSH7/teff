//! `teff uninstall`.
//!
//! Removes the `teff` and `rtk` binaries, undoes installer PATH additions,
//! and prompts (in interactive TTY sessions) whether to delete `~/.teff`.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use teff_core::config::TeffHome;
use teff_store::home::TEFF_HOME_ENV;

use crate::cmd::setup;

pub fn run() -> ExitCode {
    match run_inner() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("teff uninstall: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_inner() -> Result<(), Box<dyn std::error::Error>> {
    let home = TeffHome::resolve()?;
    let bin_dir = home.bin();

    // 1. Remove rtk
    let rtk_path = bin_dir.join(setup::rtk_binary_name());
    if rtk_path.exists() {
        let _ = std::fs::remove_file(&rtk_path);
        println!("removed {}", rtk_path.display());
    }

    // 2. Undo PATH changes
    undo_path_changes(&bin_dir);

    // 3. Remove the teff binary of ~/.teff/bin. Only that one: a `cargo install` copy or a
    // development build that happens to run `uninstall` is not what the installer put there.
    let teff_in_bin = bin_dir.join(if cfg!(windows) { "teff.exe" } else { "teff" });
    let running_from_bin = std::env::current_exe()
        .ok()
        .is_some_and(|exe| same_file(&exe, &teff_in_bin));
    let mut removal_failed = None;
    if running_from_bin {
        match self_replace::self_delete() {
            Ok(()) => println!("removed {}", teff_in_bin.display()),
            Err(e) => removal_failed = Some(format!("could not remove {}: {e}", teff_in_bin.display())),
        }
    } else if teff_in_bin.exists() {
        match std::fs::remove_file(&teff_in_bin) {
            Ok(()) => println!("removed {}", teff_in_bin.display()),
            Err(e) => removal_failed = Some(format!("could not remove {}: {e}", teff_in_bin.display())),
        }
    }
    if let Some(message) = &removal_failed {
        eprintln!("{message}");
    }

    // 4. Prompt for ~/.teff deletion
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        println!("kept {} (non-interactive session; delete manually if desired)", home.root().display());
    } else {
        print!("delete {} (projects, memory, models)? [y/N] ", home.root().display());
        std::io::stdout().flush()?;

        let mut answer = String::new();
        stdin.read_line(&mut answer)?;
        let trimmed = answer.trim();

        if trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes") {
            if home.root().exists() {
                std::fs::remove_dir_all(home.root())?;
                println!("deleted {}", home.root().display());
            }
        } else {
            println!("kept {}", home.root().display());
        }
    }

    match removal_failed {
        Some(message) => Err(message.into()),
        None => Ok(()),
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Undoes the installer's PATH change, but only for a default installation. With `TEFF_HOME`
/// set (a test, or a relocated home) the installer never touched this machine's PATH for
/// that folder, so the registry and the shell startup files are left alone.
fn undo_path_changes(bin_dir: &Path) {
    if std::env::var_os(TEFF_HOME_ENV).is_some_and(|v| !v.is_empty()) {
        println!("left PATH alone ({TEFF_HOME_ENV} is set)");
        return;
    }
    #[cfg(windows)]
    remove_from_user_path_windows(bin_dir);
    #[cfg(unix)]
    {
        let _ = bin_dir;
        remove_from_shell_rc_unix();
    }
}

/// `value` (a `;`-separated PATH) without the entry `bin_dir`, or `None` when it has no such
/// entry. Other entries are kept byte for byte.
#[cfg_attr(not(windows), allow(dead_code))]
fn path_without(value: &str, bin_dir: &str) -> Option<String> {
    let norm = |s: &str| s.trim().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    let target = norm(bin_dir);
    let entries: Vec<&str> = value.split(';').collect();
    let kept: Vec<&str> = entries
        .iter()
        .copied()
        .filter(|entry| norm(entry) != target)
        .collect();
    (kept.len() != entries.len()).then(|| kept.join(";"))
}

/// A `reg query` data line, `    Path    REG_EXPAND_SZ    C:\a;C:\b`, as (type, value).
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_reg_path_line(line: &str) -> Option<(&str, &str)> {
    let (name, rest) = line.trim_start().split_once(char::is_whitespace)?;
    if !name.eq_ignore_ascii_case("path") {
        return None;
    }
    let (reg_type, value) = rest.trim_start().split_once(char::is_whitespace)?;
    reg_type.starts_with("REG_").then(|| (reg_type, value.trim()))
}

#[cfg(windows)]
fn remove_from_user_path_windows(bin_dir: &Path) {
    let bin_str = bin_dir.to_string_lossy().into_owned();

    // Query current HKCU\Environment Path via reg.exe
    let output = std::process::Command::new("reg")
        .args(["query", r"HKCU\Environment", "/v", "Path"])
        .output();
    let Ok(out) = output else { return };
    if !out.status.success() {
        return;
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    for line in stdout.lines() {
        let Some((reg_type, current_path)) = parse_reg_path_line(line) else {
            continue;
        };
        // Write only when the installer's entry is there; any other value stays untouched.
        let Some(new_path) = path_without(current_path, &bin_str) else {
            continue;
        };
        let written = std::process::Command::new("reg")
            .args([
                "add",
                r"HKCU\Environment",
                "/v",
                "Path",
                "/t",
                reg_type,
                "/d",
                &new_path,
                "/f",
            ])
            .output();
        match written {
            Ok(o) if o.status.success() => println!("removed {bin_str} from the user PATH"),
            _ => eprintln!("could not remove {bin_str} from the user PATH"),
        }
    }
}

/// The shell startup files cargo-dist's installer edits, relative to `$HOME`.
const RC_FILES: [&str; 5] = [".profile", ".bashrc", ".bash_profile", ".zshrc", ".zshenv"];

/// `content` without the lines that mention one of `needles` (the installer's env script),
/// or `None` when no line does.
#[cfg_attr(not(unix), allow(dead_code))]
fn without_lines_mentioning(content: &str, needles: &[String]) -> Option<String> {
    let mentions = |line: &str| {
        needles.iter().any(|needle| {
            line.match_indices(needle.as_str()).any(|(at, _)| {
                // Not a longer name: `env` matches `env` and `env.fish`, not `environment`.
                !line[at + needle.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-')
            })
        })
    };
    let kept: String = content
        .split_inclusive('\n')
        .filter(|line| !mentions(line))
        .collect();
    (kept.len() != content.len()).then_some(kept)
}

/// Undoes cargo-dist's shell installer. The install receipt
/// (`<config home>/teff/teff-receipt.json`) records where the installer put its `env` script;
/// the installer added a line sourcing that script to the shell startup files, and exactly
/// those lines are removed, along with the script and the receipt. Returns the files changed,
/// or `None` when there is no receipt (nothing in the startup files is then ours to guess at).
#[cfg_attr(not(unix), allow(dead_code))]
fn undo_shell_installer(home: &Path, config_home: &Path) -> std::io::Result<Option<Vec<PathBuf>>> {
    let receipt_path = config_home.join("teff").join("teff-receipt.json");
    let text = match std::fs::read_to_string(&receipt_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let receipt: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {e}", receipt_path.display())))?;
    if receipt.get("modify_path").and_then(|v| v.as_bool()) == Some(false) {
        return Ok(Some(Vec::new()));
    }
    let Some(prefix) = receipt.get("install_prefix").and_then(|v| v.as_str()) else {
        return Ok(None);
    };

    let scripts = [Path::new(prefix).join("env"), Path::new(prefix).join("env.fish")];
    let mut needles = Vec::new();
    for script in &scripts {
        needles.push(script.to_string_lossy().into_owned());
        if let Ok(rel) = script.strip_prefix(home) {
            needles.push(format!("$HOME/{}", rel.to_string_lossy().replace('\\', "/")));
        }
    }

    let mut candidates: Vec<PathBuf> = RC_FILES.iter().map(|f| home.join(f)).collect();
    let fish = config_home.join("fish").join("conf.d").join("teff-env.fish");
    candidates.push(fish.clone());

    let mut touched = Vec::new();
    for path in candidates {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(rest) = without_lines_mentioning(&content, &needles) else {
            continue;
        };
        if path == fish && rest.trim().is_empty() {
            std::fs::remove_file(&path)?;
        } else {
            std::fs::write(&path, rest)?;
        }
        touched.push(path);
    }

    for script in scripts {
        if std::fs::remove_file(&script).is_ok() {
            touched.push(script);
        }
    }
    std::fs::remove_file(&receipt_path)?;
    touched.push(receipt_path);
    Ok(Some(touched))
}

#[cfg(unix)]
fn remove_from_shell_rc_unix() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    match undo_shell_installer(&home, &config_home) {
        Ok(None) => println!("no cargo-dist install receipt found; shell startup files left untouched"),
        Ok(Some(files)) => {
            for file in files {
                println!("removed the installer's PATH change from {}", file.display());
            }
        }
        Err(e) => eprintln!("could not undo the installer's PATH change: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_without_removes_only_the_installer_entry() {
        let value = r"C:\Windows;C:\Users\u\.teff\bin;D:\tools\";
        assert_eq!(
            path_without(value, r"C:\Users\u\.teff\bin").as_deref(),
            Some(r"C:\Windows;D:\tools\")
        );
        // Case, a trailing slash and forward slashes are all the same entry.
        assert_eq!(
            path_without(r"C:\Windows;c:\users\u\.TEFF/bin\", r"C:\Users\u\.teff\bin").as_deref(),
            Some(r"C:\Windows")
        );
    }

    #[test]
    fn path_without_reports_no_change_when_the_entry_is_absent() {
        assert_eq!(path_without(r"C:\Windows;D:\tools", r"C:\Users\u\.teff\bin"), None);
        assert_eq!(path_without("", r"C:\Users\u\.teff\bin"), None);
        // A longer folder that merely starts with the same text stays.
        assert_eq!(
            path_without(r"C:\Users\u\.teff\bin2", r"C:\Users\u\.teff\bin"),
            None
        );
    }

    #[test]
    fn reg_query_lines_parse_to_type_and_value() {
        assert_eq!(
            parse_reg_path_line(r"    Path    REG_EXPAND_SZ    C:\a;%USERPROFILE%\b"),
            Some(("REG_EXPAND_SZ", r"C:\a;%USERPROFILE%\b"))
        );
        assert_eq!(parse_reg_path_line(r"HKEY_CURRENT_USER\Environment"), None);
        assert_eq!(parse_reg_path_line("    TEMP    REG_EXPAND_SZ    C:\\t"), None);
    }

    #[test]
    fn only_lines_sourcing_the_env_script_are_removed() {
        let needles = vec!["$HOME/.teff/bin/env".to_string(), "/home/u/.teff/bin/env".to_string()];
        let rc = "export EDITOR=vi\n. \"$HOME/.teff/bin/env\"\nexport PATH=\"$HOME/.teff/bin:$PATH\"\nalias e=env\n";
        assert_eq!(
            without_lines_mentioning(rc, &needles).as_deref(),
            // The user's own PATH line stays; it is not the installer's.
            Some("export EDITOR=vi\nexport PATH=\"$HOME/.teff/bin:$PATH\"\nalias e=env\n")
        );
        assert_eq!(without_lines_mentioning("alias e=env\n", &needles), None);
        assert_eq!(
            without_lines_mentioning("source $HOME/.teff/bin/environment\n", &needles),
            None
        );
    }

    #[test]
    fn the_receipt_locates_the_installers_line() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let config = home.join(".config");
        let prefix = home.join(".teff").join("bin");
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::create_dir_all(config.join("teff")).unwrap();
        std::fs::write(prefix.join("env"), "# env\n").unwrap();
        std::fs::write(
            config.join("teff").join("teff-receipt.json"),
            format!(
                r#"{{"install_prefix":{},"modify_path":true}}"#,
                serde_json::to_string(prefix.to_str().unwrap()).unwrap()
            ),
        )
        .unwrap();
        std::fs::write(
            home.join(".bashrc"),
            "export A=1\n. \"$HOME/.teff/bin/env\"\nexport B=\"$HOME/.teff/bin:$PATH\"\n",
        )
        .unwrap();
        std::fs::write(home.join(".zshrc"), "export Z=1\n").unwrap();

        let touched = undo_shell_installer(&home, &config).unwrap().expect("receipt found");
        assert!(touched.contains(&home.join(".bashrc")));
        assert!(!touched.contains(&home.join(".zshrc")));
        assert_eq!(
            std::fs::read_to_string(home.join(".bashrc")).unwrap(),
            "export A=1\nexport B=\"$HOME/.teff/bin:$PATH\"\n"
        );
        assert_eq!(std::fs::read_to_string(home.join(".zshrc")).unwrap(), "export Z=1\n");
        assert!(!prefix.join("env").exists());
        assert!(!config.join("teff").join("teff-receipt.json").exists());
    }

    #[test]
    fn without_a_receipt_nothing_is_touched() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::write(home.join(".bashrc"), ". \"$HOME/.teff/bin/env\"\n").unwrap();
        assert!(undo_shell_installer(home, &home.join(".config")).unwrap().is_none());
        assert_eq!(
            std::fs::read_to_string(home.join(".bashrc")).unwrap(),
            ". \"$HOME/.teff/bin/env\"\n"
        );
    }
}
