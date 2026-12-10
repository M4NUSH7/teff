//! Export, markdown and import between two projects: the header check, duplicates, origin,
//! inactive tags and unknown symbols dropped and counted.

#[path = "memory_support.rs"]
mod support;

use std::sync::Arc;

use support::*;
use teff_core::memory::{
    Filter, ImportContext, MemoryStore, MemoryType, NewMemory, Staleness, Trust, export_jsonl, export_markdown, import_jsonl,
    snapshot_path,
};
use teff_core::sot::{SotState, Vocabulary};
use teff_store::Db;

const SOT_B: &str = "[[keyword]]\nname = \"GO\"\ndescription = \"Go code\"\n";

struct Project {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    store: MemoryStore,
}

fn project() -> Project {
    let (tmp, db) = open_db();
    Project {
        store: MemoryStore::new(db.clone()),
        _tmp: tmp,
        db,
    }
}

fn add(p: &Project, content: &str, kind: MemoryType, tags: &[&str], symbols: &[&str]) -> String {
    let mut n = NewMemory::new(content, kind);
    n.sot_tags = tags.iter().map(|t| t.to_string()).collect();
    n.symbols = symbols.iter().map(|t| t.to_string()).collect();
    n.sources = vec!["d1".into()];
    p.store.insert(&n).unwrap().id
}

