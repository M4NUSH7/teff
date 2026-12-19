//! The decisions switch of the first settings view: what Enter on the decisions row does.

use std::path::Path;

use teff_provider::Registry;
use teff_provider::provider::is_decisions;

use crate::config::{Settings, TeffHome};
use crate::engine::CommandCx;
use crate::judge_source::{Deps, SourceState};

const NO_SOURCE: &str = "decisions stay off: no decision source is configured";

/// What the switch did: a value to write, or nothing but a line to say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Toggle {
    Set(String),
    Unchanged(String),
}

// [SOT:settings:decisions-switch] `toggle` flips `judge.mode`; on needs a configured source.
pub fn toggle(cx: &CommandCx<'_>, current: &str) -> Toggle {
    if current != "off" {
        return Toggle::Set("off".into());
    }
    if configured(cx) { Toggle::Set("auto".into()) } else { Toggle::Unchanged(NO_SOURCE.into()) }
}

fn home_of(cx: &CommandCx<'_>) -> Option<TeffHome> {
    // the project folder is `<home>/library/<name>-<id>/`
    cx.folder().parent().and_then(Path::parent).map(TeffHome::at)
}

/// A source is configured: a live lane, else one found by key.
fn configured(cx: &CommandCx<'_>) -> bool {
    cx.get::<SourceState>().is_some_and(|s| !s.report().is_empty())
        || home_of(cx).is_some_and(|home| keyed(cx.settings(), &home))
}

/// A key or an explicit judge model configures a source, as the setup step lists them; reads keys, sends nothing.
fn keyed(settings: &Settings, home: &TeffHome) -> bool {
    let deps = Deps::real(home);
    let providers = crate::providers::provider_settings(&settings.config);
    let Ok(registry) = Registry::from_catalogue(&deps.catalogue, &providers) else {
        return false;
    };
    let keyed = |id: &str| registry.provider(id).is_some_and(|entry| (deps.key)(entry).is_some());
    keyed("google")
        || settings.workflow.judge_models().first().is_some_and(|model| model.provider != "google")
        || crate::judge_source::jev_sources().iter().any(|s| keyed(&s.provider))
        || registry.providers().any(|e| is_decisions(e) && keyed(&e.id))
}
