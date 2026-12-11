use std::sync::Arc;

use teff_core::engine::EngineBuilder;
use teff_core::gate::DecisionSink;
use teff_core::judge_privacy::{self, ConsentGate, consent_text, consenting};
use teff_core::judge_transport::Source;
use teff_gate::ask::Asker;
use teff_gate::judge::JudgeMode;
use teff_gate::protocol::{Answer, Decoded};
use teff_store::{Db, TeffHome};

const MOCK: &str = "[providers.mock]\nbase_url='https://mock.invalid/v1'\nformat='chat_completions'\n";

const GOOGLE_TEXT: &str = "Decisions on Google send the card text (redacted) and a context block to Google's Gemini Decision API. With a free-tier Google key, Google may use these inputs to improve its products; with a paid-tier key it does not. teff cannot see which tier a key has.";

fn answer() -> Answer {
    Answer { probabilities: vec![0.9], decoded: Decoded::Noul(true), checkpoint: "judge-model".into(), cached: false }
}

struct Fixture {
    _temp: tempfile::TempDir,
    home: TeffHome,
    ask: Arc<Asker>,
    gate: Arc<ConsentGate>,
}

fn write_config(home: &TeffHome, judge: &str) {
    std::fs::write(home.config_toml(), format!("[judge]\n{judge}\n{MOCK}")).unwrap();
}

impl Fixture {
    /// Rewrites the user config with `judge` as the body of its `[judge]` table.
    fn write(&self, judge: &str) {
        write_config(&self.home, judge);
    }

    fn mode(&self) -> JudgeMode {
        self.ask.judge_status().mode
    }
}

/// A gate installed over a temp home whose `[judge]` table is `judge`.
fn fixture(judge: &str) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let home = TeffHome::at(temp.path().join("home"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    write_config(&home, judge);
    // An explicit judge list keeps `judge_source::install` from starting a probe of its own.
    std::fs::write(home.root().join("workflow.json"), r#"{"roles":{"judge":["mock/judge-model"]}}"#).unwrap();
    let prepared = teff_core::session::prepare_in(home.clone(), &root).unwrap();
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap());
    let sink = Arc::new(DecisionSink::new(db));
    let ask = Arc::new(Asker::scripted(Arc::new(|_, _, qs| qs.iter().map(|_| answer()).collect())));
    let mut builder = EngineBuilder::new();
    judge_privacy::install(&mut builder, &prepared, &ask, &sink);
    let gate = builder.get::<ConsentGate>().unwrap();
    Fixture { _temp: temp, home, ask, gate }
}

#[tokio::test]
async fn flags_follow_the_config_per_source() {
    let f = fixture("consent.google=true");
    assert!(f.gate.consent_for(Source::Google));
    assert!(!f.gate.consent_for(Source::Jev));
    assert!(f.gate.consent_any());
    f.gate.refresh();
    assert!(f.gate.consent_for(Source::Google));
    assert!(!f.gate.consent_for(Source::Jev), "a consent for one source is never copied to the other");
    assert!(f.gate.consent_any());
}

#[tokio::test]
async fn no_consent_means_mode_off() {
    let f = fixture("mode='remote'");
    f.gate.refresh();
    assert!(!f.gate.consent_any());
    assert_eq!(f.mode(), JudgeMode::Off);
    f.write("mode='remote'\nconsent.jev=true");
    f.gate.refresh();
    assert!(f.gate.consent_any());
    assert_eq!(f.mode(), JudgeMode::Remote);
}

#[tokio::test]
async fn refresh_applies_a_change_at_the_next_prompt() {
    let f = fixture("");
    f.gate.refresh();
    assert!(!f.gate.consent_for(Source::Google));
    f.write("consent.google=true");
    f.gate.refresh();
    assert!(f.gate.consent_for(Source::Google));
    f.write("");
    f.gate.refresh();
    assert!(!f.gate.consent_for(Source::Google));
}

#[tokio::test]
async fn checker_reads_live_flags() {
    let f = fixture("");
    let check = f.gate.checker();
    assert!(!check(Source::Google));
    f.write("consent.google=true");
    f.gate.refresh();
    assert!(check(Source::Google));
    assert!(!check(Source::Jev));
}

#[test]
fn consenting_drops_sources_without_consent() {
    let flags = |google: bool, jev: bool| move |source: Source| if source == Source::Google { google } else { jev };
    let both = [Source::Google, Source::Jev];
    assert_eq!(consenting(&flags(false, true), &both), [Source::Jev]);
    assert_eq!(consenting(&flags(true, true), &both), [Source::Google, Source::Jev]);
    assert_eq!(consenting(&flags(true, true), &[Source::Jev, Source::Google]), [Source::Jev, Source::Google]);
    assert!(consenting(&flags(false, false), &both).is_empty());
}

#[test]
fn google_text_names_google_and_the_free_tier() {
    assert_eq!(consent_text(Source::Google, None), GOOGLE_TEXT);
}

#[test]
fn jev_text_names_the_gateway_and_typesafe() {
    assert_eq!(
        consent_text(Source::Jev, Some("OpenRouter")),
        "Decisions on Jev send the card text (redacted) and a context block to OpenRouter and to TypeSafe, which runs the Jev model."
    );
    let typesafe = "Decisions on Jev send the card text (redacted) and a context block to TypeSafe, which runs the Jev model.";
    assert_eq!(consent_text(Source::Jev, Some("TypeSafe")), typesafe);
    assert_eq!(consent_text(Source::Jev, None), typesafe);
}

#[tokio::test]
async fn invalid_redaction_pattern_still_turns_the_judge_off() {
    let f = fixture("mode='remote'\nconsent.google=true\nconsent.jev=true\nredact=['(']");
    f.gate.refresh();
    assert!(f.gate.consent_any(), "consent is still read as written");
    assert_eq!(f.mode(), JudgeMode::Off);
}
