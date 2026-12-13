use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::future::BoxFuture;
use regex::{Captures, Regex, RegexBuilder};
use teff_gate::ask::{Asker, JudgeStatus};
use teff_gate::judge::{JudgeMode, Redactor};

use crate::config::{self, ProjectRef, TeffHome};
use crate::engine::EngineBuilder;
use crate::gate::DecisionSink;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::judge_context::{drop_outside_root, redact_secrets};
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

// [SOT:judge:refresh] Mode, redaction and cascade are re-read from the settings at each prompt.
pub struct JudgeRefresh {
    home: TeffHome,
    project: ProjectRef,
    launch: PathBuf,
    ask: Arc<Asker>,
    valid: bool,
}

impl JudgeRefresh {
    pub fn refresh(&self) {
        let settings = config::Library::open(&self.home).ok().and_then(|library| {
            config::load_with_sources(&self.home, &self.project, &library, &self.launch).ok()
        });
        // [SOT:judge:cascade] `judge.cascade` is read from the settings this refresh already loaded.
        if let Some((settings, _)) = &settings {
            self.ask.set_cascade(settings.config.judge.cascade);
        }
        let mode = settings.map_or(JudgeMode::Off, |(settings, _)| settings.config.judge.mode);
        self.ask.set_mode(if self.valid {
            mode
        } else {
            invalid_pattern_mode(mode)
        });
    }
}

impl Hook for JudgeRefresh {
    fn name(&self) -> &str {
        "judge refresh"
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
    let refresh = Arc::new(JudgeRefresh {
        home: p.home.clone(),
        project: p.project.clone(),
        launch: p.launch.clone(),
        ask: ask.clone(),
        valid: redactor.is_ok(),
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
            crate::judge_source::install(b, p, ask, sink);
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
    b.hook(refresh.clone());
    b.put(refresh);
}
