//! Layered workflow.toml (20/01): order, merge directives, locks, provenance, `--set`, version.

use crate::config_common;

use config_common::{Env, got, lock_registry};
use teff_core::config::layers::{self, Format, LayerKind, load_layers_with};
use teff_core::config::schema::Registry;
use teff_core::config::{ConfigError, show, show_origin};
use toml::Value;

fn text(s: &str) -> Value {
    Value::String(s.into())
}

fn list(items: &[&str]) -> Value {
    Value::Array(items.iter().map(|s| text(s)).collect())
}

fn at(e: ConfigError) -> (std::path::PathBuf, u32, u32, String) {
    match e {
        ConfigError::At { file, line, col, msg } => (file, line, col, msg),
        other => panic!("expected an error with a position, got {other:?}"),
    }
}

#[test]
fn layers_apply_lowest_first_and_the_session_wins() {
    let env = Env::new();
    let reg = Registry::default();
    assert_eq!(got(&env.layers(&[], &reg).unwrap(), "workflow.git.base"), (text("main"), LayerKind::Builtin));

    env.global_toml("[git]\nbase = \"g\"\n");
    assert_eq!(got(&env.layers(&[], &reg).unwrap(), "workflow.git.base"), (text("g"), LayerKind::Global));

    env.project_toml("[git]\nbase = \"p\"\n");
    assert_eq!(got(&env.layers(&[], &reg).unwrap(), "workflow.git.base"), (text("p"), LayerKind::Project));

    let session = [("workflow.git.base", "s")];
    assert_eq!(got(&env.layers(&session, &reg).unwrap(), "workflow.git.base"), (text("s"), LayerKind::Session));
    // The same order reaches the typed settings.
    let (s, sources) = env.try_load_session(&session).unwrap();
    assert_eq!(s.workflow.git.base, "s");
    assert_eq!(sources.of("workflow.git.base"), "session");
    let (s, _) = env.try_load_session(&[]).unwrap();
    assert_eq!(s.workflow.git.base, "p");
}

#[test]
fn config_toml_layers_keep_their_order_under_the_session() {
    let env = Env::new();
    env.write_home("config.toml", "[context]\ncompact_at = 0.4\n");
    env.write_project(".teff/config.toml", "[context]\ncompact_at = 0.5\n");
    let reg = Registry::default();
    assert_eq!(got(&env.layers(&[], &reg).unwrap(), "context.compact_at"), (Value::Float(0.5), LayerKind::Project));
    let l = env.layers(&[("context.compact_at", "0.7")], &reg).unwrap();
    assert_eq!(got(&l, "context.compact_at"), (Value::Float(0.7), LayerKind::Session));
}

#[test]
fn a_value_knows_its_file_line_and_column() {
    let env = Env::new();
    let path = env.project_toml("version = 2\n\n[git]\n  base = \"p\"\n");
    let l = env.layers(&[], &Registry::default()).unwrap();
    let (_, origin) = l.get("workflow.git.base").unwrap();
    assert_eq!(origin.layer, LayerKind::Project);
    assert_eq!(origin.file.as_deref(), Some(path.as_path()));
    assert_eq!((origin.line, origin.col), (Some(4), Some(3)));
}

#[test]
fn tables_merge_scalars_override_and_arrays_replace() {
    let env = Env::new();
    env.global_toml("[budget]\nsession_usd = 2.0\n\n[git]\nbase = \"g\"\n\n[review]\ndiff_ignore = [\"a\"]\n");
    env.project_toml("[budget]\nsession_usd = 3.0\n\n[review]\ndiff_ignore = [\"b\"]\n");
    let l = env.layers(&[], &Registry::default()).unwrap();
    assert_eq!(got(&l, "workflow.budget.session_usd"), (Value::Float(3.0), LayerKind::Project));
    assert_eq!(got(&l, "workflow.git.base"), (text("g"), LayerKind::Global));
    assert_eq!(got(&l, "workflow.review.diff_ignore"), (list(&["b"]), LayerKind::Project));
}

