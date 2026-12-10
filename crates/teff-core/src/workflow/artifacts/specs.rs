use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use teff_gate::plan::{Plan, TaskPlan};

use crate::config::WavesCfg;
use crate::workflow::waves::{CheckOutcome, Wave};

use super::templates::{Templates, Vars};
use super::{adr, inside, next_number, slug, write};

pub(super) struct Specs {
    pub plan: Plan,
    dir: PathBuf,
    units: Vec<String>,
    waves: Vec<Wave>,
    checks: BTreeMap<(String, String), bool>,
}

// [SOT:wf:specs] Plan-derived phase and unit files, check-backed DoD ticks and README rows.
impl Specs {
    pub fn create(root: &Path, cfg: &WavesCfg, plan: &Plan) -> io::Result<Self> {
        let base = Path::new(&cfg.specs_dir);
        let number = next_number(&inside(root, base)?)?;
        inside(root, Path::new(&cfg.adr_dir))?;
        let dir = base.join(format!("{number:02}-{}", slug(&plan.understanding)));
        let units = plan
            .tasks
            .iter()
            .enumerate()
            .map(|(index, task)| format!("{:02}-{}", index + 1, slug(&task.title)))
            .collect();
        let state = Self {
            plan: plan.clone(),
            dir,
            units,
            waves: Vec::new(),
            checks: BTreeMap::new(),
        };
        let templates = Templates::new(root);
        let mut outputs = Vec::new();
        for (index, task) in plan.tasks.iter().enumerate() {
            let vars = state.task_vars(root, index, task);
            for name in ["spec", "pointers", "dod", "e2e"] {
                outputs.push((
                    state
                        .dir
                        .join(&state.units[index])
                        .join(format!("{name}.md")),
                    templates.render(name, &vars)?,
                ));
            }
        }
        for (path, text) in outputs {
            write(root, &path, &text)?;
        }
        adr::drafts(root, Path::new(&cfg.adr_dir), &plan.decisions)?;
        state.readme(root)?;
        Ok(state)
    }

