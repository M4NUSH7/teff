//! `teff agents trust`: shows what a project's agent files would widen and pins them after one yes at a terminal.

use super::trust;
use crate::config::{Library, ProjectRef, TrustState};

/// Keys that widen an agent, in print order.
const WIDENING: [&str; 8] = ["tools", "exec", "network", "write", "mcp", "read", "prompt_file", "prompt"];

/// What the command needs from a person: a terminal check, one question and a place to print.
pub trait TrustIo {
    fn is_terminal(&self) -> bool;
    fn ask(&mut self, question: &str) -> Option<String>;
    fn say(&mut self, line: &str);
}

// [SOT:cmd:agents-trust] The consent path of `teff agents trust`: state, widening keys, one question, the pin.
pub fn run(io: &mut dyn TrustIo, library: &Library, project: &ProjectRef, status: bool) -> i32 {
    let state = match trust::state(library, project) {
        Ok(state) => state,
        Err(e) => {
            io.say(&e.to_string());
            return 1;
        }
    };
    match state {
        TrustState::NotNeeded => {
            io.say(if status { "not-needed" } else { "no project agent files; nothing to trust" });
            0
        }
        TrustState::Trusted => {
            io.say(if status { "trusted" } else { "project agent files are already trusted" });
            0
        }
        TrustState::NeedsApproval { .. } => ask_and_pin(io, library, project, status),
    }
}

fn ask_and_pin(io: &mut dyn TrustIo, library: &Library, project: &ProjectRef, status: bool) -> i32 {
    let files = match trust::read(&project.root) {
        Ok(files) => files,
        Err(e) => {
            io.say(&e.to_string());
            return 1;
        }
    };
    for (name, bytes) in &files {
        io.say(&format!(".teff/agents/{name}: {}", describe(bytes.as_deref())));
    }
    if status {
        io.say("needs-approval");
        return 1;
    }
    if !io.is_terminal() {
        io.say("run `teff agents trust` in a terminal to approve");
        return 1;
    }
    let answer = io.ask("Trust these agent files? [y/N]").unwrap_or_default();
    let answer = answer.trim();
    if !(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes")) {
        io.say("not trusted");
        return 1;
    }
    match trust::approve_files(library, project, &files) {
        Ok(_) => {
            io.say(&format!("trusted: the pin covers {} file(s)", files.len()));
            0
        }
        Err(e) => {
            io.say(&e.to_string());
            1
        }
    }
}

/// The widening keys a file writes; the parser fills defaults, so the written table is read.
fn describe(bytes: Option<&[u8]>) -> String {
    let table = bytes.and_then(|b| std::str::from_utf8(b).ok()).and_then(|text| toml::from_str::<toml::Table>(text).ok());
    let Some(table) = table else {
        return "cannot read the file".into();
    };
    let keys: Vec<&str> = WIDENING.into_iter().filter(|key| table.contains_key(*key)).collect();
    if keys.is_empty() { "narrowing keys only".into() } else { keys.join(", ") }
}
