use std::path::Path;

use teff_core::config;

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
        run_with(ctx, &launch, &Terminal)
    }
}

fn run_with(ctx: &SetupContext, launch: &Path, ui: &dyn Ui) -> Result<()> {
    let project = teff_store::project::discover(launch)?;
    let library = teff_store::Library::open(&ctx.home)?;
    let (settings, _) = config::load_with_sources(&ctx.home, &project, &library, launch)?;
    let registry = teff_provider::Registry::load(
        &ctx.home.cache(),
        &teff_core::providers::provider_settings(&settings.config),
    )
    .map_err(|e| SetupError::Message(e.to_string()))?;
    let destinations: Vec<_> = settings
        .workflow
        .judge_models()
        .iter()
        .filter(|model| {
            registry
                .provider(&model.provider)
                .is_none_or(|entry| !entry.local)
        })
        .map(|model| format!("{}/{}", model.provider, model.model))
        .collect();
    if destinations.is_empty() {
        return Ok(());
    }
    ui.say(&format!("Remote judge: {}. The question text, evidence card and a harness context block leave this machine. Secrets, paths outside the project and your judge.redact patterns are removed. Turn it off with judge.consent.google = false and judge.consent.jev = false, or judge.mode = \"off\".", destinations.join(", ")));
    if ctx.offline.is_some() || !ui.interactive() {
        return Ok(());
    }
    if ui.confirm("Allow cards to leave this machine for the remote judge?") {
        for key in ["judge.consent.google", "judge.consent.jev"] {
            config::set(&ctx.home, &project, key, "true", config::Target::Global)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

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
            run_with(&ctx, &root, &ui).unwrap();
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