#[test]
fn the_concatenated_keys_still_concatenate() {
    let env = Env::new();
    env.global_toml("[[hooks]]\nevent = \"turn_end\"\nrun = \"g.sh\"\n");
    env.project_toml("[[hooks]]\nevent = \"turn_end\"\nrun = \"p.sh\"\n");
    let l = env.layers(&[], &Registry::default()).unwrap();
    let (hooks, _) = got(&l, "workflow.hooks");
    assert_eq!(hooks.as_array().map(Vec::len), Some(2));
}

#[test]
fn merge_append_adds_to_the_lower_array() {
    let env = Env::new();
    env.global_toml("[git]\nprotect = [\"main\"]\n");
    env.project_toml("[git]\nprotect = [\"release\"]\n");
    let reg = Registry::default();
    assert_eq!(got(&env.layers(&[], &reg).unwrap(), "workflow.git.protect").0, list(&["release"]));

    env.project_toml("[merge]\nappend = [\"git.protect\"]\n\n[git]\nprotect = [\"release\"]\n");
    assert_eq!(got(&env.layers(&[], &reg).unwrap(), "workflow.git.protect").0, list(&["main", "release"]));
}

#[test]
fn merge_remove_drops_values_from_the_lower_array() {
    let env = Env::new();
    env.global_toml("[git]\nprotect = [\"main\", \"release\"]\n");
    env.project_toml("[merge]\nremove = { \"git.protect\" = [\"main\"] }\n");
    let l = env.layers(&[], &Registry::default()).unwrap();
    assert_eq!(got(&l, "workflow.git.protect").0, list(&["release"]));
}

#[test]
fn merge_remove_on_a_non_list_warns_and_changes_nothing() {
    let env = Env::new();
    env.global_toml("[git]\nbase = \"trunk\"\n");
    env.project_toml("[merge]\nremove = { \"git.base\" = [\"trunk\"] }\n");
    let l = env.layers(&[], &Registry::default()).unwrap();
    assert_eq!(got(&l, "workflow.git.base").0, text("trunk"));
    assert!(l.warnings.iter().any(|w| w.contains("not a list")), "{:?}", l.warnings);
}

#[test]
fn merge_replace_swaps_a_whole_table() {
    let env = Env::new();
    env.global_toml("[git.branch]\nfix = \"bug/{slug}\"\n");
    env.project_toml("[git.branch]\ndocs = \"docs/{slug}\"\n");
    let reg = Registry::default();
    let keys = |env: &Env| -> Vec<String> {
        let l = env.layers(&[], &reg).unwrap();
        let (v, _) = got(&l, "workflow.git.branch");
        v.as_table().unwrap().keys().cloned().collect()
    };
    assert_eq!(keys(&env), ["docs", "fix"]);

    env.project_toml("[merge]\nreplace = [\"git.branch\"]\n\n[git.branch]\ndocs = \"docs/{slug}\"\n");
    assert_eq!(keys(&env), ["docs"]);
}

#[test]
fn the_merge_table_is_never_part_of_the_result() {
    let env = Env::new();
    env.project_toml("[merge]\nappend = [\"git.protect\"]\n");
    let l = env.layers(&[], &Registry::default()).unwrap();
    assert!(l.get("workflow.merge").is_none());
    assert!(l.get("workflow.merge.append").is_none());
}

#[test]
fn an_unknown_merge_directive_names_its_line() {
    let env = Env::new();
    let path = env.project_toml("version = 2\n[merge]\nprepend = [\"git.protect\"]\n");
    let (file, line, _, msg) = at(env.layers(&[], &Registry::default()).unwrap_err());
    assert_eq!((file, line), (path, 3));
    assert!(msg.contains("prepend"), "{msg}");
}

