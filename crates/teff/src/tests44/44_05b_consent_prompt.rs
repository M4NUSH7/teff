//! `teff setup` asks one consent question per decision source that has a key; one answer never extends to the other.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;

use teff_core::config::{self, TeffHome};
use teff_core::judge_privacy::consent_text;
use teff_core::judge_transport::Source;
use teff_provider::keys::KeyStore;

use crate::cmd::judge_consent::run_with;
use crate::cmd::setup::SetupContext;
use crate::provider_cmd::Ui;

const GOOGLE_PROMPT: &str = "Allow cards to leave this machine for Gemini Decision (Google)? [y/N] ";
const GOOGLE_KEY: (&str, &str) = ("GOOGLE_API_KEY", "fixture-google-key-0001");
const OPENROUTER_KEY: (&str, &str) = ("OPENROUTER_API_KEY", "fixture-openrouter-key-0002");
const MOCK: &str = "[providers.mock]\nbase_url='https://mock.invalid/v1'\nformat='chat_completions'\n";
const MOCK_LOCAL: &str = "[providers.mock]\nbase_url='http://127.0.0.1:1/v1'\nformat='chat_completions'\n";
const MOCK_ROLE: &str = r#"{"roles":{"judge":["mock/judge-model"]}}"#;

/// A terminal that answers each question from a queue and keeps what was said and asked.
struct Scripted {
    interactive: bool,
    answers: RefCell<VecDeque<String>>,
    output: RefCell<Vec<String>>,
    prompts: RefCell<Vec<String>>,
}

impl Ui for Scripted {
    fn interactive(&self) -> bool {
        self.interactive
    }

    fn line(&self, prompt: &str) -> Option<String> {
        self.prompts.borrow_mut().push(prompt.into());
        self.answers.borrow_mut().pop_front()
    }

    fn secret(&self, _: &str) -> Option<String> {
        panic!("no key prompt")
    }

    fn say(&self, text: &str) {
        self.output.borrow_mut().push(text.into());
    }
}

struct NoKeys;

impl KeyStore for NoKeys {
    fn get(&self, _: &str) -> Option<String> {
        None
    }
}

struct Rig {
    temp: tempfile::TempDir,
    home: TeffHome,
    root: PathBuf,
}

/// A home with `config_toml` written and, when given, a `workflow.json`.
fn rig(config_toml: &str, workflow: Option<&str>) -> Rig {
    let temp = tempfile::tempdir().unwrap();
    let home = TeffHome::at(temp.path().join("home"));
    std::fs::create_dir_all(home.root()).unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(home.config_toml(), config_toml).unwrap();
    if let Some(workflow) = workflow {
        std::fs::write(home.workflow_json(), workflow).unwrap();
    }
    Rig { temp, home, root }
}

impl Rig {
    /// Runs the step with keys only from `keys` (no key store), and returns the terminal.
    fn run(&self, interactive: bool, offline: bool, answers: &[&str], keys: &[(&str, &str)]) -> Scripted {
        let ctx = SetupContext::new(self.home.clone(), offline.then(|| self.temp.path().to_path_buf())).unwrap();
        let ui = Scripted {
            interactive,
            answers: RefCell::new(answers.iter().map(|a| a.to_string()).collect()),
            output: RefCell::new(vec![]),
            prompts: RefCell::new(vec![]),
        };
        let env = |name: &str| keys.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string());
        run_with(&ctx, &self.root, &ui, &env, &NoKeys).unwrap();
        ui
    }

    fn consent(&self) -> (bool, bool) {
        let config: config::Config = toml::from_str(&std::fs::read_to_string(self.home.config_toml()).unwrap()).unwrap();
        (config.judge.consent.google, config.judge.consent.jev)
    }

    fn config_bytes(&self) -> Vec<u8> {
        std::fs::read(self.home.config_toml()).unwrap()
    }
}

fn said(ui: &Scripted) -> String {
    ui.output.borrow().join("\n")
}

#[test]
fn t44_05b_google_key_asks_the_google_question_and_writes_only_google() {
    let rig = rig("", None);
    let ui = rig.run(true, false, &["y"], &[GOOGLE_KEY]);
    let output = said(&ui);
    assert!(output.contains(&consent_text(Source::Google, None)), "{output}");
    assert!(!output.contains("Decisions on Jev"), "{output}");
    assert_eq!(*ui.prompts.borrow(), vec![GOOGLE_PROMPT.to_string()]);
    assert_eq!(rig.consent(), (true, false));
}

