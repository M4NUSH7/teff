//! Shell mode: how the input looks while it starts with `!`, and what Enter sends for it.

use teff_core::protocol::Op;
use teff_core::user_shell::{HIDDEN, parse_input};

use super::app::App;
#[cfg(test)]
use crate::transcript::Style;

/// How the input box is drawn.
#[derive(Clone, Debug)]
pub struct Look {
    #[cfg(test)]
    pub border: Style,
    #[cfg(test)]
    pub marker: Style,
    #[cfg(test)]
    pub marker_text: Option<String>,
    pub label: Option<String>,
}

/// Whether the input is a shell line: it starts with `!`, and no menu, stats screen or approval is up.
fn on(app: &App, text: &str) -> bool {
    text.starts_with('!') && app.menu.is_none() && app.stats.is_none() && app.approvals.is_empty()
}

// [SOT:shell:mode] the frame, marker and label of the input: the shell look while the text starts with `!`
pub fn look(app: &App) -> Look {
    let text = app.input.text();
    if !on(app, &text) {
        return Look {
            #[cfg(test)]
            border: Style::Primary,
            #[cfg(test)]
            marker: if app.focus.is_some() { Style::Agent } else { Style::Primary },
            #[cfg(test)]
            marker_text: None,
            label: None,
        };
    }
    let rest = text[1..].trim_start();
    // `!!` alone is already a masked line with no command yet
    let masked = parse_input(rest).map_or_else(|_| rest.starts_with('!'), |input| input.masked);
    Look {
        #[cfg(test)]
        border: Style::Shell,
        #[cfg(test)]
        marker: Style::Shell,
        #[cfg(test)]
        marker_text: Some("! ".to_owned()),
        label: Some(if masked { format!("shell \u{b7} {HIDDEN}") } else { "shell".to_owned() }),
    }
}

/// What a `!` input does on Enter.
#[derive(Debug)]
pub enum ShellSubmit {
    /// `!` with nothing after it.
    Empty,
    /// Run the rest through `/shell`.
    Run(Op),
}

/// The shell submit of `text`; `None` when it does not start with `!`.
pub fn submit(text: &str) -> Option<ShellSubmit> {
    let rest = text.strip_prefix('!')?;
    if rest.trim().is_empty() {
        return Some(ShellSubmit::Empty);
    }
    Some(ShellSubmit::Run(Op::SlashCommand { name: "shell".into(), args: rest.trim_start().to_owned() }))
}
