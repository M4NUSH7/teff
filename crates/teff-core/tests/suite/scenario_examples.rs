use std::fs;
use std::path::Path;

use teff_core::agents;
use teff_core::config::layers::{load_layers_trusted, LayerKind, Layered};
use teff_core::config::schema::{ConfigFile, Registry};
use teff_core::config::{self, Library, Settings, TeffHome};
use toml::Value;

fn text(value: &str) -> Value {
    Value::String(value.into())
}

fn list(values: &[&str]) -> Value {
    Value::Array(values.iter().map(|value| text(value)).collect())
}

struct Scenario {
    name: &'static str,
    expected: Vec<(&'static str, Value)>,
    forbidden: Vec<(&'static str, &'static str)>,
}

// [SOT:rel:scenarios] Each installed example passes the real layers and preserves its effective settings.
#[test]
fn scenario_examples_load() {
    let guards: Value = toml::from_str::<toml::Table>(
        "[[hooks]]\nevent = 'pre_tool'\nrun = 'git diff --check'\nfail_closed = true\n\n\
         [[hooks]]\nevent = 'pre_git'\nrun = 'git diff --check'\nfail_closed = true\n",
    )
    .unwrap()
    .remove("hooks")
    .unwrap();
    let scenarios = [
        Scenario {
            name: "solo-no-ci",
            expected: vec![
                ("workflow.review.when", text("per_task")),
                ("workflow.git.push", text("never")),
                ("workflow.ci.when", text("off")),
                ("judge.mode", text("auto")),
            ],
            forbidden: vec![],
        },
        Scenario {
            name: "gitlab-protected-main",
            expected: vec![
                ("workflow.repo.provider", text("gitlab")),
                ("workflow.git.ship", text("pr")),
                ("workflow.git.protect_default", Value::Boolean(true)),
                ("workflow.ci.provider", text("gitlab-ci")),
            ],
            forbidden: vec![],
        },
        Scenario {
            name: "monorepo-affected",
            expected: vec![
                ("workflow.checks.test_at_end", text("affected")),
                ("workflow.waves.tests", text("affected")),
                (
                    "workflow.checks.test",
                    text("cargo test ${affected.packages|cargo-p} --no-fail-fast"),
                ),
            ],
            forbidden: vec![],
        },
        Scenario {
            name: "overnight-standard",
            expected: vec![
                ("workflow.budget.session_usd", Value::Float(20.0)),
                ("workflow.ci.enforce", text("block")),
            ],
            forbidden: vec![],
        },
        Scenario {
            name: "regulated",
            expected: vec![
                ("judge.mode", text("off")),
                ("workflow.git.sign_commits", Value::Boolean(true)),
                ("hooks", guards.clone()),
                ("judge.consent.google", Value::Boolean(false)),
                ("judge.consent.jev", Value::Boolean(false)),
            ],
            forbidden: vec![
                ("judge.mode", "remote"),
                ("judge.consent.google", "true"),
                ("judge.consent.jev", "true"),
                ("workflow.git.sign_commits", "false"),
            ],
        },
        Scenario {
            name: "open-weight-rate-limited",
            expected: vec![
                ("subagents.max", Value::Integer(2)),
                ("memory.compile.every_turns", Value::Integer(0)),
                ("judge.mode", text("off")),
                (
                    "workflow.agents.orchestrator.models",
                    list(&["local/compact"]),
                ),
                ("workflow.agents.worker.models", list(&["local/compact"])),
                ("workflow.agents.reviewer.models", list(&["local/compact"])),
            ],
            forbidden: vec![],
        },
        Scenario {
            name: "offline",
            expected: vec![
                ("judge.mode", text("off")),
                ("workflow.repo.provider", text("none")),
                ("workflow.ci.provider", text("none")),
                ("workflow.git.push", text("never")),
                ("agent.orchestrator.network", text("off")),
                ("agent.worker.network", text("off")),
            ],
            forbidden: vec![],
        },
        Scenario {
            name: "bitbucket-jenkins",
            expected: vec![
                ("workflow.repo.provider", text("bitbucket")),
                ("workflow.ci.provider", text("jenkins")),
                ("workflow.ci.jenkins.url", text("https://ci.example.com")),
                ("workflow.ci.jenkins.job", text("team/project")),
                ("workflow.ci.jenkins.user_env", text("JENKINS_USER")),
                ("workflow.ci.jenkins.token_env", text("JENKINS_TOKEN")),
            ],
            forbidden: vec![],
        },
        Scenario {
            name: "docs-only",
            expected: vec![
                ("workflow.review.when", text("per_plan")),
                ("workflow.checks.typecheck", text("")),
                ("workflow.checks.test", text("")),
                ("workflow.checks.lint", text("")),
                ("workflow.checks.test_at_end", text("off")),
                (
                    "workflow.git.on_base",
                    list(&["feature", "fix", "refactor", "docs", "chore"]),
                ),
            ],
            forbidden: vec![],
        },
        Scenario {
            name: "custom-ci-command",
            expected: vec![
                ("workflow.ci.provider", text("command")),
                ("workflow.ci.command.run", text("./ci.sh ${git.head_sha}")),
                ("workflow.ci.when", text("per_wave")),
            ],
            forbidden: vec![],
        },
        Scenario {
            name: "github-actions-pr",
            expected: vec![
                ("workflow.repo.provider", text("github")),
                ("workflow.git.ship", text("pr")),
                ("workflow.ci.provider", text("github-actions")),
            ],
            forbidden: vec![],
        },
        Scenario {
            name: "team-shared-global-locks",
            expected: vec![
                ("workflow.git.protect_default", Value::Boolean(true)),
                ("workflow.review.when", text("per_wave")),
                ("workflow.vars.team", text("platform")),
                ("workflow.vars.project", text("service")),
                ("agent.implementor.write", list(&["src/**"])),
                ("agent.implementor.exec", list(&["cargo check*"])),
            ],
            forbidden: vec![("workflow.git.protect_default", "false")],
        },
    ];
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples/workflows");
    let mut folders: Vec<_> = fs::read_dir(&examples)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    folders.sort();
    let mut names: Vec<_> = scenarios.iter().map(|scenario| scenario.name).collect();
    names.sort();
    assert_eq!(
        folders, names,
        "the scenario list must match the shipped folders"
    );

    for scenario in scenarios {
        let source = examples.join(scenario.name);
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let global = temp.path().join("home");
        install(&source, &project.join(".teff"));
        install(&source.join("global"), &global);
        let home = TeffHome::at(&global);
        let layered =
            load_layers_trusted(&home, &project, &[], Registry::shared()).unwrap_or_else(|error| {
                panic!("{}:1:1: {error}", source.join("workflow.toml").display())
            });
        assert!(
            layered.warnings.is_empty(),
            "{}:1:1: {}",
            source.display(),
            layered.warnings.join("\n")
        );
        assert!(layered
            .layers
            .iter()
            .any(|layer| layer.kind == LayerKind::Builtin));
        assert!(layered
            .layers
            .iter()
            .any(|layer| layer.kind == LayerKind::Preset));
        assert!(layered
            .layers
            .iter()
            .any(|layer| layer.kind == LayerKind::Project));
        assert_eq!(
            layered
                .layers
                .iter()
                .any(|layer| layer.kind == LayerKind::Global),
            source.join("global").is_dir(),
            "{}: global layer presence",
            source.display(),
        );
        let mut settings = None;
        for (key, expected) in scenario.expected {
            let Some(path) = key.strip_prefix("agent.") else {
                assert_effective(&source, &layered, key, &expected);
                continue;
            };
            let settings = settings.get_or_insert_with(|| approved_settings(&home, &project));
            assert_eq!(agent_value(settings, path), expected, "{}: {key}", source.display());
        }
        for (key, value) in scenario.forbidden {
            let overrides = [(key.into(), value.into())];
            let error = load_layers_trusted(&home, &project, &overrides, Registry::shared())
                .expect_err("a global lock must reject a looser session value");
            let message = error.to_string();
            assert!(
                message.contains("locked in"),
                "{}: {message}",
                source.display()
            );
            assert!(message.contains(key), "{}: {message}", source.display());
            assert!(
                message.contains("workflow.toml:"),
                "{}: {message}",
                source.display()
            );
        }
        if scenario.name == "team-shared-global-locks" {
            // The lock does not cover agent files: an approved looser project file applies.
            let file = project.join(".teff/agents/implementor.implementor.toml");
            fs::write(file, "write = ['**']\nexec = ['*']\n").unwrap();
            let settings = approved_settings(&home, &project);
            assert_eq!(agent_value(&settings, "implementor.write"), list(&["**"]));
            assert_eq!(agent_value(&settings, "implementor.exec"), list(&["*"]));
        }
        if scenario.name == "regulated" {
            // Config hooks concatenate: a session hook cannot remove the global guards.
            let session_hook = "[{event = 'pre_tool', run = 'git diff --check', fail_closed = false}]";
            let overrides = [("hooks".to_string(), session_hook.to_string())];
            let layered = load_layers_trusted(&home, &project, &overrides, Registry::shared())
                .unwrap_or_else(|error| panic!("{}: {error}", source.display()));
            let (actual, _) = layered.get("hooks").expect("hooks stay set");
            let actual = actual.as_array().expect("hooks is a list");
            for guard in guards.as_array().unwrap() {
                assert!(
                    actual.contains(guard),
                    "{}: guard hook {guard} missing from {actual:?}",
                    source.display()
                );
            }
        }
    }
}

fn assert_effective(source: &Path, layered: &Layered, key: &str, expected: &Value) {
    let (actual, origin) = layered
        .get(key)
        .unwrap_or_else(|| panic!("{}:1:1: missing {key}", source.display()));
    assert_eq!(
        actual,
        expected,
        "{}:{}:{}: {key} from {}",
        source.display(),
        origin.line.unwrap_or(1),
        origin.col.unwrap_or(1),
        origin.describe(),
    );
}

/// The loaded settings of a project whose agent files are approved.
fn approved_settings(home: &TeffHome, project: &Path) -> Settings {
    let project = teff_store::project::discover(project).unwrap();
    let library = Library::open(home).unwrap();
    agents::trust::approve(&library, &project).unwrap();
    config::load_with_session(home, &project, &library, &project.root, &[])
        .unwrap()
        .0
}

/// One access value of a resolved agent, named `<agent>.<key>`.
fn agent_value(settings: &Settings, path: &str) -> Value {
    let (name, key) = path.split_once('.').unwrap();
    let access = agents::resolve(name, settings).unwrap().access;
    match key {
        "network" => Value::try_from(access.network),
        "write" => Value::try_from(access.write),
        "exec" => Value::try_from(access.exec),
        other => panic!("no agent value {other}"),
    }
    .unwrap()
}

fn install(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for name in ["workflow.toml", "config.toml"] {
        let path = source.join(name);
        if path.is_file() {
            validate_keys(&path);
            fs::copy(&path, destination.join(name)).unwrap();
        }
    }
    let files = source.join("agents");
    if files.is_dir() {
        let target = destination.join("agents");
        fs::create_dir_all(&target).unwrap();
        for entry in fs::read_dir(files).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
        }
    }
}