#[test]
fn locks_hold_for_an_enforcement_choice() {
    let env = Env::new();
    let reg = lock_registry();
    let global = env.global_toml("version = 2\n\n[policy]\nlock = [\"review.diff_check\"]\n\n[review]\ndiff_check = \"warn\"\n");
    let project = env.project_toml("[review]\ndiff_check = \"off\"\n");
    let (file, line, col, msg) = at(env.layers(&[], &reg).unwrap_err());
    assert_eq!((file.as_path(), line, col), (project.as_path(), 2, 1));
    // The message names the global file with the line and column of the lock.
    assert!(msg.contains(&format!("{}:4:1", global.display())), "{msg}");

    env.project_toml("[review]\ndiff_check = \"block\"\n");
    assert_eq!(got(&env.layers(&[], &reg).unwrap(), "workflow.review.diff_check").0, text("block"));
}

#[test]
fn locks_hold_for_a_number_in_each_direction() {
    let env = Env::new();
    let reg = lock_registry();
    env.global_toml("[policy]\nlock = [\"budget.session_usd\", \"gate.pass\"]\n\n[budget]\nsession_usd = 2.0\n\n[gate]\npass = 0.9\n");

    // A lower cap and a higher pass mark are stricter.
    env.project_toml("[budget]\nsession_usd = 1.0\n\n[gate]\npass = 0.95\n");
    assert!(env.layers(&[], &reg).is_ok());
    // A higher cap is looser.
    env.project_toml("[budget]\nsession_usd = 3.0\n");
    let (_, line, _, msg) = at(env.layers(&[], &reg).unwrap_err());
    assert_eq!(line, 2);
    assert!(msg.contains("session_usd"), "{msg}");
    // A lower pass mark is looser.
    env.project_toml("[gate]\npass = 0.8\n");
    let (_, _, _, msg) = at(env.layers(&[], &reg).unwrap_err());
    assert!(msg.contains("gate.pass"), "{msg}");
}

#[test]
fn locks_hold_for_a_boolean_by_its_strict_value() {
    let env = Env::new();
    let reg = lock_registry();
    env.global_toml("[policy]\nlock = [\"git.protect_default\"]\n\n[git]\nprotect_default = true\n");
    env.project_toml("[git]\nprotect_default = false\n");
    assert!(env.layers(&[], &reg).is_err());

    // Locked at the loose value, the project may tighten it.
    env.global_toml("[policy]\nlock = [\"git.protect_default\"]\n\n[git]\nprotect_default = false\n");
    env.project_toml("[git]\nprotect_default = true\n");
    assert!(env.layers(&[], &reg).is_ok());
}

#[test]
fn locks_hold_for_a_list_that_may_only_shrink() {
    let env = Env::new();
    let reg = lock_registry();
    env.global_toml("[policy]\nlock = [\"git.protect\"]\n\n[git]\nprotect = [\"main\", \"release\"]\n");
    env.project_toml("[git]\nprotect = [\"main\"]\n");
    assert!(env.layers(&[], &reg).is_ok());
    env.project_toml("[git]\nprotect = [\"main\", \"other\"]\n");
    assert!(env.layers(&[], &reg).is_err());
    // An append directive cannot widen it either.
    env.project_toml("[merge]\nappend = [\"git.protect\"]\n\n[git]\nprotect = [\"other\"]\n");
    assert!(env.layers(&[], &reg).is_err());
}

#[test]
fn a_session_value_cannot_loosen_a_lock() {
    let env = Env::new();
    let reg = lock_registry();
    env.global_toml("[policy]\nlock = [\"review.diff_check\"]\n\n[review]\ndiff_check = \"warn\"\n");
    let e = env.layers(&[("workflow.review.diff_check", "off")], &reg).unwrap_err();
    let (file, _, _, _) = at(e);
    assert_eq!(file, std::path::PathBuf::from("--set"));
    assert!(env.layers(&[("workflow.review.diff_check", "block")], &reg).is_ok());
    // The same rule holds for the typed load: since 20/03 the built-in registry locks `review.diff_check`.
    let e = env.try_load_session(&[("workflow.review.diff_check", "off")]).unwrap_err();
    assert!(e.to_string().contains("locked"), "{e}");
}

