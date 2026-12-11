use std::path::Path;

use teff_core::config;
use teff_core::judge_privacy::consent_text;
use teff_core::judge_transport::Source;
use teff_provider::decisions::DecisionsData;
use teff_provider::keys::{self, KeyStore, OsVault};
use teff_provider::provider::is_decisions;

use crate::cmd::setup::{Result, SetupContext, SetupError, SetupStep};
use crate::provider_cmd::{Terminal, Ui};

// [SOT:judge:consent] Remote question cards require an explicit global opt-in, defaulting to No.
pub struct StepJudgeConsent;

impl SetupStep for StepJudgeConsent {
    fn name(&self) -> &'static str {
        "judge consent"
    }
    fn run(&self, ctx: &SetupContext) -> Result<()> {
        let launch = std::env::current_dir().map_err(|e| SetupError::Message(e.to_string()))?;
        run_with(ctx, &launch, &Terminal, &|name| std::env::var(name).ok(), &OsVault::default_location())
    }
}

/// The decision sources that have a key, in the order Google, Jev; Jev carries the provider id it was found by.
pub(crate) fn consent_sources(
    settings: &config::Settings,
    registry: &teff_provider::Registry,
    has_key: &dyn Fn(&str) -> bool,
) -> Vec<(Source, Option<String>)> {
    let keyed = |id: &str| registry.provider(id).is_some() && has_key(id);
    let mut out = Vec::new();
    if keyed("google") {
        out.push((Source::Google, None));
    }
    let explicit = settings
        .workflow
        .judge_models()
        .first()
        .map(|model| model.provider.clone())
        .filter(|provider| provider != "google");
    let table = DecisionsData::default();
    let jev = explicit
        .or_else(|| {
            let mut listed = table.sources.iter().map(|s| s.provider.as_str());
            listed.find(|id| keyed(id)).map(str::to_string)
        })
        .or_else(|| {
            registry
                .providers()
                .find(|entry| is_decisions(entry) && has_key(&entry.id))
                .map(|entry| entry.id.clone())
        });
    if let Some(provider) = jev {
        out.push((Source::Jev, Some(provider)));
    }
    out
}

/// `OpenRouter`, `Vercel AI Gateway`, `TypeSafe`, else the provider's own name.
fn gateway_name(id: &str, registry: &teff_provider::Registry) -> String {
    match id {
        "openrouter" => "OpenRouter".into(),
        "vercel" => "Vercel AI Gateway".into(),
        "typesafe" => "TypeSafe".into(),
        _ => registry
            .provider(id)
            .map_or_else(|| id.to_string(), |entry| entry.name.clone()),
    }
}

/// One consent question per source in `consent_sources` that is not yet consented; keys are read through `env` and `store`; a yes is written with `Target::Global.set_all(...)`.
pub(crate) fn run_with(
    ctx: &SetupContext,
    launch: &Path,
    ui: &dyn Ui,
    env: &dyn Fn(&str) -> Option<String>,
    store: &dyn KeyStore,
) -> Result<()> {
    let project = teff_store::project::discover(launch)?;
    let library = teff_store::Library::open(&ctx.home)?;
    let (settings, _) = config::load_with_sources(&ctx.home, &project, &library, launch)?;
    let registry = teff_provider::Registry::load(
        &ctx.home.cache(),
        &teff_core::providers::provider_settings(&settings.config),
    )
    .map_err(|e| SetupError::Message(e.to_string()))?;
    let has_key = |id: &str| {
        registry.provider(id).is_some_and(|entry| {
            keys::lookup_with(id, &entry.key_env, env, store).is_some()
        })
    };
    for (source, provider) in consent_sources(&settings, &registry, &has_key) {
        let remote = provider
            .as_deref()
            .or((source == Source::Google).then_some("google"))
            .and_then(|id| registry.provider(id))
            .is_none_or(|entry| !entry.local);
        if settings.config.judge.consent_for(source) || !remote {
            continue;
        }
        let gateway = provider.as_deref().map(|id| gateway_name(id, &registry));
        ui.say(&consent_text(source, gateway.as_deref()));
        if ctx.offline.is_some() || !ui.interactive() {
            continue;
        }
        let label = match &gateway {
            Some(name) => format!("Jev ({name})"),
            None => "Gemini Decision (Google)".to_string(),
        };
        if ui.confirm(&format!("Allow cards to leave this machine for {label}?")) {
            let key = format!("judge.consent.{}", source.as_str());
            config::Target::Global.set_all(&ctx.home, &project, &[(key.as_str(), "true")])?;
        }
    }
    Ok(())
}
