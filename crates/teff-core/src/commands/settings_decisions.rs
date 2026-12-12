//! The decisions switch of the first settings view: what Enter on the decisions row does.

use std::path::Path;

use teff_provider::Registry;
use teff_provider::provider::is_decisions;

use crate::config::{self, Settings, Target, TeffHome};
use crate::engine::CommandCx;
use crate::judge_privacy::consent_text;
use crate::judge_source::{Deps, SourceState, pin_from};
use crate::judge_transport::Source;

/// The line said when every source was refused.
pub const STAYS_OFF: &str = "decisions stay off: no source was agreed";
const NO_SOURCE: &str = "decisions stay off: no decision source is configured";
const NO_HOME: &str = "cannot find the user settings; nothing was changed";

/// One consent question the switch asks before it turns decisions on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceAsk {
    pub source: Source,
    /// The consent text the person answers yes or no to.
    pub text: String,
}

/// What the switch did: a value to write, questions to ask first, or nothing but a line to say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Toggle {
    Set(String),
    Ask(Vec<SourceAsk>),
    Unchanged(String),
}

// [SOT:settings:decisions-consent] `toggle` flips `judge.mode`; on needs a consent stored in the user file.
pub fn toggle(cx: &CommandCx<'_>, current: &str) -> Toggle {
    if current != "off" {
        return Toggle::Set("off".into());
    }
    let sources = configured(cx);
    if sources.is_empty() {
        return Toggle::Unchanged(NO_SOURCE.into());
    }
    let asks: Vec<SourceAsk> = sources
        .iter()
        .filter(|(source, _)| !agreed_to(cx, *source))
        .map(|(source, provider)| ask_for(*source, Some(provider)))
        .collect();
    if asks.is_empty() { Toggle::Set("auto".into()) } else { Toggle::Ask(asks) }
}

/// What a set of answers is for: the decisions switch, or the choice of one decision source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Mode,
    Source(Source),
}

/// Choosing `wanted` as `judge.source`: `Set(source)` when it is agreed, else `Ask` for that source first.
pub fn pick_source(cx: &CommandCx<'_>, wanted: Source) -> Toggle {
    if agreed_to(cx, wanted) {
        return Toggle::Set(wanted.as_str().into());
    }
    let sources = configured(cx);
    let provider = sources.iter().find(|(source, _)| *source == wanted).map(|(_, p)| p.as_str());
    Toggle::Ask(vec![ask_for(wanted, provider)])
}

/// The answers to `asks`: stores a consent in the user file for each asked source in `agreed`, then says what `purpose` becomes.
pub fn answer(cx: &CommandCx<'_>, purpose: Purpose, asks: &[SourceAsk], agreed: &[Source]) -> Toggle {
    let Some(home) = home_of(cx) else {
        return Toggle::Unchanged(NO_HOME.into());
    };
    for ask in asks.iter().filter(|ask| agreed.contains(&ask.source)) {
        let key = format!("judge.consent.{}", ask.source.as_str());
        if let Err(e) = config::set(&home, cx.project(), &key, "true", Target::Global) {
            return Toggle::Unchanged(e.to_string());
        }
    }
    match purpose {
        Purpose::Mode if configured(cx).iter().any(|(source, _)| agreed_to(cx, *source)) => Toggle::Set("auto".into()),
        Purpose::Mode => Toggle::Unchanged(STAYS_OFF.into()),
        Purpose::Source(wanted) if agreed_to(cx, wanted) => Toggle::Set(wanted.as_str().into()),
        Purpose::Source(wanted) => {
            Toggle::Unchanged(format!("the decision source is unchanged: {} was not agreed", wanted.vendor()))
        }
    }
}

/// The help line of the decisions row: the sources agreed in the user file.
pub fn agreed_line(cx: &CommandCx<'_>) -> String {
    let names: Vec<&str> =
        [Source::Google, Source::Jev].into_iter().filter(|s| agreed_to(cx, *s)).map(Source::vendor).collect();
    if names.is_empty() { "agreed sources: none".into() } else { format!("agreed sources: {}", names.join(", ")) }
}

fn home_of(cx: &CommandCx<'_>) -> Option<TeffHome> {
    // the project folder is `<home>/library/<name>-<id>/`
    cx.folder().parent().and_then(Path::parent).map(TeffHome::at)
}

/// Whether the user file holds the consent; a project file or `--set` value is never an answer.
fn agreed_to(cx: &CommandCx<'_>, source: Source) -> bool {
    home_of(cx)
        .and_then(|home| std::fs::read_to_string(home.config_toml()).ok())
        .and_then(|text| text.parse::<toml_edit::DocumentMut>().ok())
        .and_then(|doc| doc.get("judge")?.get("consent")?.get(source.as_str())?.as_bool())
        .unwrap_or(false)
}

/// The configured sources, Google then Jev, each with its provider id: the live lane's, else one found by key.
fn configured(cx: &CommandCx<'_>) -> Vec<(Source, String)> {
    let lanes = cx.get::<SourceState>().map(|s| s.report()).unwrap_or_default();
    let mut keyed = None;
    [Source::Google, Source::Jev]
        .into_iter()
        .filter_map(|source| {
            if let Some(lane) = lanes.iter().find(|l| l.source == source) {
                return Some((source, lane.provider.clone()));
            }
            // no lane exists before a first consent, so the keys say what is configured
            let found = keyed
                .get_or_insert_with(|| home_of(cx).map(|home| keyed_sources(cx.settings(), &home)).unwrap_or_default());
            found.iter().find(|(s, _)| *s == source).cloned()
        })
        .collect()
}

/// The sources a key or an explicit judge model configures, as the setup step lists them; reads keys, sends nothing.
fn keyed_sources(settings: &Settings, home: &TeffHome) -> Vec<(Source, String)> {
    let deps = Deps::real(home);
    let providers = crate::providers::provider_settings(&settings.config);
    let Ok(registry) = Registry::from_catalogue(&deps.catalogue, &providers) else {
        return Vec::new();
    };
    let keyed = |id: &str| registry.provider(id).is_some_and(|entry| (deps.key)(entry).is_some());
    let mut out = Vec::new();
    if keyed("google") {
        out.push((Source::Google, "google".to_string()));
    }
    let jev = settings
        .workflow
        .judge_models()
        .first()
        .map(|model| model.provider.clone())
        .filter(|provider| provider != "google")
        .or_else(|| pin_from(settings, &deps.data).filter(|id| keyed(id)))
        .or_else(|| deps.data.sources.iter().map(|s| &s.provider).find(|id| keyed(id)).cloned())
        .or_else(|| registry.providers().find(|e| is_decisions(e) && keyed(&e.id)).map(|e| e.id.clone()));
    if let Some(provider) = jev {
        out.push((Source::Jev, provider));
    }
    out
}

/// The consent text of `source` served by `provider`, followed by the question line.
fn ask_for(source: Source, provider: Option<&str>) -> SourceAsk {
    let gateway = match source {
        Source::Google => None,
        Source::Jev => provider.map(|id| match id {
            "openrouter" => "OpenRouter",
            "vercel" => "Vercel AI Gateway",
            "typesafe" => "TypeSafe",
            other => other,
        }),
    };
    let label = match (source, gateway) {
        (Source::Google, _) => "Gemini Decision (Google)".to_string(),
        (Source::Jev, Some(name)) => format!("Jev ({name})"),
        (Source::Jev, None) => "Jev".to_string(),
    };
    let text = format!("{}\nAllow cards to leave this machine for {label}?", consent_text(source, gateway));
    SourceAsk { source, text }
}
