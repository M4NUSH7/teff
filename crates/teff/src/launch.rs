//! The glue between the engine and the two front ends: prepare the launch directory, ask
//! about project trust, open a session, hand its `FrontEnd` to the TUI or the printer.

use std::path::Path;

use teff_core::commands::stored_style;
use teff_core::config::TrustState;
use teff_core::protocol::{ImageInput, OutputStyle, PermissionMode};
use teff_core::session::{self, Approvals, Prepared, SessionOptions};

use crate::cmd::resume::{self, Which};
use crate::{commands_bin, commands_creds, commands_decision};
use crate::headless;
use crate::tui::{self, ShellInfo};

/// The project's stored output style, else `general.output_style`.
fn style_for(prepared: &Prepared) -> OutputStyle {
    stored_style(&prepared.library, &prepared.project.id)
        .unwrap_or_else(|| session::style_of(prepared.settings.config.general.output_style))
}

/// Opens the TUI for the project at `dir`, sending `prompt` first when there is one and
/// resuming an earlier session when `resume` names one.
pub async fn interactive(
    dir: &Path,
    prompt: Option<String>,
    yolo: bool,
    resume: Option<Which>,
) -> Result<(), String> {
    let mut prepared = session::prepare(dir).map_err(|e| e.to_string())?;
    let resume = match &resume {
        Some(which) => Some(resume::pick(&prepared, which)?),
        None => None,
    };
    if let TrustState::NeedsApproval { summary } = prepared.settings.trust.clone()
        && tui::trust_prompt(&summary).map_err(|e| e.to_string())?
    {
        prepared.approve_trust().map_err(|e| e.to_string())?;
    }
    let style = style_for(&prepared);
    let info = ShellInfo {
        subagents_max: prepared.settings.config.subagents.max,
        style,
        initial_prompt: prompt,
        clear_on_start: prepared.settings.config.general.clear_on_start,
        resize_settle_ms: prepared.settings.config.general.resize_settle_ms,
    };
    let clear_scrollback = prepared.settings.config.general.clear_scrollback;
    let (home, launch) = (prepared.home.clone(), prepared.launch.clone());
    let options = SessionOptions {
        resume,
        approvals: Approvals::Interactive,
        mode: yolo.then_some(PermissionMode::Yolo),
        style: Some(style),
        builder: Some(Box::new(move |b| {
            commands_bin::register(b, home.clone(), launch.clone());
            commands_creds::register(b, home.clone(), launch.clone());
            commands_decision::register(b, home, launch);
        })),
    };
    let (front, handle) = session::open(prepared, options).map_err(|e| e.to_string())?;
    tui::run(front, info, dir, clear_scrollback)
        .await
        .map_err(|e| e.to_string())?;
    handle.wait().await.map_err(|e| e.to_string())
}

/// Runs `prompt` to completion in the project at `dir` and prints the transcript. An
/// untrusted `.teff/` surface stays removed and its warning goes to stderr. Returns the
/// process exit code.
pub async fn headless(dir: &Path, prompt: String, images: Vec<ImageInput>, yolo: bool) -> i32 {
    match run_headless(dir, prompt, images, yolo).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error  {e}");
            1
        }
    }
}

async fn run_headless(dir: &Path, prompt: String, images: Vec<ImageInput>, yolo: bool) -> Result<i32, String> {
    let prepared = session::prepare(dir).map_err(|e| e.to_string())?;
    for warning in &prepared.settings.warnings {
        eprintln!("warning  {warning}");
    }
    let style = style_for(&prepared);
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        mode: yolo.then_some(PermissionMode::Yolo),
        style: Some(style),
        ..Default::default()
    };
    let (front, handle) = session::open(prepared, options).map_err(|e| e.to_string())?;
    let require = yolo.then_some(PermissionMode::Yolo);
    let code = headless::run(front, prompt, images, &mut std::io::stdout(), style, require).await;
    handle.wait().await.map_err(|e| e.to_string())?;
    Ok(code)
}
