//! `teff config commands [--md]`: prints the command table as Markdown.

use std::process::ExitCode;

/// Prints `teff_core::commands::table_md::render()`; `md` is accepted and changes nothing.
pub fn run(md: bool) -> ExitCode {
    let _ = md;
    unimplemented!()
}