#[test]
fn t44_05b_jev_key_asks_the_jev_question_with_the_gateway() {
    let rig = rig("", None);
    let ui = rig.run(true, false, &["y"], &[OPENROUTER_KEY]);
    let output = said(&ui);
    assert!(output.contains(&consent_text(Source::Jev, Some("OpenRouter"))), "{output}");
    assert!(output.contains("OpenRouter") && output.contains("TypeSafe"), "{output}");
    assert!(!output.contains("Gemini Decision"), "{output}");
    assert_eq!(*ui.prompts.borrow(), vec!["Allow cards to leave this machine for Jev (OpenRouter)? [y/N] ".to_string()]);
    assert_eq!(rig.consent(), (false, true));
}

#[test]
fn t44_05b_two_keys_two_questions_answered_separately() {
    let rig = rig("", None);
    let ui = rig.run(true, false, &["y", "no"], &[GOOGLE_KEY, OPENROUTER_KEY]);
    let prompts = ui.prompts.borrow().clone();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert_eq!(prompts[0], GOOGLE_PROMPT);
    assert!(prompts[1].contains("Jev (OpenRouter)"), "{prompts:?}");
    let output = said(&ui);
    let google_at = output.find(&consent_text(Source::Google, None)).expect("the Google text");
    let jev_at = output.find(&consent_text(Source::Jev, Some("OpenRouter"))).expect("the Jev text");
    assert!(google_at < jev_at, "Google is asked first");
    assert_eq!(rig.consent(), (true, false));
}

#[test]
fn t44_05b_anything_but_yes_writes_nothing() {
    for answer in ["no", "", "maybe"] {
        let rig = rig("# fixture\n", None);
        let before = rig.config_bytes();
        let ui = rig.run(true, false, &[answer], &[GOOGLE_KEY]);
        assert_eq!(ui.prompts.borrow().len(), 1, "{answer:?}");
        assert_eq!(rig.config_bytes(), before, "{answer:?}");
        assert_eq!(rig.consent(), (false, false));
    }
}

#[test]
fn t44_05b_non_interactive_and_offline_write_nothing_but_still_say_it() {
    for (interactive, offline) in [(false, false), (true, true)] {
        let rig = rig("# fixture\n", None);
        let before = rig.config_bytes();
        let ui = rig.run(interactive, offline, &["y", "y"], &[GOOGLE_KEY, OPENROUTER_KEY]);
        let output = said(&ui);
        for text in [consent_text(Source::Google, None), consent_text(Source::Jev, Some("OpenRouter"))] {
            assert_eq!(output.matches(&text).count(), 1, "interactive {interactive} offline {offline}: {output}");
        }
        assert!(ui.prompts.borrow().is_empty(), "no question without a person");
        assert_eq!(rig.config_bytes(), before);
    }
}

#[test]
fn t44_05b_already_consented_and_local_sources_are_skipped() {
    type Case<'a> = (&'a str, Option<&'a str>, &'a [(&'a str, &'a str)]);
    let cases: [Case; 3] = [
        ("[judge.consent]\ngoogle = true\n", None, &[GOOGLE_KEY]),
        ("[judge.consent]\njev = true\n", None, &[OPENROUTER_KEY]),
        (MOCK_LOCAL, Some(MOCK_ROLE), &[]),
    ];
    for (config_toml, workflow, keys) in cases {
        let rig = rig(config_toml, workflow);
        let before = rig.config_bytes();
        let ui = rig.run(true, false, &["y", "y"], keys);
        assert!(ui.output.borrow().is_empty(), "{config_toml}: {:?}", ui.output.borrow());
        assert!(ui.prompts.borrow().is_empty(), "{config_toml}: {:?}", ui.prompts.borrow());
        assert_eq!(rig.config_bytes(), before);
    }
}

#[test]
fn t44_05b_no_keys_means_no_output() {
    let rig = rig("# fixture\n", None);
    let before = rig.config_bytes();
    let ui = rig.run(true, false, &["y", "y"], &[]);
    assert!(ui.output.borrow().is_empty(), "{:?}", ui.output.borrow());
    assert!(ui.prompts.borrow().is_empty());
    assert_eq!(rig.config_bytes(), before);
}

#[test]
fn t44_05b_explicit_judge_role_counts_as_jev() {
    let rig = rig(MOCK, Some(MOCK_ROLE));
    let ui = rig.run(true, false, &["y"], &[]);
    let output = said(&ui);
    assert!(output.contains("Decisions on Jev send the card text"), "{output}");
    assert!(!output.contains("Gemini Decision"), "{output}");
    let prompts = ui.prompts.borrow().clone();
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].starts_with("Allow cards to leave this machine for Jev ("), "{prompts:?}");
    assert!(prompts[0].ends_with(")? [y/N] "), "{prompts:?}");
    assert_eq!(rig.consent(), (false, true));
}
