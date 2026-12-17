//! Command compression through the bundled RTK (plan section 19): `rtk rewrite <command>`
//! decides what the shell tool really runs. Called from `actions`, so the permission check
//! sees the command that will run.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(2);

/// What `rtk rewrite` decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewrite {
    /// The command to run and to check permissions for.
    pub command: String,
    /// `command` differs from the original and came from RTK.
    pub rewritten: bool,
    /// Why RTK could not be used (missing, timeout, unexpected exit); the original is kept.
    pub problem: Option<String>,
}

impl Rewrite {
    fn original(command: &str) -> Self {
        Rewrite {
            command: command.to_string(),
            rewritten: false,
            problem: None,
        }
    }

    fn problem(command: &str, why: String) -> Self {
        Rewrite {
            problem: Some(why),
            ..Rewrite::original(command)
        }
    }
}

/// Runs `rtk rewrite -- <command>` as an argument vector with a two-second timeout.
///
/// | exit | output | result |
/// |---|---|---|
/// | 0 | rewritten | rewritten |
/// | 1, 2 | - | original |
/// | 3 | rewritten | rewritten |
/// | other, timeout, missing | - | original, `problem` set |
pub fn rewrite(rtk: &Path, command: &str) -> Rewrite {
    if !rtk.is_file() {
        return Rewrite::problem(command, format!("rtk not found at {}", rtk.display()));
    }
    let mut cmd = Command::new(rtk);
    cmd.arg("rewrite")
        .arg("--")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Rewrite::problem(command, format!("rtk did not start: {e}")),
    };
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut s) = stdout {
            let _ = s.read_to_end(&mut bytes);
        }
        bytes
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = reader.join().unwrap_or_default();
    let Some(status) = status else {
        return Rewrite::problem(command, "rtk timed out".to_string());
    };
    let text = String::from_utf8(bytes).ok();
    let rewritten = text
        .as_deref()
        .map(|t| t.trim_end_matches(['\r', '\n']))
        .filter(|t| !t.trim().is_empty() && !t.contains('\0'));
    match status.code() {
        Some(0 | 3) => match rewritten {
            Some(r) => Rewrite {
                command: r.to_string(),
                rewritten: r != command,
                problem: None,
            },
            None => Rewrite::problem(command, "rtk returned an unusable rewrite".to_string()),
        },
        Some(1 | 2) => Rewrite::original(command),
        other => Rewrite::problem(command, format!("rtk exited with {other:?}")),
    }
}
