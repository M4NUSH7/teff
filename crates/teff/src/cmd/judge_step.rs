use std::path::Path;

use teff_core::config;
use teff_provider::decisions::capable_models;
use teff_provider::probe::{self, CapabilityFile};

use crate::cmd::setup::{Result, SetupContext, SetupError, SetupStep};
use crate::provider_cmd::{Terminal, Ui};

pub struct StepJudge;

impl SetupStep for StepJudge {
    fn name(&self) -> &'static str {
        "judge model"
    }
    fn retry(&self) -> &'static str {
        "teff setup"
    }
    fn run(&self, ctx: &SetupContext) -> Result<()> {
        let launch = std::env::current_dir().map_err(|e| SetupError::Message(e.to_string()))?;
        run_with(ctx, &launch, &Terminal)
    }
}

fn run_with(ctx: &SetupContext, launch: &Path, ui: &dyn Ui) -> Result<()> {
    let result = offer(ctx, launch, ui);
    ui.say("Judge consent is unchanged; this step never enables judge.consent.google or judge.consent.jev.");
    result
}

fn offer(ctx: &SetupContext, launch: &Path, ui: &dyn Ui) -> Result<()> {
    let project = teff_store::project::discover(launch)?;
    let library = teff_store::Library::open(&ctx.home)?;
    let (settings, _) = config::load_with_sources(&ctx.home, &project, &library, launch)?;
    let providers = teff_core::providers::provider_settings(&settings.config);
    let registry = teff_provider::Registry::load(&ctx.home.cache(), &providers)
        .map_err(|e| SetupError::Message(e.to_string()))?;
    let catalogue = probe::effective_catalogue(&ctx.home.cache());
    let capabilities = CapabilityFile::load(&ctx.home.cache().join(probe::CAPABILITIES_FILE));
    let mut models = Vec::new();
    for entry in registry.providers() {
        let active = settings.config.providers.contains_key(&entry.id)
            || if entry.local {
                crate::cmd::setup::local_answers(ctx, entry)
            } else {
                teff_provider::keys::lookup(&entry.id, &entry.key_env).is_some()
            };
        if active {
            models.extend(
                capable_models(entry, &catalogue, &capabilities, providers.get(&entry.id))
                    .into_iter()
                    .map(|m| format!("{}/{m}", entry.id)),
            );
        }
    }
    models.sort();
    models.dedup();
    ui.say("Judge-capable models:");
    if models.is_empty() {
        ui.say("  none; run teff provider check after configuring a decisions model");
    }
    for (i, model) in models.iter().enumerate() {
        ui.say(&format!("  {}. {model}", i + 1));
    }
    if !ui.interactive() || models.is_empty() {
        return Ok(());
    }
    let default = models.len() == 1 && settings.workflow.judge_models().is_empty();
    let prompt = if default {
        "Use this judge model? [Y/n] "
    } else {
        "Choose a judge model (number or provider/model; Enter to skip): "
    };
    let Some(answer) = ui.line(prompt) else {
        return Ok(());
    };
    let answer = answer.trim();
    let selected = if default && matches!(answer.to_ascii_lowercase().as_str(), "" | "y" | "yes") {
        models.first()
    } else {
        answer
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| models.get(n))
            .or_else(|| models.iter().find(|m| m.as_str() == answer))
    };
    if let Some(model) = selected {
        config::set(
            &ctx.home,
            &project,
            "workflow.roles.judge",
            model,
            config::Target::Global,
        )?;
        ui.say(&format!("wrote workflow.roles.judge: {model}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use teff_provider::WireFormat;
    use teff_provider::probe::CapabilityRecord;

    struct Scripted {
        interactive: bool,
        output: RefCell<Vec<String>>,
        answer: String,
    }
    impl Ui for Scripted {
        fn interactive(&self) -> bool {
            self.interactive
        }
        fn line(&self, _: &str) -> Option<String> {
            Some(self.answer.clone())
        }
        fn secret(&self, _: &str) -> Option<String> {
            panic!("judge setup never asks for a key")
        }
        fn say(&self, text: &str) {
            self.output.borrow_mut().push(text.into());
        }
    }

    #[test]
    fn judge_step_text_names_the_new_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let home = config::TeffHome::at(tmp.path().join("home"));
        let root = tmp.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(home.root()).unwrap();
        let ctx = SetupContext::new(home, None).unwrap();
        let ui = Scripted {
            interactive: false,
            output: RefCell::new(vec![]),
            answer: String::new(),
        };
        run_with(&ctx, &root, &ui).unwrap();
        assert_eq!(
            ui.output.borrow().last().unwrap(),
            "Judge consent is unchanged; this step never enables judge.consent.google or judge.consent.jev."
        );
    }

    #[test]
    fn scripted_choice_writes_the_role_and_noninteractive_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = config::TeffHome::at(tmp.path().join("home"));
        let root = tmp.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(home.root()).unwrap();
        std::fs::write(home.config_toml(), "[providers.fixture]\nbase_url = 'http://127.0.0.1:1/v1'\nformat = 'chat_completions'\n").unwrap();
        let mut capabilities = CapabilityFile::default();
        for model in ["first", "second"] {
            capabilities.insert(
                "fixture",
                model,
                CapabilityRecord {
                    checked_at: 1,
                    streaming: false,
                    tool_calls: false,
                    parallel_tool_calls: None,
                    decisions: Some(true),
                    usage_fields: vec![],
                    format: WireFormat::ChatCompletions,
                    error: None,
                },
            );
        }
        capabilities
            .save(&home.cache().join(probe::CAPABILITIES_FILE))
            .unwrap();
        let ctx = SetupContext::new(home.clone(), None).unwrap();
        let ui = Scripted {
            interactive: false,
            output: RefCell::new(vec![]),
            answer: "2".into(),
        };
        run_with(&ctx, &root, &ui).unwrap();
        let workflow_toml = home.root().join("workflow.toml");
        assert!(!workflow_toml.exists());
        assert!(
            ui.output
                .borrow()
                .iter()
                .any(|s| s.contains("fixture/first"))
        );
        let ui = Scripted {
            interactive: true,
            ..ui
        };
        run_with(&ctx, &root, &ui).unwrap();
        // 20/01: the editor writes the global `workflow.toml`, where a role is `agents.<role>.models`.
        let value: serde_json::Value =
            serde_json::to_value(toml::from_str::<toml::Table>(&std::fs::read_to_string(&workflow_toml).unwrap()).unwrap()).unwrap();
        assert_eq!(
            value["agents"]["judge"]["models"],
            serde_json::json!(["fixture/second"])
        );
        let project = teff_store::project::discover(&root).unwrap();
        let library = teff_store::Library::open(&home).unwrap();
        assert!(
            !config::load(&home, &project, &library)
                .unwrap()
                .config
                .judge
                .any_consent()
        );
        assert!(
            ui.output
                .borrow()
                .last()
                .unwrap()
                .contains("consent is unchanged")
        );
    }
}
