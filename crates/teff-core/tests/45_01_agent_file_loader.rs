//! One agent file `{prefix}.{name}.toml`: file name rules, accepted keys, defaults, folders and duplicates.

use std::path::{Path, PathBuf};

use teff_core::agents::files::{AGENT_FILE_KEYS, AgentFile, AgentFileError, AgentScope, check_unique, load_dir, parse_file};
use teff_core::agents::{Base, ReturnShape, builtin};

const PREFIXES: [&str; 6] = ["orchestrator", "implementor", "worker", "explore", "reviewer", "utility"];

fn parse(file: &str, text: &str) -> Result<AgentFile, AgentFileError> {
    parse_file(&PathBuf::from("agents").join(file), text, AgentScope::Project)
}

fn refused(file: &str, text: &str) -> String {
    match parse(file, text) {
        Ok(parsed) => panic!("{file} parsed but should be refused: {parsed:?}"),
        Err(e) => e.to_string(),
    }
}

fn accepted(file: &str, text: &str) -> AgentFile {
    parse(file, text).unwrap_or_else(|e| panic!("{file} was refused: {e}"))
}

/// A line that sets `key` to a value of the right type.
fn sample(key: &str) -> &'static str {
    match key {
        "description" => "description = \"finds things\"",
        "models" => "models = [\"openrouter/some-model\"]",
        "effort" => "effort = \"low\"",
        "skills" => "skills = [\"tidy\"]",
        "tools" => "tools = [\"read\"]",
        "read" => "read = [\"src/**\"]",
        "write" => "write = [\"docs/**\"]",
        "exec" => "exec = [\"cargo test\"]",
        "network" => "network = \"ask\"",
        "mcp" => "mcp = [\"files\"]",
        "max_turns" => "max_turns = 3",
        "budget_usd" => "budget_usd = 1.5",
        "budget_tokens" => "budget_tokens = 1000",
        "deviation" => "deviation = { stop_after = 2 }",
        "prompt" => "prompt = \"Be brief.\"",
        "prompt_file" => "prompt_file = \"prompts/brief.md\"",
        "returns" => "returns = \"text\"",
        "slash" => "slash = true",
        "spawnable" => "spawnable = false",
        "may_spawn" => "may_spawn = [\"explore\"]",
        "id_prefix" => "id_prefix = \"f\"",
        other => panic!("no sample for `{other}`"),
    }
}

fn lines(keys: &[&str]) -> String {
    keys.iter().map(|k| format!("{}\n", sample(k))).collect()
}

fn scratch_dir(tag: &str) -> tempfile::TempDir {
    tempfile::Builder::new().prefix(tag).tempdir().expect("tempdir")
}

fn write(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).expect("write file");
}

#[test]
fn a_file_name_gives_prefix_and_name() {
    let file = accepted("explore.scout.toml", "description = \"finds things\"\n");
    assert_eq!(file.base, Base::Explore);
    assert_eq!(file.name, "scout");
    assert_eq!(file.scope, AgentScope::Project);
    assert!(file.path.ends_with("explore.scout.toml"));
    assert_eq!(file.def.description.as_deref(), Some("finds things"));
    for bad in ["scout.toml", "cook.scout.toml"] {
        let text = refused(bad, "");
        assert!(text.contains(bad), "{text}");
        assert!(text.contains("file name must be <prefix>.<name>.toml"), "{text}");
        assert!(text.contains("orchestrator, implementor, worker, explore, reviewer, utility"), "{text}");
    }
}

#[test]
fn a_name_outside_the_pattern_is_refused() {
    let long = format!("explore.{}.toml", "a".repeat(33));
    for bad in ["explore.Scout.toml", "explore.s.toml", long.as_str()] {
        let text = refused(bad, "");
        assert!(text.contains("must match [a-z][a-z0-9-]{1,31}"), "{bad}: {text}");
    }
    accepted(&format!("explore.{}.toml", "a".repeat(32)), "");
    accepted("explore.ab.toml", "");
    accepted("explore.a-b-9.toml", "");
}

#[test]
fn a_built_in_name_needs_its_own_prefix() {
    let own = accepted("worker.worker.toml", "");
    assert_eq!((own.base, own.name.as_str()), (Base::Worker, "worker"));
    let text = refused("explore.worker.toml", "");
    assert!(text.contains("built-in worker"), "{text}");
    assert!(text.contains("use the prefix `worker` or pick another name"), "{text}");
    for prefix in PREFIXES {
        accepted(&format!("{prefix}.{prefix}.toml"), "");
    }
}

#[test]
fn a_command_name_is_refused() {
    let text = refused("explore.model.toml", "");
    assert!(text.contains("command name"), "{text}");
    assert!(text.contains("`model` is a command name; rename the file"), "{text}");
    assert!(text.contains("explore.model.toml"), "{text}");
}

