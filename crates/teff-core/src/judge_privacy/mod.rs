use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use futures_util::future::BoxFuture;
use regex::{Captures, Regex, RegexBuilder};
use teff_gate::ask::{Asker, JudgeStatus};
use teff_gate::judge::{JudgeMode, Redactor};

use crate::config::{self, JudgeConsent, ProjectRef, TeffHome};
use crate::engine::EngineBuilder;
use crate::gate::DecisionSink;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::judge_context::{drop_outside_root, redact_secrets};
use crate::judge_transport::Source;
use crate::session::Prepared;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternError {
    pub index: usize,
    pub pattern: String,
    pub message: String,
}

// [SOT:judge:privacy] Built-in redaction surrounds bounded user patterns before a card leaves the machine.
pub struct RegexRedactor {
    patterns: Vec<Regex>,
    root: PathBuf,
    secrets: Vec<String>,
    redactions: AtomicU64,
}

impl RegexRedactor {
    pub fn new(
        patterns: &[String],
        root: &Path,
        secrets: Vec<String>,
    ) -> Result<Self, Vec<PatternError>> {
        let mut compiled = Vec::new();
        let mut errors = Vec::new();
        for (index, pattern) in patterns.iter().enumerate() {
            let message = if index >= 50 {
                Some("at most 50 patterns are allowed".into())
            } else if pattern.is_empty() {
                Some("empty patterns are not allowed".into())
            } else if pattern.chars().count() > 200 {
                Some("at most 200 characters are allowed".into())
            } else {
                match RegexBuilder::new(pattern).size_limit(100_000).build() {
                    Ok(regex) => {
                        compiled.push(regex);
                        None
                    }
                    Err(error) => Some(match error {
                        regex::Error::CompiledTooBig(_) => {
                            "compiled pattern exceeds 100000 bytes".into()
                        }
                        _ => "invalid Rust regex syntax".into(),
                    }),
                }
            };
            if let Some(message) = message {
                errors.push(PatternError {
                    index,
                    pattern: pattern.clone(),
                    message,
                });
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(Self {
            patterns: compiled,
            root: root.into(),
            secrets,
            redactions: AtomicU64::new(0),
        })
    }

    pub fn redactions(&self) -> u64 {
        self.redactions.load(Ordering::Relaxed)
    }

    pub fn pattern_count(&self) -> usize {
        self.patterns.len()
    }
}

impl Redactor for RegexRedactor {
    fn redact(&self, text: &str) -> String {
        let mut masked = redact_secrets(text, &self.secrets);
        let mut count = masked
            .matches("<redacted>")
            .count()
            .saturating_sub(text.matches("<redacted>").count());
        for pattern in &self.patterns {
            masked = pattern
                .replace_all(&masked, |_: &Captures<'_>| {
                    count += 1;
                    "<redacted>"
                })
                .into_owned();
        }
        let result = drop_outside_root(&masked, &self.root);
        count += result
            .matches("<outside>")
            .count()
            .saturating_sub(masked.matches("<outside>").count());
        self.redactions.fetch_add(count as u64, Ordering::Relaxed);
        result
    }
}

/// An invalid redact pattern turns the judge off: no card can leave and none is asked.
fn invalid_pattern_mode(_configured: JudgeMode) -> JudgeMode {
    JudgeMode::Off
}

pub fn destination(status: &JudgeStatus) -> Option<String> {
    status
        .leaves_machine
        .then(|| status.remote.as_ref().map(|(p, m)| format!("{p}/{m}")))
        .flatten()
}

pub struct ConsentGate {
    home: TeffHome,
    project: ProjectRef,
    launch: PathBuf,
    ask: Arc<Asker>,
    valid: bool,
    consent: Arc<ConsentFlags>,
}

struct ConsentFlags {
    google: AtomicBool,
    jev: AtomicBool,
}

impl ConsentFlags {
    fn new(consent: JudgeConsent) -> Self {
        Self {
            google: AtomicBool::new(consent.google),
            jev: AtomicBool::new(consent.jev),
        }
    }

    fn get(&self, source: Source) -> bool {
        match source {
            Source::Google => self.google.load(Ordering::Relaxed),
            Source::Jev => self.jev.load(Ordering::Relaxed),
        }
    }