    pub fn start(&mut self, root: &Path, wave: &Wave) -> io::Result<()> {
        if let Some(existing) = self.waves.iter_mut().find(|item| item.id == wave.id) {
            *existing = wave.clone();
        } else {
            self.waves.push(wave.clone());
        }
        let mut vars = Vars::project(root);
        vars.set("phase.id", self.phase());
        vars.set("plan.id", slug(&self.plan.understanding));
        vars.set("wave.id", &wave.id);
        vars.set("cfg.phase.understanding", &self.plan.understanding);
        vars.set(
            "cfg.phase.waves",
            self.waves
                .iter()
                .map(|wave| format!("| {} | {} |", cell(&wave.id), cell(&wave.tasks.join(", "))))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        vars.set(
            "cfg.phase.ownership",
            self.plan
                .tasks
                .iter()
                .flat_map(|task| {
                    task.write_set
                        .iter()
                        .map(|file| format!("| `{}` | {} |", cell(file), cell(&task.id)))
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
        write(
            root,
            &self.dir.join("PHASE.md"),
            &Templates::new(root).render("phase", &vars)?,
        )
    }

    fn phase(&self) -> String {
        self.dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }

    fn task_vars(&self, root: &Path, index: usize, task: &TaskPlan) -> Vars {
        let mut vars = Vars::project(root);
        vars.set("phase.id", self.phase());
        vars.set("plan.id", slug(&self.plan.understanding));
        vars.set("unit.id", &self.units[index]);
        vars.set("cfg.task.id", &task.id);
        vars.set("cfg.task.title", &task.title);
        vars.set("cfg.task.est_lines", task.est_lines.to_string());
        for (name, values) in [
            ("steps", &task.steps),
            ("requirements", &task.requirements),
            ("after", &task.after),
            ("files", &task.files),
            ("write_set", &task.write_set),
            ("verification", &task.verification),
            ("commands", &task.commands),
            ("symbols", &task.symbols),
            ("new_dependencies", &task.new_dependencies),
        ] {
            vars.list(&format!("cfg.task.{name}"), values);
        }
        vars.set(
            "cfg.task.behaviour",
            task.steps
                .iter()
                .enumerate()
                .map(|(index, step)| format!("{}. {step}", index + 1))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        vars.set(
            "cfg.task.requirement_list",
            task.requirements
                .iter()
                .map(|item| format!("- {item}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        vars.set(
            "cfg.task.read_table",
            task.files
                .iter()
                .map(|file| format!("| `{}` | Read |", cell(file)))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        vars.set(
            "cfg.task.write_table",
            task.write_set
                .iter()
                .map(|file| format!("| `{}` | Implement |", cell(file)))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        vars.set(
            "cfg.task.checkboxes",
            task.requirements
                .iter()
                .map(|item| format!("- [ ] {}", label(item)))
                .chain(
                    task.verification
                        .iter()
                        .map(|command| format!("- [ ] `{}`", label(command))),
                )
                .collect::<Vec<_>>()
                .join("\n"),
        );
        vars.set(
            "cfg.task.gates",
            task.verification
                .iter()
                .map(|command| ("Verification", command))
                .chain(task.commands.iter().map(|command| ("Declared", command)))
                .map(|(kind, command)| format!("| {kind} | `{}` | exit 0 |", cell(command)))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        vars
    }

    fn passed(&self, task: &TaskPlan) -> bool {
        !task.verification.is_empty()
            && task
                .verification
                .iter()
                .all(|command| self.checks.get(&(task.id.clone(), command.clone())) == Some(&true))
    }

    pub fn gate(&mut self, root: &Path, wave: &Wave, checks: &[CheckOutcome]) -> io::Result<()> {
        for task in &self.plan.tasks {
            for check in checks {
                let applies = match &check.task {
                    Some(id) => id == &task.id,
                    None => wave.tasks.contains(&task.id),
                };
                if applies {
                    self.checks
                        .insert((task.id.clone(), check.command.clone()), check.passed);
                }
            }
        }
        for (index, task) in self.plan.tasks.iter().enumerate() {
            let mut ticks = BTreeMap::new();
            for requirement in &task.requirements {
                ticks.insert(label(requirement), self.passed(task));
            }
            for command in &task.verification {
                ticks.insert(
                    format!("`{}`", label(command)),
                    self.checks.get(&(task.id.clone(), command.clone())) == Some(&true),
                );
            }
            let relative = self.dir.join(&self.units[index]).join("dod.md");
            let text = std::fs::read_to_string(inside(root, &relative)?)?;
            let text = text
                .lines()
                .map(|line| {
                    let item = line
                        .strip_prefix("- [ ] ")
                        .or_else(|| line.strip_prefix("- [x] "));
                    match item.and_then(|item| ticks.get(item).map(|tick| (item, tick))) {
                        Some((item, tick)) => {
                            format!("- [{}] {item}", if *tick { "x" } else { " " })
                        }
                        None => line.to_owned(),
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            write(root, &relative, &text)?;
        }
        self.readme(root)
    }

    fn readme(&self, root: &Path) -> io::Result<()> {
        let relative = self
            .dir
            .parent()
            .expect("phase has a parent")
            .join("README.md");
        let path = inside(root, &relative)?;
        let mut text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Templates::new(root).render("readme", &Vars::project(root))?
            }
            Err(error) => return Err(error),
        };
        for (index, task) in self.plan.tasks.iter().enumerate() {
            let unit = format!("{}/{}", self.phase(), self.units[index]);
            let prefix = format!("| `{unit}` |");
            let failed = self
                .checks
                .iter()
                .any(|((id, _), passed)| id == &task.id && !passed);
            let status = if failed {
                "failed"
            } else if self.passed(task) {
                "done"
            } else {
                "pending"
            };
            let row = format!(
                "{prefix} {} | {} | yes | {status} |",
                cell(&task.title),
                cell(&task.after.join(", "))
            );
            if text.lines().any(|line| line.starts_with(&prefix)) {
                text = text
                    .lines()
                    .map(|line| {
                        if line.starts_with(&prefix) {
                            row.as_str()
                        } else {
                            line
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n";
            } else {
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&row);
                text.push('\n');
            }
        }
        write(root, &relative, &text)
    }
}

fn label(text: &str) -> String {
    text.replace(['\n', '\r'], " ")
}

fn cell(text: &str) -> String {
    label(text).replace('|', "\\|")
}