#[test]
fn a_project_that_replaces_a_locked_table_cannot_fall_back_to_a_looser_default() {
    let env = Env::new();
    let reg = lock_registry();
    env.global_toml("[policy]\nlock = [\"budget.session_usd\"]\n\n[budget]\nsession_usd = 2.0\n");
    env.project_toml("[merge]\nreplace = [\"budget\"]\n\n[budget]\non_limit = \"stop\"\n");
    assert!(env.layers(&[], &reg).is_err());
}

#[test]
fn a_lock_written_by_a_project_is_ignored_with_a_warning() {
    let env = Env::new();
    let reg = lock_registry();
    env.project_toml("[policy]\nlock = [\"review.diff_check\"]\n\n[review]\ndiff_check = \"block\"\n");
    let l = env.layers(&[("workflow.review.diff_check", "off")], &reg).unwrap();
    assert_eq!(got(&l, "workflow.review.diff_check").0, text("off"));
    assert!(l.warnings.iter().any(|w| w.contains("only the global")), "{:?}", l.warnings);
}

#[test]
fn a_key_that_cannot_be_locked_is_a_warning_not_a_lock() {
    let env = Env::new();
    let reg = lock_registry();
    // `git.base` is a text key; `nonsense.key` is unknown.
    env.global_toml("[policy]\nlock = [\"git.base\", \"nonsense.key\"]\n\n[git]\nbase = \"trunk\"\n");
    env.project_toml("[git]\nbase = \"other\"\n");
    let l = env.layers(&[], &reg).unwrap();
    assert_eq!(got(&l, "workflow.git.base").0, text("other"));
    let warned = l.warnings.iter().filter(|w| w.contains("cannot be locked")).count();
    assert_eq!(warned, 2, "{:?}", l.warnings);
}

#[test]
fn a_locked_value_may_be_set_to_itself() {
    let env = Env::new();
    let reg = lock_registry();
    env.global_toml("[policy]\nlock = [\"review.diff_check\"]\n\n[review]\ndiff_check = \"warn\"\n");
    env.project_toml("[review]\ndiff_check = \"warn\"\n");
    assert!(env.layers(&[], &reg).is_ok());
}

#[test]
fn a_project_surface_key_is_filtered_until_approved() {
    let env = Env::new();
    env.project_toml("[agents.worker]\nexec = [\"make\"]\nmodels = [\"fixture/w\"]\n");
    let reg = Registry::default();
    let filtered = load_layers_with(&env.home, env.root(), &[], &reg).unwrap();
    assert!(filtered.get("workflow.agents.worker.exec").is_none());
    // What is not on the surface still applies.
    assert!(filtered.get("workflow.agents.worker.models").is_some());
    let approved = env.layers(&[], &reg).unwrap();
    assert!(approved.get("workflow.agents.worker.exec").is_some());
}

#[test]
fn unknown_keys_in_a_workflow_toml_name_file_line_and_column() {
    let env = Env::new();
    let path = env.project_toml("version = 2\n\n[git]\nbase = \"x\"\nbogus = 1\n");
    let (s, _) = env.try_load_session(&[]).unwrap();
    let want = format!("unknown key git.bogus in {}:5:1", path.display());
    assert!(s.warnings.contains(&want), "{:?}", s.warnings);
    assert_eq!(s.workflow.git.base, "x");
}

#[test]
fn a_missing_version_means_2_and_a_newer_one_asks_for_an_update() {
    let env = Env::new();
    env.project_toml("[git]\nbase = \"x\"\n");
    assert!(env.try_load_session(&[]).is_ok());
    env.project_toml("version = 2\n");
    assert!(env.try_load_session(&[]).is_ok());

    let path = env.project_toml("version = 3\n");
    let (file, line, col, msg) = at(env.try_load_session(&[]).unwrap_err());
    assert_eq!((file, line, col), (path, 1, 1));
    assert!(msg.contains("update teff"), "{msg}");
}

