//! 49-01f: the old `[local]` table, its old judge value and `[agents.name]` tables are refused with the replacement and rewritten by `renamed::rewrite`.

#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::path::{Path, PathBuf};

use config_common::Env;
use teff_core::agents::{self, ReturnShape};
use teff_core::config::renamed::{TABLE, rewrite};

/// A machine config with the old judge table, a consent flag and a comment above the table.
const OLD_CONFIG: &str = r#"# machine settings
[general]
update_check = false

# the judge settings
[local]
judge = "laya"
judge_remote_ok = true
judge_cooldown_s = 30
"#;

fn table(text: &str) -> toml::Table {
    toml::from_str(text).unwrap_or_else(|e| panic!("not TOML: {e}\n{text}"))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

/// Every `file:line: text` under `src/<dirs>` whose line `holds` a needle; `renamed.rs` is skipped.
fn source_hits(dirs: &[&str], holds: impl Fn(&str) -> bool) -> (usize, Vec<String>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in dirs {
        rust_files(&root.join("src").join(dir), &mut files);
    }
    let mut hits = Vec::new();
    for file in &files {
        if file.file_name().is_some_and(|n| n == "renamed.rs") {
            continue;
        }
        let text = std::fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            if holds(line) {
                hits.push(format!("{}:{}: {}", file.strip_prefix(root).unwrap().display(), n + 1, line.trim()));
            }
        }
    }
    (files.len(), hits)
}

#[test]
fn old_local_table_is_refused_with_replacement() {
    let env = Env::new();
    env.write_home("config.toml", "[local]\njudge = \"auto\"\n");
    let message = env.try_load().expect_err("the old table was loaded").to_string();
    assert!(message.contains("judge.mode"), "{message}");
    assert!(message.contains("teff config upgrade"), "{message}");
}

#[test]
fn laya_value_is_refused() {
    let env = Env::new();
    env.write_home("config.toml", "[local]\njudge = \"laya\"\n");
    let message = env.try_load().expect_err("the old value was loaded").to_string();
    assert!(message.contains("auto"), "{message}");
    assert!(message.contains("teff config upgrade"), "{message}");
}

#[test]
fn agents_table_is_refused() {
    let env = Env::new();
    env.global_toml("version = 2\n[agents.scout]\nbase = \"explore\"\ndescription = \"a scout\"\n");
    let message = env.try_load().expect_err("the agents table was loaded").to_string();
    assert!(message.contains("docs/agents.md"), "{message}");
    assert!(message.contains("/help"), "{message}");
    assert!(!message.contains("agents migrate"), "{message}");
}

#[test]
fn rewrite_moves_local_to_judge() {
    let rw = rewrite("", OLD_CONFIG).unwrap();
    let config = table(&rw.config);
    assert!(config.get("local").is_none(), "{}", rw.config);
    assert_eq!(config["judge"]["mode"].as_str(), Some("auto"), "the old value becomes auto: {}", rw.config);
    assert_eq!(config["judge"]["cooldown_s"].as_integer(), Some(30), "{}", rw.config);
    assert_eq!(config["general"]["update_check"].as_bool(), Some(false), "{}", rw.config);
    assert!(rw.moved.iter().any(|m| m.from == "local.judge" && m.to == "judge.mode"), "{:?}", rw.moved);
    let kept = rewrite("", "[local]\njudge = \"off\"\n").unwrap();
    assert_eq!(table(&kept.config)["judge"]["mode"].as_str(), Some("off"), "{}", kept.config);
}

#[test]
fn rewrite_drops_remote_ok_with_note() {
    let rw = rewrite("", OLD_CONFIG).unwrap();
    assert!(!rw.config.contains("judge_remote_ok") && !rw.config.contains("consent"), "{}", rw.config);
    assert!(rw.moved.iter().all(|m| !m.to.starts_with("judge.consent")), "{:?}", rw.moved);
    let dropped = rw.dropped.iter().find(|d| d.key == "local.judge_remote_ok").unwrap_or_else(|| panic!("not reported: {:?}", rw.dropped));
    assert!(dropped.note.contains("no consent step"), "{dropped:?}");
    let entry = TABLE.iter().find(|e| e.key == "local.judge_remote_ok").expect("the table entry");
    assert_eq!(dropped.note, entry.text);
}

#[test]
fn rewrite_is_idempotent_and_keeps_comments() {
    let workflow = "# my workflow\nversion = 2\n";
    let first = rewrite(workflow, OLD_CONFIG).unwrap();
    assert!(!first.moved.is_empty() && !first.dropped.is_empty(), "the first run does something");
    assert_eq!(first.workflow, workflow);
    for comment in ["# machine settings", "# the judge settings"] {
        assert!(first.config.contains(comment), "{comment} is lost: {}", first.config);
    }
    let second = rewrite(&first.workflow, &first.config).unwrap();
    assert!(second.moved.is_empty() && second.dropped.is_empty() && second.kept.is_empty(), "{second:?}");
    assert_eq!((second.workflow, second.config), (first.workflow, first.config));
}

#[test]
fn agent_defs_reader_is_gone() {
    let (scanned, hits) = source_hits(&[""], |line| line.contains("agent_defs"));
    assert!(scanned > 100, "the scan found only {scanned} files");
    assert!(hits.is_empty(), "{} readers left:\n{}", hits.len(), hits.join("\n"));
}

#[test]
fn agent_files_still_resolve() {
    let env = Env::new();
    env.write_home("agents/worker.fresh.toml", "description = \"from the file\"\nslash = true\nreturns = \"text\"\n");
    let (settings, _) = env.load();
    let fresh = agents::resolve("fresh", &settings).unwrap();
    assert_eq!(fresh.description, "from the file");
    assert!(fresh.slash, "the file-only keys reach resolve");
    assert_eq!(fresh.returns, ReturnShape::Text);
    // A table beside the file is an error now, never a quiet override.
    env.global_toml("version = 2\n[agents.fresh]\ndescription = \"from the table\"\n");
    let message = env.try_load().expect_err("the table was loaded beside the file").to_string();
    assert!(message.contains("docs/agents.md"), "{message}");
    assert!(message.contains("/help"), "{message}");
    assert!(!message.contains("agents migrate"), "{message}");
}

#[test]
fn no_local_or_laya_in_loader_code() {
    let (scanned, hits) = source_hits(&["config", "agents"], |line| line.contains("[local]") || line.to_lowercase().contains("laya"));
    assert!(scanned > 20, "the scan found only {scanned} files");
    assert!(hits.is_empty(), "{} old names in loader code:\n{}", hits.len(), hits.join("\n"));
}