fn cx_b(b: &Project) -> ImportContext {
    let sot = Arc::new(SotState::new(std::path::PathBuf::from("."), Vocabulary::parse(SOT_B).unwrap(), None, None));
    b.db.write(|tx| {
        tx.execute("INSERT OR IGNORE INTO index_files (path) VALUES ('src/a.go')", [])?;
        tx.execute(
            "INSERT OR IGNORE INTO symbols (id, file, name, qualified, kind, signature, start_line, end_line, exported)
             VALUES ('sym1', 'src/a.go', 'a', 'a', 'fn', 'func a()', 1, 2, 1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    ImportContext::for_project(&b.store, Some(sot))
}

#[test]
fn export_holds_a_header_and_the_fresh_memories_only() {
    let a = project();
    let kept = add(&a, "Go files use tabs", MemoryType::Convention, &["GO"], &["sym1"]);
    let stale = add(&a, "stale rule", MemoryType::Fact, &[], &[]);
    let gone = add(&a, "deleted rule", MemoryType::Fact, &[], &[]);
    let archived = add(&a, "archived rule", MemoryType::Fact, &[], &[]);
    a.store.set_staleness(&stale, Staleness::Stale).unwrap();
    a.store.delete(&gone, false).unwrap();
    a.store.set_staleness(&archived, Staleness::Archived).unwrap();
    let text = export_jsonl(&a.store, "alpha").unwrap();
    let lines: Vec<serde_json::Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["teff_memory"], 1);
    assert_eq!(lines[0]["project"], "alpha");
    assert!(lines[0]["exported_at"].as_i64().unwrap() > 0);
    let m = &lines[1];
    assert_eq!(m["id"], kept);
    for key in ["content", "type", "confidence", "sot_tags", "symbols", "staleness", "created_at", "origin"] {
        assert!(m.get(key).is_some(), "{key} in {m}");
    }
    assert_eq!((m["type"].clone(), m["sot_tags"].clone(), m["symbols"].clone()), ("convention".into(), serde_json::json!(["GO"]), serde_json::json!(["sym1"])));
}

#[test]
fn markdown_is_a_view_grouped_by_type() {
    let a = project();
    add(&a, "Go files use tabs", MemoryType::Convention, &["GO", "UI"], &[]);
    add(&a, "the build needs protoc", MemoryType::Fact, &[], &[]);
    add(&a, "tabs everywhere", MemoryType::Convention, &[], &[]);
    let md = export_markdown(&a.store).unwrap();
    assert_eq!(
        md,
        "## fact\n- the build needs protoc (fact)\n\n## convention\n- Go files use tabs (convention; GO, UI)\n- tabs everywhere (convention)\n\n"
    );
}

#[test]
fn import_into_a_second_project_sets_origin_and_drops_what_does_not_apply() {
    let a = project();
    add(&a, "Go files use tabs", MemoryType::Convention, &["GO", "OLD"], &["sym1", "symX"]);
    add(&a, "the build needs protoc", MemoryType::Fact, &["OLD"], &[]);
    let text = export_jsonl(&a.store, "alpha").unwrap();

    let b = project();
    let report = import_jsonl(&b.store, &text, &cx_b(&b)).unwrap();
    assert_eq!((report.added, report.duplicates, report.invalid), (2, 0, 0));
    assert_eq!((report.tags_dropped, report.symbols_dropped), (2, 1));
    assert_eq!(report.project, "alpha");
    assert_eq!(
        report.line(),
        "imported 2 from alpha: 0 already present, 2 tags dropped, 1 symbols dropped, 0 lines skipped"
    );
    let mut got = b.store.list(&Filter::default()).unwrap();
    got.sort_by(|x, y| x.content.cmp(&y.content));
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|m| m.origin.as_deref() == Some("alpha")));
    assert!(got.iter().all(|m| m.trust == Trust::Imported));
    let tabs = got.iter().find(|m| m.content == "Go files use tabs").unwrap();
    assert_eq!((tabs.sot_tags.clone(), tabs.symbols.clone()), (vec!["GO".to_string()], vec!["sym1".to_string()]));
    assert_eq!(tabs.kind, MemoryType::Convention);
    assert!(got.iter().find(|m| m.content == "the build needs protoc").unwrap().sot_tags.is_empty());

    // Importing again adds nothing.
    let again = import_jsonl(&b.store, &text, &cx_b(&b)).unwrap();
    assert_eq!((again.added, again.duplicates, again.tags_dropped, again.symbols_dropped), (0, 2, 0, 0));
    assert_eq!(b.store.list(&Filter::default()).unwrap().len(), 2);
}

#[test]
fn import_refuses_a_file_without_the_header_and_counts_unusable_lines() {
    let b = project();
    let cx = cx_b(&b);
    for text in [
        "",
        "{\"content\": \"x\", \"type\": \"fact\"}\n",
        "{\"teff_memory\": 2, \"project\": \"alpha\"}\n",
        "not json\n",
    ] {
        let err = import_jsonl(&b.store, text, &cx).unwrap_err().to_string();
        assert!(err.contains("not a teff memory export"), "{text:?}: {err}");
    }
    assert!(b.store.list(&Filter::default()).unwrap().is_empty());
    let text = format!(
        "{}\n{}\n{}\n{}\n{}\n",
        r#"{"teff_memory": 1, "project": "alpha", "exported_at": 1}"#,
        r#"{"id": "x1", "content": "a good one", "type": "fact"}"#,
        "garbage",
        r#"{"content": "bad type", "type": "mood"}"#,
        format_args!(r#"{{"content": "{}", "type": "fact"}}"#, "z".repeat(201)),
    );
    let report = import_jsonl(&b.store, &text, &cx).unwrap();
    assert_eq!((report.added, report.invalid), (1, 3));
}

#[test]
fn a_taken_id_gets_a_new_one_and_a_free_id_is_kept_with_its_time() {
    let b = project();
    let mut taken = NewMemory::new("already here", MemoryType::Fact);
    taken.id = Some("same-id".into());
    b.store.insert(&taken).unwrap();
    let text = format!(
        "{}\n{}\n{}\n",
        r#"{"teff_memory": 1, "project": "alpha"}"#,
        r#"{"id": "same-id", "content": "different content", "type": "fact", "created_at": 5}"#,
        r#"{"id": "free-id", "content": "other content", "type": "user", "created_at": 7, "confidence": 0.4, "staleness": "stale"}"#,
    );
    let report = import_jsonl(&b.store, &text, &cx_b(&b)).unwrap();
    assert_eq!(report.added, 2);
    let renamed = b.store.list(&Filter { staleness: Some(Staleness::Fresh), ..Default::default() }).unwrap();
    let different = renamed.iter().find(|m| m.content == "different content").unwrap();
    assert_ne!(different.id, "same-id");
    assert_eq!(different.created_at, 5);
    let free = b.store.get("free-id").unwrap().unwrap();
    assert_eq!((free.created_at, free.kind, free.staleness), (7, MemoryType::User, Staleness::Stale));
    assert!((free.confidence - 0.4).abs() < 1e-6);
    assert_eq!(b.store.get("same-id").unwrap().unwrap().content, "already here");
}

#[test]
fn the_snapshot_name_is_safe_for_any_project_name() {
    let folder = std::path::Path::new("lib/proj-1234");
    assert_eq!(snapshot_path(folder, "proj"), folder.join(".compile-memory-proj"));
    assert_eq!(snapshot_path(folder, "my proj/é:x"), folder.join(".compile-memory-my_proj_é_x"));
}
