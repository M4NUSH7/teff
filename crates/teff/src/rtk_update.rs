//! Keeps the RTK that teff installed current, once a day, without holding up a start.

#![allow(dead_code)]

use std::path::Path;
use std::thread::JoinHandle;

use teff_core::config::{Config, TeffHome};

// [SOT:rtk:update] Called once when an interactive session starts; returns at once.
pub fn at_start(home: &TeffHome, config: &Config) {
    let _ = (home, config);
}

/// What `~/.teff/bin/.rtk-check` records: when the last check ran, how it ended, the versions refused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    pub at_ms: i64,
    pub failed: bool,
    pub reason: String,
    pub refused: Vec<String>,
}

/// How one check ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing newer, or the newer one was refused before any download.
    Current,
    /// A newer version passed every check and waits in the staging folder.
    Staged(String),
    /// A release was refused; the text says why.
    Refused(String),
    /// The network or the server did not answer.
    Offline(String),
    /// The installed `rtk` is the user's: nothing was asked, nothing was changed.
    NotOurs,
}

/// How a staged binary was put in place at a start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Swap {
    Nothing,
    Done(String),
    Busy,
    RolledBack,
}

/// The switches an interactive start reads.
#[derive(Clone, Copy, Debug)]
pub struct Switches {
    pub rtk: bool,
    pub update: bool,
    pub env_off: bool,
    pub print: bool,
}

/// What a check needs from the build: the pin's version, the source, the target triple.
#[derive(Clone, Debug)]
pub struct Plan {
    pub pin_version: String,
    pub source: String,
    pub triple: String,
}

pub fn read_stamp(home: &TeffHome) -> Option<Stamp> {
    let _ = home;
    None
}

pub fn write_stamp(home: &TeffHome, stamp: &Stamp) -> std::io::Result<()> {
    let _ = (home, stamp);
    Ok(())
}

/// True when a check is due: no stamp, a stamp older than 24 hours, or a failed one older than 1 hour.
pub fn is_due(stamp: Option<&Stamp>, now_ms: i64) -> bool {
    let _ = (stamp, now_ms);
    true
}

/// The thread of `at_start` with its inputs explicit; `None` when a switch or the stamp says no.
pub fn start_check(home: &TeffHome, switches: Switches, plan: Plan, now_ms: i64) -> Option<JoinHandle<()>> {
    let _ = (home, switches, plan, now_ms);
    None
}

/// One check against `plan.source`; `trial` runs the staged binary with the version it must answer.
pub fn check_once(
    home: &TeffHome,
    plan: &Plan,
    now_ms: i64,
    trial: &dyn Fn(&Path, &str) -> Result<(), String>,
) -> Outcome {
    let _ = (home, plan, now_ms, trial);
    Outcome::Offline(String::new())
}

/// The real trial: `--version` names `version`, `rewrite -- "git status"` exits 0 or 3, 5 seconds each, stdin closed.
pub fn trial(binary: &Path, version: &str) -> Result<(), String> {
    let _ = (binary, version);
    Ok(())
}

/// The swap at a start: lock, `rtk` to `rtk.prev`, staged in, marker written; `answers` says whether the swapped binary works.
pub fn apply_staged(home: &TeffHome, answers: &dyn Fn(&Path) -> bool) -> Swap {
    let _ = (home, answers);
    Swap::Nothing
}

/// The one line `/help health` shows: version, owner, time of the last check, the last reason when a release was refused.
pub fn health_line(home: &TeffHome, now_ms: i64) -> String {
    let _ = (home, now_ms);
    String::new()
}
