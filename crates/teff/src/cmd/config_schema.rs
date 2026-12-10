//! `teff config schema`: prints the key registry.

use std::io::Write;
use std::process::ExitCode;

use teff_core::config::schema::Registry;

/// Prints every registered key; `md` prints a Markdown table.
pub fn run(md: bool) -> ExitCode {
    let text = Registry::shared().render(md);
    match std::io::stdout().lock().write_all(text.as_bytes()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("teff config schema: {e}");
            ExitCode::FAILURE
        }
    }
}