    fn set(&self, consent: JudgeConsent) {
        self.google.store(consent.google, Ordering::Relaxed);
        self.jev.store(consent.jev, Ordering::Relaxed);
    }
}

// [SOT:judge:consenting] The only way a lane list is built: a source without consent gets no lane.
pub fn consenting(consent: &dyn Fn(Source) -> bool, configured: &[Source]) -> Vec<Source> {
    configured
        .iter()
        .copied()
        .filter(|source| consent(*source))
        .collect()
}

// [SOT:judge:consent-text] The vendors that would receive a card, named in the consent prompt.
pub fn consent_text(source: Source, gateway: Option<&str>) -> String {
    match source {
        Source::Google => "Decisions on Google send the card text (redacted) and a context block to Google's Gemini Decision API. With a free-tier Google key, Google may use these inputs to improve its products; with a paid-tier key it does not. teff cannot see which tier a key has.".into(),
        Source::Jev => {
            let via = match gateway {
                Some(name) if name != "TypeSafe" => format!("{name} and to "),
                _ => String::new(),
            };
            format!(
                "Decisions on Jev send the card text (redacted) and a context block to {via}TypeSafe, which runs the Jev model."
            )
        }
    }
}

impl ConsentGate {
    pub fn consent(&self) -> bool {
        self.consent_any()
    }

    // [SOT:judge:consent-source] One flag per source, read live at each prompt.
    pub fn consent_for(&self, source: Source) -> bool {
        self.consent.get(source)
    }

    pub fn consent_any(&self) -> bool {
        self.consent_for(Source::Google) || self.consent_for(Source::Jev)
    }

    /// A closure over the live flags, so a consent change applies without rebuilding the router.
    pub fn checker(&self) -> Arc<dyn Fn(Source) -> bool + Send + Sync> {
        let flags = self.consent.clone();
        Arc::new(move |source| flags.get(source))
    }

    pub fn refresh(&self) {
        let settings = config::Library::open(&self.home).ok().and_then(|library| {
            config::load_with_sources(&self.home, &self.project, &library, &self.launch).ok()
        });
        // [SOT:judge:cascade] `judge.cascade` is read from the settings this refresh already loaded.
        if let Some((settings, _)) = &settings {
            self.ask.set_cascade(settings.config.judge.cascade);
        }
        let (mode, consent) = settings.map_or(
            (JudgeMode::Off, JudgeConsent::default()),
            |(settings, _)| {
                let judge = settings.config.judge;
                (judge.mode, judge.consent)
            },
        );
        self.consent.set(consent);
        self.ask.set_mode(if self.valid {
            mode.with_remote_consent(self.consent_any())
        } else {
            invalid_pattern_mode(mode)
        });
    }
}

impl Hook for ConsentGate {
    fn name(&self) -> &str {
        "judge consent"
    }
    fn wants(&self, kind: HookKind, _: Option<&str>) -> bool {
        kind == HookKind::UserPrompt
    }
    fn run<'a>(&'a self, _: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            self.refresh();
            HookReply::default()
        })
    }
}

pub fn install(b: &mut EngineBuilder, p: &Prepared, ask: &Arc<Asker>, sink: &Arc<DecisionSink>) {
    let judge = &p.settings.config.judge;
    let redactor = RegexRedactor::new(&judge.redact, &p.project.root, vec![]);
    let gate = Arc::new(ConsentGate {
        home: p.home.clone(),
        project: p.project.clone(),
        launch: p.launch.clone(),
        ask: ask.clone(),
        valid: redactor.is_ok(),
        consent: Arc::new(ConsentFlags::new(judge.consent)),
    });
    match redactor {
        Ok(redactor) => {
            let redactor = Arc::new(redactor);
            ask.set_redactor(redactor.clone());
            b.put(redactor);
            if let Ok(handle) = tokio::runtime::Handle::try_current()
                && let Some(mut remote) =
                    crate::judge_remote::RemoteJudge::from_settings(&p.settings, handle)
            {
                remote.route_warnings(ask);
                ask.set_remote(Arc::new(remote));
            }
            crate::judge_source::install(b, p, ask, sink, gate.checker());
            crate::judge_cascade::install(b, p, ask);
        }
        Err(errors) => {
            let error = &errors[0];
            sink.initial_warning(format!(
                "judge: invalid judge.redact pattern {}: {}; remote judge off",
                error.index + 1,
                error.message
            ));
            ask.set_mode(invalid_pattern_mode(judge.mode));
        }
    }
    b.hook(gate.clone());
    b.put(gate);
}