fn validate_keys(path: &Path) {
    let text = fs::read_to_string(path).unwrap();
    let doc = toml_edit::Document::parse(text.as_str()).unwrap_or_else(|error| {
        let offset = error.span().map_or(0, |span| span.start);
        fail_at(path, &text, offset, error.message());
    });
    let file = if path.file_name().unwrap() == "workflow.toml" {
        ConfigFile::Workflow
    } else {
        ConfigFile::Config
    };
    let prefix = if file == ConfigFile::Workflow {
        "workflow"
    } else {
        ""
    };
    check_table(path, &text, doc.as_table(), prefix, file);
}

fn check_table(
    path: &Path,
    text: &str,
    table: &dyn toml_edit::TableLike,
    prefix: &str,
    file: ConfigFile,
) {
    for (name, item) in table.iter() {
        let key = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}.{name}")
        };
        // `[agents.<role>] models` and `mcp` are spellings of the role lists, checked under those keys.
        let spelled = key.strip_prefix("workflow.agents.").and_then(|rest| rest.split_once('.'));
        let role_key = match spelled {
            Some((role, "models")) => Some(format!("workflow.roles.{role}")),
            Some((role, "mcp")) => Some(format!("workflow.mcp.{role}")),
            _ => None,
        };
        let is_agent_table = prefix == "workflow.agents" && item.is_table_like();
        let checked = role_key.as_deref().unwrap_or(&key);
        let known = is_agent_table || Registry::shared().all().iter().any(|row| {
            row.file == file && {
                let mut pattern = row.path.split('.');
                checked.split('.').all(|part| {
                    pattern
                        .next()
                        .is_some_and(|segment| segment == "*" || segment == part)
                })
            }
        });
        if !known {
            let offset = table
                .get_key_value(name)
                .and_then(|(key, _)| key.span())
                .map_or(0, |span| span.start);
            fail_at(path, text, offset, &format!("unknown key {key}"));
        }
        match item {
            toml_edit::Item::Table(inner) => check_table(path, text, inner, &key, file),
            toml_edit::Item::ArrayOfTables(entries) => {
                for entry in entries {
                    check_table(path, text, entry, &key, file);
                }
            }
            toml_edit::Item::Value(toml_edit::Value::InlineTable(inner)) => {
                check_table(path, text, inner, &key, file)
            }
            _ => {}
        }
    }
}

