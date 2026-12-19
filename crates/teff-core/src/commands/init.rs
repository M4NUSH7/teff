//! `/init`: teach the model this codebase without writing project files.

use std::path::Path;
use std::sync::Arc;

use super::menu::{complain, say_lines};
use super::registry::{Command, CommandSpec, Registry};
use crate::engine::{CommandCx, Commands};
use crate::index::CodeIndex;
use crate::init_model::{self, InitDeps};
use crate::sot::SotState;
use futures_util::future::BoxFuture;

pub struct InitCommand {
    spec: CommandSpec,
}

impl Default for InitCommand {
    fn default() -> Self {
        InitCommand {
            spec: CommandSpec::new(
                "init",
                "Teach the model this codebase: index, summary, vocabulary",
                "/init",
            ),
        }
    }
}

#[allow(unused_imports)]
pub use crate::project_init::{teff_md, workflow_json};

// Opening a session makes `state/` and `.gitignore` itself, so neither is the user's content.
fn has_user_files(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| e.file_name() != "state" && e.file_name() != ".gitignore")
    })
}

impl Command for InitCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let root = cx.project().root.clone();
            if !has_user_files(&root.join(".teff")) && !root.join("TEFF.md").exists() {
                say_lines(
                    cx,
                    &["this project has no .teff/ yet; run teff init-teff to create it".into()],
                )
                .await;
            }
            let index = match cx.shared().index.clone() {
                Some(index) => Ok(index),
                None => crate::index::open_code(&teff_store::StorePaths::at(cx.shared().folder.clone()))
                    .map_err(crate::index::IndexError::from)
                    .and_then(|code| CodeIndex::open(code.db, root.clone()))
                    .map(|index| {
                        index.set_error_log(cx.db().clone());
                        Arc::new(index)
                    }),
            };
            match index {
                Ok(index) => {
                    let deps = InitDeps {
                        db: cx.db().clone(),
                        root,
                        project: cx.project().name.clone(),
                        index,
                        models: cx.models().clone(),
                        session: Some(cx.session().clone()),
                    };
                    say_lines(cx, &init_model::run(&deps).await.lines).await;
                }
                Err(e) => say_lines(cx, &[format!("init: indexing failed: {e}")]).await,
            }
            let count = cx
                .get::<SotState>()
                .map(|s| s.snapshot().all().len())
                .unwrap_or(0);
            if count > 0 {
                say_lines(cx, &[format!("vocabulary: {count} keywords kept")]).await;
            } else if let Some(registry) = cx.get::<Registry>() {
                registry.run("sot", "init", cx).await;
            } else {
                complain(cx, "init: the command registry is unavailable");
            }
        })
    }
}
