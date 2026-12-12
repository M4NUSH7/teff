//! `teff agents trust`: shows what a project's agent files would widen and pins them after one yes at a terminal.

use crate::config::{Library, ProjectRef};

/// What the command needs from a person: a terminal check, one question and a place to print.
pub trait TrustIo {
    fn is_terminal(&self) -> bool;
    fn ask(&mut self, question: &str) -> Option<String>;
    fn say(&mut self, line: &str);
}

// [SOT:cmd:agents-trust] The consent path of `teff agents trust`: state, widening keys, one question, the pin.
pub fn run(io: &mut dyn TrustIo, library: &Library, project: &ProjectRef, status: bool) -> i32 {
    let _ = (io, library, project, status);
    unimplemented!()
}
