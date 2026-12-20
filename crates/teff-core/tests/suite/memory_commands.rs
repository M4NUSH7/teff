//! `/compile-memory` and `/memory` through the engine: every subcommand, the menu and its
//! keys, export and import, and memory across a restart.

use crate::commands_common;
use crate::memory_support as support;

use std::sync::Arc;

use commands_common::*;
use support::{ScriptedProvider, decision, summary, text_reply};
use teff_core::memory::{MEMORY_MENU, MemoryStore, MemoryType, NewMemory, Staleness, Trust};
use teff_core::protocol::{Event, FrontEnd, Role, SessionId};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::engine_with;

async fn open(env: &Env, script: ScriptedProvider) -> (FrontEnd, SessionHandle, SessionId) {
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |_| {});
    let (session, _) = start(&mut front).await;
    (front, handle, session)
}

fn store(env: &Env) -> MemoryStore {
    MemoryStore::new(Arc::new(env.db()))
}

fn add(store: &MemoryStore, content: &str, kind: MemoryType, tags: &[&str]) -> teff_core::memory::Memory {
    let mut n = NewMemory::new(content, kind);
    n.sot_tags = tags.iter().map(|t| t.to_string()).collect();
    n.confidence = 0.9;
    store.insert(&n).unwrap()
}

async fn say(front: &mut FrontEnd, args: &str) -> Vec<String> {
    said_lines(&command(front, "memory", args).await)
}

async fn complaint(front: &mut FrontEnd, args: &str) -> String {
    let events = command(front, "memory", args).await;
    errors(&events).into_iter().next().unwrap_or_else(|| panic!("no error in {events:?}"))
}

/// The memory rows of what `/memory` said, without the page line.
fn only_rows(lines: Vec<String>) -> Vec<String> {
    lines.into_iter().filter(|l| l.starts_with('[')).collect()
}

