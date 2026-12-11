use std::path::Path;

use teff_core::config;
use teff_core::judge_transport::Source;
use teff_provider::keys::{KeyStore, OsVault};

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
#[allow(dead_code)] // stub: the setup consent question calls it
pub(crate) fn consent_sources(
    _settings: &config::Settings,
    _registry: &teff_provider::Registry,
    _has_key: &dyn Fn(&str) -> bool,
) -> Vec<(Source, Option<String>)> {
    unimplemented!()
}

/// One consent question per source in `consent_sources` that is not yet consented; keys are read through `env` and `store`; a yes is written with `Target::Global.set_all(...)`.
pub(crate) fn run_with(
    _ctx: &SetupContext,
    _launch: &Path,
    _ui: &dyn Ui,
    _env: &dyn Fn(&str) -> Option<String>,
    _store: &dyn KeyStore,
) -> Result<()> {
    unimplemented!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct NoKeys;
    impl KeyStore for NoKeys {
        fn get(&self, _: &str) -> Option<String> {
            None
        }
    }

    struct Scripted {
        interactive: bool,
        answer: String,
        output: RefCell<Vec<String>>,
        prompts: RefCell<Vec<String>>,
    }
    impl Ui for Scripted {
        fn interactive(&self) -> bool {
            self.interactive
        }
        fn line(&self, prompt: &str) -> Option<String> {
            self.prompts.borrow_mut().push(prompt.into());
            Some(self.answer.clone())
        }
        fn secret(&self, _: &str) -> Option<String> {
            panic!("no key prompt")
        }
        fn say(&self, text: &str) {
            self.output.borrow_mut().push(text.into());
        }
    }

    #[test]
    fn consent_requires_explicit_yes_and_skips_local_or_empty_roles() {
        for (role, local, interactive, offline, answer, writes, notices) in [
            (true, false, true, false, "yes", true, 1),
            (true, false, true, false, "no", false, 1),
            (true, false, true, false, "", false, 1),
            (true, false, false, false, "yes", false, 1),
            (true, false, true, true, "yes", false, 1),
            (true, true, true, false, "yes", false, 0),
            (false, false, true, false, "yes", false, 0),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let home = config::TeffHome::at(temp.path().join("home"));
            std::fs::create_dir_all(home.root()).unwrap();
            let root = temp.path().join("project");
            std::fs::create_dir_all(&root).unwrap();
            let base = if local {
                "http://127.0.0.1:1/v1"
            } else {
                "https://mock.invalid/v1"
            };
            let original =
                format!("[providers.mock]\nbase_url='{base}'\nformat='chat_completions'\n");
            std::fs::write(home.config_toml(), &original).unwrap();
            if role {
                std::fs::write(
                    home.workflow_json(),
                    r#"{"roles":{"judge":["mock/judge-model"]}}"#,
                )
                .unwrap();
            }
            let ctx = SetupContext::new(home.clone(), offline.then(|| temp.path().to_path_buf()))
                .unwrap();
            let ui = Scripted {
                interactive,
                answer: answer.into(),
                output: RefCell::new(vec![]),
                prompts: RefCell::new(vec![]),
            };
            run_with(&ctx, &root, &ui, &|_| None, &NoKeys).unwrap();
            let config: config::Config =
                toml::from_str(&std::fs::read_to_string(home.config_toml()).unwrap()).unwrap();
            assert_eq!(config.judge.consent.google, writes);
            assert_eq!(config.judge.consent.jev, writes);
            if !writes {
                assert_eq!(
                    std::fs::read_to_string(home.config_toml()).unwrap(),
                    original
                );
            }
            assert_eq!(ui.output.borrow().len(), notices);
            if notices == 1 {
                let output = ui.output.borrow().join("\n");
                for text in [
                    "mock/judge-model",
                    "question text",
                    "evidence card",
                    "harness context block",
                    "Secrets",
                    "paths outside",
                    "judge.consent.google = false",
                    "judge.consent.jev = false",
                    "judge.mode = \"off\"",
                ] {
                    assert!(output.contains(text), "{output}");
                }
            }
            let prompts = ui.prompts.borrow();
            assert_eq!(
                prompts.len(),
                usize::from(notices == 1 && interactive && !offline)
            );
            assert!(prompts.iter().all(|prompt| prompt.ends_with("[y/N] ")));
        }
    }
}