fn fail_at(path: &Path, text: &str, offset: usize, message: &str) -> ! {
    let before = &text[..offset];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    panic!("{}:{line}:{column}: {message}", path.display());
}

// [SOT:rel:regulated-locks] A project value looser than the regulated global locks is refused naming both files.
#[test]
fn regulated_global_locks_refuse_looser_project_choices() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/examples/workflows/regulated");
    for (file, text, key) in [
        ("config.toml", "[judge]\nmode = \"auto\"\n", "judge.mode"),
        (
            "workflow.toml",
            "version = 2\n\n[git]\nsign_commits = false\n",
            "workflow.git.sign_commits",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let global = temp.path().join("home");
        install(&source, &project.join(".teff"));
        install(&source.join("global"), &global);
        let written = project.join(".teff").join(file);
        fs::write(&written, text).unwrap();
        let home = TeffHome::at(&global);
        let error = load_layers_trusted(&home, &project, &[], Registry::shared())
            .expect_err("a looser project value must be refused");
        let message = error.to_string();
        assert!(message.contains("locked in"), "{key}: {message}");
        assert!(message.contains(key), "{key}: {message}");
        let global_file = fs::canonicalize(global.join("workflow.toml")).unwrap();
        assert!(
            message.contains(&global_file.display().to_string())
                || message.contains(&global.join("workflow.toml").display().to_string()),
            "{key}: {message}"
        );
        let project_file = fs::canonicalize(&written).unwrap();
        assert!(
            message.contains(&project_file.display().to_string())
                || message.contains(&written.display().to_string()),
            "{key}: {message}"
        );
    }
}