fn title(e: &Event) -> String {
    match e {
        Event::Menu { title, .. } => title.clone(),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn list_shows_every_memory_newest_first_and_takes_type_tag_and_stale() {
    let env = Env::new();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    assert_eq!(say(&mut front, "list").await, ["no memories"]);
    let s = store(&env);
    let a = add(&s, "Go files use tabs", MemoryType::Convention, &["GO"]);
    let b = add(&s, "invoices are cursor paged", MemoryType::Decision, &["BILLING", "UI"]);
    let c = add(&s, "an old stale rule", MemoryType::Fact, &[]);
    s.set_staleness(&c.id, Staleness::Stale).unwrap();
    assert_eq!(
        only_rows(say(&mut front, "list").await),
        [
            format!("[{}] fact - model/unchecked (stale)  an old stale rule", c.short_id()),
            format!("[{}] decision BILLING,UI model/unchecked  invoices are cursor paged", b.short_id()),
            format!("[{}] convention GO model/unchecked  Go files use tabs", a.short_id()),
        ]
    );
    assert_eq!(only_rows(say(&mut front, "list --type convention").await).len(), 1);
    assert_eq!(only_rows(say(&mut front, "list --tag UI").await).len(), 1);
    assert_eq!(only_rows(say(&mut front, "list --stale").await), [format!("[{}] fact - model/unchecked (stale)  an old stale rule", c.short_id())]);
    assert!(complaint(&mut front, "list --colour").await.contains("unknown option"));
    assert!(complaint(&mut front, "list --type mood").await.contains("unknown type"));
    finish(front, handle).await;
}

#[tokio::test]
async fn search_covers_memories_and_decisions_and_the_sot_filter() {
    let env = Env::new();
    let (mut front, handle, sid) = open(&env, ScriptedProvider::new(vec![])).await;
    let s = store(&env);
    let m = add(&s, "invoice lists are cursor paged", MemoryType::Decision, &["BILLING"]);
    decision(s.db(), "d1", &sid.0, 1, "please add pagination to the invoice list", &[], 1);
    decision(s.db(), "d2", &sid.0, 2, "pagination for users", &["UI"], 2);
    let got = say(&mut front, "search invoice").await;
    assert_eq!(got.first(), Some(&format!("memory [{}]  invoice lists are cursor paged", m.short_id())), "{got:?}");
    // the user's own prompt is never ranked above a memory
    assert!(got.iter().skip(1).all(|l| l == "decision [d1]  please add pagination to the invoice list"), "{got:?}");
    assert_eq!(say(&mut front, "search sot:UI pagination").await, ["decision [d2]  pagination for users"]);
    assert_eq!(say(&mut front, "search zebra").await, ["nothing found"]);
    assert!(complaint(&mut front, "search").await.starts_with("usage:"));
    finish(front, handle).await;
}

#[tokio::test]
async fn show_gives_content_type_confidence_tags_symbols_provenance_and_links() {
    let env = Env::new();
    let (mut front, handle, sid) = open(&env, ScriptedProvider::new(vec![])).await;
    let s = store(&env);
    decision(s.db(), "d1", &sid.0, 1, "use tabs\nin Go files please", &[], 1);
    summary(s.db(), &sid.0, 3, "FAILURE", "gofmt was not run", &[], 5);
    let mut n = NewMemory::new("Go files use tabs", MemoryType::Convention);
    n.sot_tags = vec!["GO".into()];
    n.symbols = vec!["sym1".into()];
    n.confidence = 0.75;
    n.sources = vec!["d1".into(), format!("{}:3", sid.0), "gone".into()];
    let m = s.insert(&n).unwrap();
    let other = add(&s, "gofmt runs in CI", MemoryType::Fact, &[]);
    s.link(&m.id, &other.id, teff_core::memory::LinkKind::Related).unwrap();

    let lines = say(&mut front, &format!("show {}", m.short_id())).await;
    assert_eq!(lines[0], format!("[{}] Go files use tabs", m.id));
    assert_eq!(lines[1], "type convention, confidence 0.75, fresh, trust model, verify unchecked");
    assert_eq!(lines[2], "tags: GO");
    assert_eq!(lines[3], "symbols: sym1");
    assert_eq!(lines[4], "provenance:");
    assert_eq!(lines[5], "  request d1: use tabs in Go files please");
    assert_eq!(lines[6], "  turn 3 FAILURE: gofmt was not run");
    assert_eq!(lines[7], "  request gone (gone)");
    assert_eq!(lines[8], "links:");
    assert_eq!(lines[9], format!("  related -> [{}] gofmt runs in CI", other.short_id()));
    let back = say(&mut front, &format!("show {}", other.short_id())).await;
    assert!(back.contains(&format!("  related <- [{}] Go files use tabs", m.short_id())), "{back:?}");
    assert!(complaint(&mut front, "show nosuchid").await.contains("no memory matches"));
    finish(front, handle).await;
}

#[tokio::test]
async fn merge_rename_and_delete_edit_the_store() {
    let env = Env::new();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    let s = store(&env);
    let a = add(&s, "use tabs", MemoryType::Convention, &[]);
    let b = add(&s, "tabs always", MemoryType::Convention, &[]);
    let c = add(&s, "short lived", MemoryType::Fact, &[]);
    assert_eq!(say(&mut front, &format!("merge {} {}", a.short_id(), b.short_id())).await, [format!("merged {} into {}", b.short_id(), a.short_id())]);
    assert_eq!(s.get(&b.id).unwrap().unwrap().staleness, Staleness::Archived);
    assert!(complaint(&mut front, &format!("merge {}", a.short_id())).await.contains("usage"));

    assert_eq!(say(&mut front, &format!("rename {} spaces never tabs", a.short_id())).await, [format!("renamed {}", a.short_id())]);
    assert_eq!(s.get(&a.id).unwrap().unwrap().content, "spaces never tabs");
    let long = "x".repeat(201);
    assert!(complaint(&mut front, &format!("rename {} {long}", a.short_id())).await.contains("200 characters"));
    assert!(complaint(&mut front, &format!("rename {}", a.short_id())).await.contains("usage"));

    assert_eq!(say(&mut front, &format!("delete {}", c.short_id())).await, [format!("deleted {}", c.short_id())]);
    assert!(s.get(&c.id).unwrap().unwrap().deleted_at.is_some());
    assert!(say(&mut front, "list").await.iter().all(|l| !l.contains("short lived")));
    assert_eq!(say(&mut front, &format!("delete {} --purge", a.short_id())).await, [format!("purged {}", a.short_id())]);
    assert!(s.get(&a.id).unwrap().is_none());
    assert!(complaint(&mut front, "delete").await.contains("usage"));
    finish(front, handle).await;
}

#[tokio::test]
async fn export_writes_jsonl_or_markdown_and_import_reads_it_back() {
    let env = Env::new();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    let s = store(&env);
    let a = add(&s, "Go files use tabs", MemoryType::Convention, &["GO"]);
    add(&s, "the build needs protoc", MemoryType::Fact, &[]);

    let out = teff_store::project::canonical(&env.root).unwrap_or_else(|_| env.root.clone()).join("out.jsonl");
    assert_eq!(say(&mut front, "export out.jsonl").await, [format!("exported to {}", out.display())]);
    let text = std::fs::read_to_string(&out).unwrap();
    assert_eq!(text.lines().count(), 3);
    assert!(text.lines().next().unwrap().contains("\"teff_memory\":1"));
    assert!(text.contains("\"project\":\"proj\""));

    let md = env.root.join("notes.md");
    say(&mut front, "export notes.md --md").await;
    let md_text = std::fs::read_to_string(&md).unwrap();
    assert!(md_text.contains("## convention\n- Go files use tabs (convention; GO)"), "{md_text}");

    let folder = env.paths().state().to_path_buf();
    say(&mut front, "export").await;
    assert!(folder.join("memory-export.jsonl").is_file());
    say(&mut front, "export --md").await;
    assert!(folder.join("memory-export.md").is_file());

    // The same memories are already here; a purged one comes back.
    let again = say(&mut front, "import out.jsonl").await;
    assert_eq!(again, ["imported 0 from proj: 2 already present, 0 tags dropped, 0 symbols dropped, 0 lines skipped"]);
    say(&mut front, &format!("delete {} --purge", a.short_id())).await;
    let back = say(&mut front, "import out.jsonl").await;
    assert_eq!(back, ["imported 1 from proj: 1 already present, 1 tags dropped, 0 symbols dropped, 0 lines skipped"]);
    assert!(complaint(&mut front, "import missing.jsonl").await.contains("missing.jsonl"));
    assert!(complaint(&mut front, "import notes.md").await.contains("not a teff memory export"));
    finish(front, handle).await;
}

#[tokio::test]
async fn agent_lists_and_clears_a_roles_memories() {
    let env = Env::new();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    let s = store(&env);
    s.add_agent(Role::Reviewer, "check the lockfile first", MemoryType::Fact, &[]).unwrap();
    s.add_agent(Role::Worker, "run the formatter", MemoryType::Fact, &[]).unwrap();
    let got = say(&mut front, "agent reviewer").await;
    assert_eq!(got.len(), 1);
    assert!(got[0].ends_with("fact  check the lockfile first"), "{got:?}");
    assert_eq!(say(&mut front, "agent reviewer clear").await, ["cleared 1 memories of reviewer"]);
    assert_eq!(say(&mut front, "agent reviewer").await, ["no memories for reviewer"]);
    assert_eq!(say(&mut front, "agent worker").await.len(), 1);
    assert!(complaint(&mut front, "agent nobody").await.contains("unknown role"));
    assert!(complaint(&mut front, "agent").await.contains("usage"));
    assert!(complaint(&mut front, "frobnicate").await.starts_with("usage:"));
    finish(front, handle).await;
}

#[tokio::test]
async fn the_menu_lists_memories_and_its_keys_filter_show_and_delete() {
    let env = Env::new();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    let s = store(&env);
    let a = add(&s, "Go files use tabs", MemoryType::Convention, &["GO"]);
    let b = add(&s, "the build needs protoc", MemoryType::Fact, &[]);
    let old = add(&s, "an old rule", MemoryType::Convention, &[]);
    s.set_staleness(&old.id, Staleness::Stale).unwrap();

    let events = command(&mut front, "memory", "").await;
    let m = menu_event(&events, MEMORY_MENU).expect("the menu");
    match m {
        Event::Menu { columns, keys, selected, .. } => {
            assert!(!columns.is_empty() && columns.iter().all(|c| !c.is_empty()), "headings in plain words: {columns:?}");
            assert_eq!(keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(), ["t", "s", "enter", "a", "d", "esc"]);
            assert_eq!(selected.as_deref(), menu_rows(m).first().map(|r| r.0.as_str()));
        }
        _ => unreachable!(),
    }
    let all_title = title(m);
    // every memory is listed, the stale one too
    assert!(menu_rows(m).iter().any(|r| r.0 == old.id), "{:?}", menu_rows(m));
    let shown: Vec<_> = menu_rows(m).into_iter().filter(|r| r.0 != old.id).collect();
    assert_eq!(shown.iter().map(|r| r.0.clone()).collect::<Vec<_>>(), [b.id.clone(), a.id.clone()]);
    for ((_, cells), (kind, tag, content)) in shown.iter().zip([("fact", None, "the build needs protoc"), ("convention", Some("GO"), "Go files use tabs")]) {
        assert!(cells.iter().any(|c| c == kind) && cells.iter().any(|c| c == content), "{kind}: {cells:?}");
        assert!(tag.is_none_or(|t| cells.iter().any(|c| c == t)), "{kind}: {cells:?}");
    }

    // `t` walks the types and back to all; `s` shows the stale ones.
    let events = menu_action(&mut front, MEMORY_MENU, Some(&b.id), "t", None).await;
    let m = menu_event(&events, MEMORY_MENU).unwrap();
    assert!(title(m).contains("fact") && title(m) != all_title, "{}", title(m));
    assert_eq!(menu_rows(m).len(), 1);
    let mut last = events;
    for _ in 0..6 {
        last = menu_action(&mut front, MEMORY_MENU, None, "t", None).await;
    }
    assert_eq!(title(menu_event(&last, MEMORY_MENU).unwrap()), all_title);
    // `s` walks the states: the stale ones are one of them, and it comes back to all
    let mut events = menu_action(&mut front, MEMORY_MENU, None, "s", None).await;
    for _ in 0..3 {
        if title(menu_event(&events, MEMORY_MENU).unwrap()).contains("stale") {
            break;
        }
        events = menu_action(&mut front, MEMORY_MENU, None, "s", None).await;
    }
    let m = menu_event(&events, MEMORY_MENU).unwrap();
    assert!(title(m).contains("stale") && title(m) != all_title, "{}", title(m));
    assert_eq!(menu_rows(m).iter().map(|r| r.0.clone()).collect::<Vec<_>>(), std::slice::from_ref(&old.id));
    for _ in 0..3 {
        events = menu_action(&mut front, MEMORY_MENU, None, "s", None).await;
        if title(menu_event(&events, MEMORY_MENU).unwrap()) == all_title {
            break;
        }
    }
    assert_eq!(title(menu_event(&events, MEMORY_MENU).unwrap()), all_title);

    let events = menu_action(&mut front, MEMORY_MENU, Some(&a.id), "enter", None).await;
    let shown = said_lines(&events);
    assert_eq!(shown[0], format!("[{}] Go files use tabs", a.id));
    assert!(menu_event(&events, MEMORY_MENU).is_some(), "the menu stays open");

    let events = menu_action(&mut front, MEMORY_MENU, Some(&a.id), "d", None).await;
    assert_eq!(findings(&events), [format!("deleted {}", a.short_id())]);
    assert!(menu_rows(menu_event(&events, MEMORY_MENU).unwrap()).iter().all(|r| r.0 != a.id));
    assert!(s.get(&a.id).unwrap().unwrap().deleted_at.is_some());
    finish(front, handle).await;
}

#[tokio::test]
async fn compile_memory_turns_decisions_into_memories_and_reports_one_line() {
    let env = Env::new();
    let reply = r#"[{"content": "Go files use tabs -> run gofmt", "type": "convention", "confidence": 0.9}]"#;
    let (mut front, handle, sid) = open(&env, ScriptedProvider::new(vec![text_reply(reply)])).await;
    let s = store(&env);
    decision(s.db(), "d1", &sid.0, 1, "use tabs in Go files", &[], 1);
    let events = command(&mut front, "compile-memory", "").await;
    assert_eq!(findings(&events), ["compiled 1 decisions, 0 failed turns: 1 new, 0 merged, 0 superseded"]);
    let listed = say(&mut front, "list").await;
    assert!(listed[0].ends_with("convention - model/unchecked  Go files use tabs -> run gofmt"), "{listed:?}");
    let snapshot = env.paths().state().join(".compile-memory-proj");
    assert!(std::fs::read_to_string(snapshot).unwrap().contains("Go files use tabs -> run gofmt"));
    // Nothing new the second time, and the script has no reply left to give.
    let events = command(&mut front, "compile-memory", "").await;
    assert_eq!(findings(&events), ["compiled 0 decisions, 0 failed turns: 0 new, 0 merged, 0 superseded"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn compile_memory_reports_a_model_failure_as_an_error() {
    let env = Env::new();
    let (mut front, handle, sid) = open(&env, ScriptedProvider::new(vec![])).await;
    decision(store(&env).db(), "d1", &sid.0, 1, "use tabs in Go files", &[], 1);
    let events = command(&mut front, "compile-memory", "").await;
    assert!(errors(&events)[0].contains("utility model failed"), "{events:?}");
    assert!(findings(&events).is_empty());
    finish(front, handle).await;
}

#[tokio::test]
async fn memories_survive_a_restart() {
    let env = Env::new();
    let (front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    let m = add(&store(&env), "Go files use tabs", MemoryType::Convention, &["GO"]);
    finish(front, handle).await;

    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    assert_eq!(only_rows(say(&mut front, "list").await), [format!("[{}] convention GO model/unchecked  Go files use tabs", m.short_id())]);
    finish(front, handle).await;
}

#[tokio::test]
async fn accept_turns_an_imported_memory_into_a_user_memory_in_text_and_menu() {
    let env = Env::new();
    let s = store(&env);
    let mut n = NewMemory::new("imported rule one", MemoryType::Fact);
    n.trust = Trust::Imported;
    let one = s.insert(&n).unwrap();
    n.content = "imported rule two".into();
    let two = s.insert(&n).unwrap();
    let own = add(&s, "a compiled rule", MemoryType::Fact, &[]);
    let (mut front, _h, _sid) = open(&env, ScriptedProvider::new(vec![])).await;

    let listed = say(&mut front, "list").await;
    assert!(listed.iter().any(|l| l.contains("imported/unchecked") && l.contains("imported rule one")));
    assert_eq!(say(&mut front, &format!("accept {}", one.short_id())).await, [format!("accepted {}", one.short_id())]);
    assert_eq!(s.get(&one.id).unwrap().unwrap().trust, Trust::User);
    assert!(complaint(&mut front, &format!("accept {}", one.short_id())).await.contains("not an imported memory"));
    assert!(complaint(&mut front, &format!("accept {}", own.short_id())).await.contains("not an imported memory"));
    assert_eq!(s.get(&own.id).unwrap().unwrap().trust, Trust::Model);

    command(&mut front, "memory", "").await;
    let events = menu_action(&mut front, MEMORY_MENU, Some(&two.id), "a", None).await;
    assert_eq!(findings(&events), [format!("accepted {}", two.short_id())]);
    assert_eq!(s.get(&two.id).unwrap().unwrap().trust, Trust::User);
}
