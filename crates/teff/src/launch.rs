//! The glue between the engine and the two front ends: prepare the launch directory, ask
//! about project trust, open a session, hand its `FrontEnd` to the TUI or the printer.

use std::path::Path;

use teff_core::commands::stored_style;
use teff_core::config::{ScreenKind, TrustState};
use teff_core::kernel::resume as kernel_resume;
use teff_core::kernel::types::KernelState;
use teff_core::protocol::{ImageInput, OutputStyle, PermissionMode, SessionId};
use teff_core::session::{self, Approvals, Prepared, SessionOptions};
use teff_store::Db;

use crate::cmd::resume::{self, Which};
use crate::{commands_bin, commands_creds, commands_decision};
use crate::{headless, rtk_update};
use crate::tui::block::Block;
use crate::tui::{self, ShellInfo};

/// The project's stored output style, else `general.output_style`.
fn style_for(prepared: &Prepared) -> OutputStyle {
    stored_style(&prepared.library, &prepared.project.id)
        .unwrap_or_else(|| session::style_of(prepared.settings.config.general.output_style))
}

/// The replayed blocks, or one note block that says why there are none; never a line on stderr.
fn replay_or_note<E: std::fmt::Display>(loaded: Result<Vec<Block>, E>) -> Vec<Block> {
    match loaded {
        Ok(blocks) => blocks,
        Err(e) => vec![tui::replay::note(format!("could not read the earlier transcript: {e}"))],
    }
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
    let kind = tui::mode::effective(prepared.settings.config.general.screen, tui::term::ansi());
    if let TrustState::NeedsApproval { summary } = prepared.settings.trust.clone() {
        // the full screen asks on its first screen, the inline screen and a pipe ask in text
        let trusted = match kind {
            ScreenKind::Full => tui::full::ask_trust(&summary, dir, prepared.settings.config.general.clear_on_start).await,
            ScreenKind::Inline => tui::trust_prompt(&summary),
        };
        if trusted.map_err(|e| e.to_string())? {
            prepared.approve_trust().map_err(|e| e.to_string())?;
        }
    }
    rtk_update::at_start(&prepared.home, &prepared.settings.config);
    let style = style_for(&prepared);
    let info = ShellInfo {
        subagents_max: prepared.settings.config.subagents.max,
        style,
        initial_prompt: prompt,
        clear_on_start: prepared.settings.config.general.clear_on_start,
        resize_settle_ms: prepared.settings.config.general.resize_settle_ms,
    };
    let clear_scrollback = prepared.settings.config.general.clear_scrollback;
    if let Some(line) = tui::mode::inline_hint(prepared.home.root(), prepared.settings.config.general.screen, false) {
        println!("{line}");
    }
    let db = prepared.paths.memory_db();
    let replay = match (&resume, tui::mode::replay_wanted(kind, resume.is_some())) {
        (Some(id), true) => {
            let loaded = tui::replay::load(&db, &id.0, &prepared.folder);
            let drawn = loaded.as_ref().is_ok_and(|blocks| !blocks.is_empty());
            let mut blocks = replay_or_note(loaded);
            // a faint row says when the session was taken up again, before what is new
            if drawn {
                blocks.push(tui::replay::resumed());
            }
            blocks
        }
        _ => Vec::new(),
    };
    tui::full::use_history(tui::full::History { db, folder: prepared.folder.clone() });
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
    tui::run_with(front, info, dir, clear_scrollback, kind, replay)
        .await
        .map_err(|e| e.to_string())?;
    handle.wait().await.map_err(|e| e.to_string())
}

/// Runs `prompt` to completion in the project at `dir` and prints the transcript. An
/// untrusted `.teff/` surface stays removed and its warning goes to stderr. Returns the
/// process exit code. With `resume` the prompt continues the latest unfinished kernel run.
pub async fn headless(dir: &Path, prompt: String, images: Vec<ImageInput>, yolo: bool, resume: bool) -> i32 {
    match run_headless(dir, prompt, images, yolo, resume).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error  {e}");
            1
        }
    }
}

/// The project store and the run `--resume` continues; `Err` is the line to print before exit 2.
fn resumable(prepared: &Prepared) -> Result<(Db, KernelState), String> {
    if !prepared.settings.workflow.kernel.enabled {
        return Err("kernel is off (workflow.kernel.enabled); nothing to resume".into());
    }
    let fail = |e: String| format!("error  {e}");
    let db = Db::open(&prepared.paths.memory_db()).map_err(|e| fail(e.to_string()))?;
    // With every milestone checkpointed the pipeline would take `continue` as a new request.
    match kernel_resume::latest(&db).map_err(fail)? {
        Some(state) if state.milestones == 0 || state.milestone < state.milestones => Ok((db, state)),
        _ => Err("nothing to resume".into()),
    }
}

async fn run_headless(dir: &Path, prompt: String, images: Vec<ImageInput>, yolo: bool, resume: bool) -> Result<i32, String> {
    let prepared = session::prepare(dir).map_err(|e| e.to_string())?;
    for warning in &prepared.settings.warnings {
        eprintln!("warning  {warning}");
    }
    let found = match resume.then(|| resumable(&prepared)).transpose() {
        Ok(found) => found,
        Err(line) => {
            eprintln!("{line}");
            return Ok(2);
        }
    };
    let style = style_for(&prepared);
    let settings = prepared.settings.clone();
    let options = SessionOptions {
        resume: found.as_ref().map(|(_, state)| SessionId(state.session.clone())),
        approvals: Approvals::DenyAll,
        mode: yolo.then_some(PermissionMode::Yolo),
        style: Some(style),
        ..Default::default()
    };
    let (front, handle) = session::open(prepared, options).map_err(|e| e.to_string())?;
    if let Some((db, state)) = found {
        kernel_resume::prepare(&db, &settings, state)?;
    }
    let require = yolo.then_some(PermissionMode::Yolo);
    let code = headless::run(front, prompt, images, &mut std::io::stdout(), style, require).await;
    handle.wait().await.map_err(|e| e.to_string())?;
    Ok(code)
}

#[cfg(test)]
#[path = "tui/tests/f43_19_replay_note.rs"]
mod f43_19_replay_note;