#[test]
fn every_listed_key_is_accepted() {
    let with_text = lines(&[
        "description", "models", "effort", "skills", "tools", "read", "write", "exec", "network", "mcp", "max_turns", "budget_usd",
        "budget_tokens", "deviation", "prompt", "returns", "slash", "spawnable",
    ]);
    let def = accepted("worker.all-keys.toml", &with_text).def;
    assert_eq!(def.description.as_deref(), Some("finds things"));
    assert_eq!(def.models.as_ref().map(Vec::len), Some(1));
    assert_eq!(def.effort.as_deref(), Some("low"));
    assert_eq!(def.skills, Some(vec!["tidy".to_string()]));
    assert_eq!(def.tools, Some(vec!["read".to_string()]));
    assert_eq!(def.read, Some(vec!["src/**".to_string()]));
    assert_eq!(def.write, Some(vec!["docs/**".to_string()]));
    assert_eq!(def.exec, Some(vec!["cargo test".to_string()]));
    assert!(def.network.is_some());
    assert_eq!(def.mcp, Some(vec!["files".to_string()]));
    assert_eq!(def.max_turns, Some(3));
    assert_eq!(def.budget_usd, Some(1.5));
    assert_eq!(def.budget_tokens, Some(1000));
    assert_eq!(def.deviation.and_then(|d| d.stop_after), Some(2));
    assert_eq!(def.prompt_text.as_deref(), Some("Be brief."));
    assert_eq!(def.prompt, None);
    assert_eq!(def.returns, Some(ReturnShape::Text));
    assert_eq!(def.slash, Some(true));
    assert_eq!(def.spawnable, Some(false));
    let with_path = lines(&["prompt_file"]);
    let def = accepted("worker.all-keys.toml", &with_path).def;
    assert_eq!(def.prompt.as_deref(), Some("prompts/brief.md"));
    assert_eq!(def.prompt_text, None);
}

#[test]
fn base_and_other_unknown_keys_are_refused_with_the_line() {
    for key in ["base = \"worker\"", "may_spawn = [\"x\"]", "id_prefix = \"x\"", "colour = \"red\""] {
        let text = refused("explore.scout.toml", &format!("description = \"d\"\neffort = \"low\"\n{key}\n"));
        assert!(text.contains("line 3"), "{key}: {text}");
        assert!(text.contains("explore.scout.toml"), "{key}: {text}");
        for accepted_key in ["description", "prompt_file", "returns", "spawnable"] {
            assert!(text.contains(accepted_key), "{key}: the accepted keys are not listed: {text}");
        }
    }
}

#[test]
fn prompt_and_prompt_file_exclude_each_other() {
    let text = refused("explore.scout.toml", "prompt = \"a\"\nprompt_file = \"b.md\"\n");
    assert!(text.ends_with(": use either prompt or prompt_file, not both"), "{text}");
    assert!(text.contains("explore.scout.toml"), "{text}");
    accepted("explore.scout.toml", "prompt = \"a\"\n");
    accepted("explore.scout.toml", "prompt_file = \"b.md\"\n");
}

#[test]
fn returns_slash_spawnable_default_by_prefix() {
    let expected = [
        ("orchestrator", ReturnShape::Text),
        ("implementor", ReturnShape::Record),
        ("worker", ReturnShape::Record),
        ("explore", ReturnShape::Ranges),
        ("reviewer", ReturnShape::Verdict),
        ("utility", ReturnShape::Text),
    ];
    for (prefix, shape) in expected {
        let file = accepted(&format!("{prefix}.custom-one.toml"), "");
        assert_eq!(file.def.returns, Some(shape), "{prefix}");
        assert_eq!(file.def.slash, Some(false), "{prefix}");
        assert_eq!(file.def.spawnable, Some(true), "{prefix}");
        let built_in = builtin(prefix).expect("a built-in agent");
        assert_eq!((built_in.returns, built_in.slash, built_in.spawnable), (shape, false, true), "{prefix}");
    }
}

#[test]
fn a_bad_returns_value_names_the_accepted_ones() {
    let text = refused("explore.scout.toml", "returns = \"json\"\n");
    for accepted_value in ["ranges", "verdict", "record", "text"] {
        assert!(text.contains(accepted_value), "{text}");
    }
    assert!(text.contains("explore.scout.toml"), "{text}");
    for shape in ["ranges", "verdict", "record", "text"] {
        accepted("explore.scout.toml", &format!("returns = \"{shape}\"\n"));
    }
}

#[test]
fn load_dir_keeps_good_files_and_reports_bad_ones() {
    let dir = scratch_dir("agents-load");
    write(dir.path(), "explore.scout.toml", "description = \"finds things\"\n");
    write(dir.path(), "worker.broken.toml", "base = \"worker\"\n");
    write(dir.path(), "notes.txt", "not an agent file");
    let (files, errors) = load_dir(dir.path(), AgentScope::Global);
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0].name, "scout");
    assert_eq!(files[0].scope, AgentScope::Global);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].to_string().contains("worker.broken.toml"), "{}", errors[0]);
    let (files, errors) = load_dir(&dir.path().join("missing"), AgentScope::Project);
    assert!(files.is_empty() && errors.is_empty());
}

#[test]
fn the_key_table_matches_the_accepted_keys() {
    assert_eq!(AGENT_FILE_KEYS.len(), 21);
    for (key, doc) in AGENT_FILE_KEYS {
        assert!(!doc.trim().is_empty(), "`{key}` has no doc");
        assert!(!doc.contains('\n'), "`{key}` doc is not one line");
        accepted("worker.table-one.toml", &lines(&[key]));
    }
    let mut keys: Vec<&str> = AGENT_FILE_KEYS.iter().map(|(k, _)| *k).collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), 21, "a key is listed twice");
    let text = refused("worker.table-one.toml", "not_a_listed_key = 1\n");
    assert!(text.contains("not_a_listed_key"), "{text}");
}

#[test]
fn a_duplicate_name_names_both_paths() {
    let first = accepted("explore.scout.toml", "");
    let second = accepted("worker.scout.toml", "");
    assert!(check_unique(std::slice::from_ref(&first)).is_empty());
    let errors = check_unique(&[first, second]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    let text = errors[0].to_string();
    assert!(text.contains("agent name `scout` is defined twice"), "{text}");
    assert!(text.contains("explore.scout.toml") && text.contains("worker.scout.toml"), "{text}");
}
