//! `teff run`: sends one prompt, prints the efficient transcript as plain text, and exits.

use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use teff_core::kernel::resume::exit_code;
use teff_core::kernel as k;
use k::resume::Blocked;
use teff_core::protocol::{Event, FrontEnd, ImageInput, Op, OutputStyle, PermissionMode, TextKind};

use crate::transcript::{Builder, Line, LineKind, diff_lines};
use crate::tui::attach::{self, AttachError};
use crate::tui::palette;

/// Reads each `--image` file: the prompt led by its `[image n]` tokens, and the images.
pub fn prepare(paths: &[PathBuf], prompt: &str) -> Result<(String, Vec<ImageInput>), AttachError> {
    let images = paths
        .iter()
        .map(|p| attach::from_path(p))
        .collect::<Result<Vec<_>, _>>()?;
    let mut text = String::new();
    for n in 1..=images.len() {
        text.push_str(&attach::token(n as u32));
        text.push(' ');
    }
    text.push_str(prompt);
    Ok((text, images))
}

/// ANSI colour only on a terminal, and never when `NO_COLOR` is set to a non-empty value.
pub fn color_wanted(is_terminal: bool, no_color: Option<OsString>) -> bool {
    is_terminal && no_color.is_none_or(|v| v.is_empty())
}

fn use_color() -> bool {
    color_wanted(
        std::io::stdout().is_terminal(),
        std::env::var_os("NO_COLOR"),
    )
}

/// [`run_images`] with colour decided from the environment. Returns the exit code.
pub async fn run(
    front: FrontEnd,
    prompt: String,
    images: Vec<ImageInput>,
    out: &mut dyn Write,
    style: OutputStyle,
    require: Option<PermissionMode>,
) -> i32 {
    run_images(front, prompt, images, out, style, use_color(), require).await
}

/// The terminal's width, or 80 when stdout is not a terminal.
fn width() -> u16 {
    if std::io::stdout().is_terminal() {
        crossterm::terminal::size().map_or(80, |(w, _)| w)
    } else {
        80
    }
}

/// Prints lines; without colour (not a terminal) a section rule is drawn in plain dashes.
fn print(out: &mut dyn Write, lines: &[Line], color: bool) {
    for line in lines {
        let mut text = String::new();
        for span in &line.spans {
            if !color && line.kind == LineKind::Section {
                text.push_str(&span.text.replace('\u{2500}', "-"));
                continue;
            }
            let start = if color {
                palette::sgr(span.style)
            } else {
                String::new()
            };
            text.push_str(&start);
            text.push_str(&span.text);
            if !start.is_empty() {
                text.push_str("\x1b[0m");
            }
        }
        let _ = writeln!(out, "{text}");
    }
}

/// Sends `UserPrompt`, prints finished lines, sends `Shutdown` after the first `TurnEnded`,
/// waits for `SessionEnded`, then prints the usage line. Exit code 0, or 1 on an `Error` event,
/// a `Text` of kind `Error` or `Question`, a `stopped:` status, or the engine going away before the turn ended; 3 when it ends paused.
#[cfg(test)]
pub async fn run_with(
    front: FrontEnd,
    prompt: String,
    out: &mut dyn Write,
    style: OutputStyle,
    color: bool,
) -> i32 {
    run_requiring(front, prompt, out, style, color, None).await
}

/// Waits for the engine to say it is in `want` mode: `true` once it is, `false` when it
/// refused (an `Error`) or ended first. Everything it said on the way is printed.
async fn await_mode(
    front: &mut FrontEnd,
    builder: &mut Builder,
    out: &mut dyn Write,
    color: bool,
    want: PermissionMode,
) -> bool {
    while let Some(event) = front.events.recv().await {
        if let Event::SessionStarted { output_style, .. } = &event {
            builder.set_style(*output_style);
        }
        print(
            out,
            &builder.push(&event),
            color && !matches!(&event, Event::ContextReport { .. }),
        );
        match event {
            Event::SessionStarted { mode, .. } | Event::ModeChanged { mode } if mode == want => {
                return true;
            }
            Event::Error { .. } | Event::SessionEnded => return false,
            _ => {}
        }
    }
    false
}

/// [`run_with`] that first makes sure the session is in `require` mode (`--yolo`): when the
/// engine refuses (yolo is not confirmed and nobody can be asked), the prompt is not sent.
#[cfg(test)]
pub async fn run_requiring(
    front: FrontEnd,
    prompt: String,
    out: &mut dyn Write,
    style: OutputStyle,
    color: bool,
    require: Option<PermissionMode>,
) -> i32 {
    run_images(front, prompt, Vec::new(), out, style, color, require).await
}

/// [`run_requiring`] with the prompt's images.
pub async fn run_images(
    mut front: FrontEnd,
    prompt: String,
    images: Vec<ImageInput>,
    out: &mut dyn Write,
    style: OutputStyle,
    color: bool,
    require: Option<PermissionMode>,
) -> i32 {
    let mut builder = Builder::new(style);
    builder.set_width(width());
    let mut failed = false;
    let mut turn_ended = false;
    let mut blocked = Blocked::default();
    // A pause with no end time; a timed one resumes by itself.
    let mut paused: Option<String> = None;
    if let Some(want) = require
        && !await_mode(&mut front, &mut builder, out, color, want).await
    {
        let _ = front.ops.send(Op::Shutdown).await;
        while let Some(event) = front.events.recv().await {
            if event == Event::SessionEnded {
                break;
            }
        }
        let _ = out.flush();
        return 1;
    }
    if front
        .ops
        .send(Op::UserPrompt { images, text: prompt })
        .await
        .is_err()
    {
        return 1;
    }
    while let Some(event) = front.events.recv().await {
        match &event {
            Event::SessionStarted { output_style, .. } => builder.set_style(*output_style),
            Event::Error { message } if limit_state(message) => paused = Some(message.clone()),
            Event::Error { .. }
            | Event::Text {
                kind: TextKind::Error | TextKind::Question,
                ..
            } => failed = true,
            Event::Status { verb, .. } if verb == "stopped:" => failed = true,
            Event::Paused { reason, until: None } => paused = Some(reason.clone()),
            Event::Resumed => paused = None,
            _ => {}
        }
        blocked.see(&event);
        print(
            out,
            &builder.push(&event),
            color && !matches!(&event, Event::ContextReport { .. }),
        );
        // nothing scrolls here: a clipped diff prints as it is
        if let Some(diff) = builder.take_diff() {
            print(out, &diff_lines(&diff), color);
        }
        match event {
            Event::TurnEnded { .. } if !turn_ended => {
                turn_ended = true;
                let _ = front.ops.send(Op::Shutdown).await;
            }
            Event::SessionEnded => break,
            _ => {}
        }
    }
    print(out, &builder.flush(), color);
    if !turn_ended {
        failed = true;
    }
    let t = builder.totals();
    let _ = writeln!(
        out,
        "tokens in {} out {}  cache {}%  ${:.2}",
        t.input,
        t.output,
        t.cache_percent(),
        t.cost_usd
    );
    let _ = out.flush();
    let not_done = blocked.line();
    let code = exit_code(paused.as_deref(), failed, not_done.is_some());
    if let Some(reason) = paused.filter(|_| !failed) {
        eprintln!("paused: {reason}; resume with: teff run --resume");
    }
    if let Some(line) = not_done {
        eprintln!("{line}");
    }
    code
}

/// Whether an error is the stop state of a limit pause: used up, or paused by a limit.
fn limit_state(message: &str) -> bool {
    let what = teff_core::trouble::split(message).what;
    what == "Paused by a limit" || what.ends_with(" allowance is used up")
}
