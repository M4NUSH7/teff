use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::layers::Span;
use crate::config::vars::{Template, VarSource, VarValue};

pub(crate) const BUILTINS: [(&str, &str); 7] = [
    ("phase", include_str!("templates/phase.md")),
    ("spec", include_str!("templates/spec.md")),
    ("pointers", include_str!("templates/pointers.md")),
    ("dod", include_str!("templates/dod.md")),
    ("e2e", include_str!("templates/e2e.md")),
    ("adr", include_str!("templates/adr.md")),
    ("readme", include_str!("templates/readme.md")),
];

#[derive(Clone, Default)]
pub(super) struct Vars(BTreeMap<String, VarValue>);

impl Vars {
    pub fn project(root: &Path) -> Self {
        let mut vars = Self::default();
        vars.set("project.root", root.display().to_string());
        vars.set(
            "project.name",
            root.file_name().unwrap_or_default().to_string_lossy(),
        );
        vars.set("date", chrono::Utc::now().format("%Y-%m-%d").to_string());
        vars
    }

    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        self.0.insert(name.into(), VarValue::Str(value.into()));
    }

    pub fn list(&mut self, name: &str, values: &[String]) {
        self.0.insert(name.into(), VarValue::List(values.to_vec()));
    }
}

impl VarSource for Vars {
    fn get(&self, name: &str) -> Option<VarValue> {
        self.0.get(name).cloned()
    }
}

pub(super) struct Templates {
    project: PathBuf,
    global: Option<PathBuf>,
}

impl Templates {
    pub fn new(root: &Path) -> Self {
        Self {
            project: root.join(".teff/templates/bld"),
            global: std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| PathBuf::from(home).join(".teff/templates")),
        }
    }

    pub fn render(&self, name: &str, vars: &Vars) -> io::Result<String> {
        let mut text = None;
        let mut paths = vec![self.project.join(format!("{name}.md"))];
        if let Some(global) = &self.global {
            paths.push(global.join(format!("{name}.md")));
        }
        for path in paths {
            match std::fs::read_to_string(path) {
                Ok(found) => {
                    text = Some(found);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let text = text.unwrap_or_else(|| {
            BUILTINS
                .iter()
                .find(|(key, _)| *key == name)
                .expect("built-in template")
                .1
                .into()
        });
        // Extend S2 through its custom namespace without changing the shared variable registry.
        let mut source = String::new();
        let mut rest = text.as_str();
        while !rest.is_empty() {
            if let Some(tail) = rest.strip_prefix("$${") {
                source.push_str("$${");
                rest = tail;
            } else if let Some(tail) = rest.strip_prefix("${task.") {
                source.push_str("${cfg.task.");
                rest = tail;
            } else {
                let ch = rest.chars().next().expect("nonempty template");
                source.push(ch);
                rest = &rest[ch.len_utf8()..];
            }
        }
        Template::parse(&source, Span { line: 1, col: 1 })
            .and_then(|template| template.render_argv(vars))
            .map_err(|error| super::invalid(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_templates_are_fallbacks_and_project_templates_take_precedence() {
        let root = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let project = root.path().join(".teff/templates/bld");
        std::fs::create_dir_all(&project).unwrap();
        let templates = Templates {
            project: project.clone(),
            global: Some(global.path().into()),
        };
        let mut vars = Vars::project(root.path());
        vars.set("cfg.task.title", "Widgets");
        for name in ["phase", "spec", "pointers", "dod", "e2e", "adr", "readme"] {
            let filename = format!("{name}.md");
            std::fs::write(global.path().join(&filename), "global ${task.title}").unwrap();
            assert_eq!(templates.render(name, &vars).unwrap(), "global Widgets");
            std::fs::write(
                project.join(&filename),
                "project ${task.title} $${task.title}",
            )
            .unwrap();
            assert_eq!(
                templates.render(name, &vars).unwrap(),
                "project Widgets ${task.title}"
            );
        }
    }
}