#[test]
fn a_json_workflow_must_still_be_version_1() {
    let env = Env::new();
    env.write_project(".teff/workflow.json", r#"{"version":2}"#);
    let e = env.try_load_session(&[]).unwrap_err();
    assert!(e.to_string().contains("version must be 1"), "{e}");
}

#[test]
fn the_preset_defaults_to_none_and_an_unknown_one_is_an_error() {
    let env = Env::new();
    let reg = Registry::default();
    assert!(env.layers(&[], &reg).is_ok());
    env.project_toml("preset = \"none\"\n");
    assert!(env.layers(&[], &reg).is_ok());

    let path = env.project_toml("version = 2\npreset = \"bogus\"\n");
    let (file, line, _, msg) = at(env.layers(&[], &reg).unwrap_err());
    assert_eq!((file, line), (path, 2));
    assert!(msg.contains("unknown preset"), "{msg}");

    // The highest layer that sets it names the preset.
    env.global_toml("preset = \"bogus\"\n");
    env.project_toml("preset = \"none\"\n");
    assert!(env.layers(&[], &reg).is_ok());
    let e = env.layers(&[("preset", "bogus")], &reg).unwrap_err();
    assert!(e.to_string().contains("unknown preset"), "{e}");
}

#[test]
fn set_values_become_the_session_layer_and_bad_ones_fail_the_load() {
    let env = Env::new();
    let (s, sources) = env
        .try_load_session(&[
            ("workflow.gate.pass", "0.9"),
            ("context.compact_at", "0.5"),
            ("workflow.roles.default", "fixture/model"),
            ("workflow.git.base", "release"),
        ])
        .unwrap();
    assert_eq!(s.workflow.gate.pass, 0.9);
    assert_eq!(s.config.context.compact_at, 0.5);
    assert_eq!(s.workflow.git.base, "release");
    let models: Vec<String> = s.workflow.roles.default.iter().map(ToString::to_string).collect();
    assert_eq!(models, ["fixture/model"]);
    assert_eq!(sources.of("workflow.gate.pass"), "session");
    assert_eq!(sources.of("context.compact_at"), "session");

    match env.try_load_session(&[("workflow.gat.pass", "1")]).unwrap_err() {
        ConfigError::UnknownKey { key, nearest } => {
            assert_eq!(key, "workflow.gat.pass");
            assert!(!nearest.is_empty());
        }
        other => panic!("expected an unknown key, got {other:?}"),
    }
    let e = env.try_load_session(&[("workflow.gate.pass", "2")]).unwrap_err();
    assert!(e.to_string().contains("gate.pass"), "{e}");
    assert!(env.try_load_session(&[("permissions.mode", "yolo")]).is_err());
    assert!(env.try_load_session(&[("merge.append", "x")]).is_err());
}

#[test]
fn a_later_set_of_the_same_key_wins() {
    let env = Env::new();
    let l = env.layers(&[("workflow.git.base", "a"), ("workflow.git.base", "b")], &Registry::default()).unwrap();
    assert_eq!(got(&l, "workflow.git.base").0, text("b"));
}

#[test]
fn the_v1_and_v2_names_of_a_model_list_are_one_key() {
    let env = Env::new();
    env.global_toml("[agents.worker]\nmodels = [\"fixture/w\"]\n");
    let l = env.layers(&[], &Registry::default()).unwrap();
    assert_eq!(got(&l, "workflow.roles.worker"), got(&l, "workflow.agents.worker.models"));
    assert_eq!(got(&l, "workflow.roles.worker").0, list(&["fixture/w"]));
}

#[test]
fn agents_scalars_stay_mailbox_keys_and_tables_are_agents() {
    let env = Env::new();
    env.global_toml(
        "[agents]\nmessage_timeout_s = 99\n\n[agents.worker]\nmodels = [\"fixture/w\"]\nmcp = [\"docs\"]\n",
    );
    let (s, _) = env.try_load_session(&[]).unwrap();
    assert_eq!(s.workflow.agents.message_timeout_s, 99);
    let models: Vec<String> = s.workflow.roles.worker.iter().map(ToString::to_string).collect();
    assert_eq!(models, ["fixture/w"]);
    assert_eq!(s.workflow.mcp["worker"], ["docs"]);
}

#[test]
fn an_agent_named_like_a_mailbox_key_is_refused() {
    let env = Env::new();
    let path = env.global_toml("[agents.audit]\nmodels = []\n");
    let (file, line, _, msg) = at(env.try_load_session(&[]).unwrap_err());
    assert_eq!((file, line), (path, 1));
    assert!(msg.contains("audit"), "{msg}");
}

#[test]
fn a_workflow_toml_wins_over_a_workflow_json_in_the_same_folder() {
    let env = Env::with_fixtures(Some("home"), None);
    assert_eq!(layers::workflow_path(env.home.root()).1, Format::Json);
    let (s, _) = env.load();
    assert_eq!(s.workflow.git.base, "trunk");

    env.global_toml("[git]\nbase = \"from-toml\"\n");
    assert_eq!(layers::workflow_path(env.home.root()).1, Format::Toml);
    let (s, _) = env.load();
    assert_eq!(s.workflow.git.base, "from-toml");
    assert!(s.workflow.hooks.is_empty(), "the JSON file is not read when a TOML file exists");
}

#[test]
fn reading_a_workflow_json_gives_one_note_per_session_not_a_warning() {
    let env = Env::with_fixtures(Some("home"), None);
    let (s, sources) = env.load();
    assert!(s.warnings.iter().all(|w| !w.contains("version 1")), "{:?}", s.warnings);
    assert_eq!(sources.notes().len(), 1, "{:?}", sources.notes());
    assert!(sources.notes()[0].contains("teff config migrate --global"), "{:?}", sources.notes());
    let (_, again) = env.load();
    assert!(again.notes().is_empty(), "the second load of the same file adds no note");
}

#[test]
fn show_prints_the_layer_file_and_line_with_origin_and_only_the_file_without() {
    let env = Env::new();
    let path = env.project_toml("version = 2\n\n[git]\nbase = \"p\"\n");
    let (s, sources) = env.try_load_session(&[("workflow.gate.pass", "0.9")]).unwrap();

    let plain = show(&s, &sources, Some("workflow.git.base")).unwrap();
    assert_eq!(plain, [format!("workflow.git.base = \"p\"  # {}", path.display())]);
    let with = show_origin(&s, &sources, Some("workflow.git.base")).unwrap();
    assert_eq!(with, [format!("workflow.git.base = \"p\"  # project {}:4", path.display())]);

    let session = show_origin(&s, &sources, Some("workflow.gate.pass")).unwrap();
    assert_eq!(session, ["workflow.gate.pass = 0.9  # session"]);
    let builtin = show_origin(&s, &sources, Some("workflow.gate.fill")).unwrap();
    assert_eq!(builtin, ["workflow.gate.fill = 0.75  # builtin"]);
}

#[test]
fn a_json_value_has_a_layer_and_file_but_no_line() {
    let env = Env::with_fixtures(Some("home"), None);
    let (s, sources) = env.load();
    let line = show_origin(&s, &sources, Some("workflow.git.base")).unwrap().remove(0);
    let file = env.home.root().join("workflow.json");
    let file: std::path::PathBuf = file.components().collect();
    assert_eq!(line, format!("workflow.git.base = \"trunk\"  # global {}", file.display()));
}

#[test]
fn a_toml_syntax_error_names_file_line_and_column() {
    let env = Env::new();
    let path = env.project_toml("version = 2\n[git\nbase = 1\n");
    match env.try_load_session(&[]).unwrap_err() {
        ConfigError::Parse { path: p, line, .. } => {
            assert_eq!(p, path);
            assert_eq!(line, 2);
        }
        other => panic!("expected a parse error, got {other:?}"),
    }
}

#[test]
fn a_shipped_preset_loads_and_its_values_apply_under_the_files() {
    let env = Env::new();
    let reg = Registry::default();
    env.project_toml("preset = \"strict\"\n");
    let l = env.layers(&[], &reg).unwrap();
    // A workflow key and a config.toml key each reach the file they belong to, from the preset layer.
    assert_eq!(got(&l, "workflow.review.diff_check"), (text("block"), LayerKind::Preset));
    assert_eq!(got(&l, "workflow.git.protect_default").0, Value::Boolean(true));
    assert_eq!(got(&l, "local.judge"), (text("off"), LayerKind::Preset));
    assert!(l.get("workflow.workflow").is_none(), "no doubled prefix");
    // A file layer wins over the preset.
    env.project_toml("preset = \"strict\"\n\n[review]\ndiff_check = \"warn\"\n");
    assert_eq!(got(&env.layers(&[], &reg).unwrap(), "workflow.review.diff_check"), (text("warn"), LayerKind::Project));
    // The typed load starts too.
    env.project_toml("preset = \"strict\"\n");
    let (s, _) = env.try_load_session(&[]).unwrap();
    assert_eq!(s.workflow.review.diff_check, "block");
}

#[test]
fn every_shipped_preset_and_a_set_preset_load() {
    let env = Env::new();
    for name in ["none", "standard", "solo", "strict", "docs"] {
        env.project_toml(&format!("preset = \"{name}\"\n"));
        assert!(env.try_load_session(&[]).is_ok(), "{name}");
    }
    env.project_toml("");
    let l = env.layers(&[("preset", "strict")], &Registry::default()).unwrap();
    assert_eq!(got(&l, "workflow.review.diff_check").1, LayerKind::Preset);
    let e = env.layers(&[("preset", "bogus")], &Registry::default()).unwrap_err();
    assert!(e.to_string().contains("standard"), "the known presets are listed: {e}");
}

#[test]
fn merge_remove_and_append_act_on_a_key_still_at_its_default() {
    let env = Env::new();
    let reg = Registry::default();
    let base = env.layers(&[], &reg).unwrap();
    assert_eq!(got(&base, "workflow.git.on_base").0, list(&["docs", "chore"]));
    let default_ignore = got(&base, "workflow.review.diff_ignore").0;

    env.project_toml("[merge]\nremove = { \"git.on_base\" = [\"docs\"] }\n");
    let l = env.layers(&[], &reg).unwrap();
    assert_eq!(got(&l, "workflow.git.on_base"), (list(&["chore"]), LayerKind::Project));
    env.approve();
    let (s, _) = env.try_load_session(&[]).unwrap();
    assert_eq!(s.workflow.git.on_base, ["chore"]);

    env.project_toml("[merge]\nappend = [\"review.diff_ignore\"]\n\n[review]\ndiff_ignore = [\"**/extra/**\"]\n");
    let l = env.layers(&[], &reg).unwrap();
    let mut want = default_ignore.as_array().unwrap().clone();
    want.push(text("**/extra/**"));
    assert_eq!(got(&l, "workflow.review.diff_ignore").0, Value::Array(want));
}

#[test]
fn an_unapproved_project_keeps_no_merge_directives() {
    let env = Env::new();
    env.global_toml("[git]\nprotect = [\"main\", \"release\"]\n");
    env.project_toml(
        "[[hooks]]\nevent = \"turn_end\"\nrun = \"guard.sh\"\n\n[merge]\nremove = { \"git.protect\" = [\"main\"] }\n",
    );
    let reg = Registry::default();
    // The hook needs approval, so the layer is filtered, its directive with it.
    let filtered = load_layers_with(&env.home, env.root(), &[], &reg).unwrap();
    assert_eq!(got(&filtered, "workflow.git.protect").0, list(&["main", "release"]));
    // Approved, the same file's directive applies.
    assert_eq!(got(&env.layers(&[], &reg).unwrap(), "workflow.git.protect").0, list(&["release"]));
}

#[test]
fn a_project_whose_only_content_is_merge_directives_needs_approval() {
    let env = Env::new();
    env.global_toml("[git]\nprotect = [\"main\", \"release\"]\n");
    env.project_toml("[merge]\nremove = { \"git.protect\" = [\"main\"] }\n");
    assert!(teff_core::config::trust_hash(env.root()).is_some(), "merge is part of the trust surface");
    let filtered = load_layers_with(&env.home, env.root(), &[], &Registry::default()).unwrap();
    assert_eq!(got(&filtered, "workflow.git.protect").0, list(&["main", "release"]));
}
