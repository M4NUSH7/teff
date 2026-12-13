//! `teff config commands [--md]`: prints the command table as Markdown.

use std::io::Write;
use std::process::ExitCode;

// [SOT:cli:config-commands] prints the rendered command table, the text docs/commands.md holds
/// Prints `teff_core::commands::table_md::render()`; `md` is accepted and changes nothing.
pub fn run(md: bool) -> ExitCode {
    let _ = md;
    let text = teff_core::commands::table_md::render();
    match std::io::stdout().lock().write_all(text.as_bytes()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("teff config commands: {e}");
            ExitCode::FAILURE
        }
    }
}
