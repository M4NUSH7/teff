//! `/sot` through the engine: the table and its keys, rename across files, `sot.toml` and the
//! stored tags, delete refused while in use, the untagged row, `/sot init`, the text forms.

use crate::commands_common;

use commands_common::*;
use teff_core::protocol::{Event, FrontEnd, SessionId};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::sot::{INIT_MENU, RENAME_MENU, SOT_MENU, Vocabulary};
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};

const SOT: &str = "# the vocabulary\n[[keyword]]\nname = \"AUTH\"\ndescription = \"Login and sessions\"\npaths = [\"src/auth/**\"]\n\n\
[[keyword]]\nname = \"LEGACY\"\ndescription = \"Old code\"\nstate = \"inactive\"\n";

fn setup() -> Env {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::create_dir_all(env.root.join("src/auth")).unwrap();
    std::fs::create_dir_all(env.root.join("docs")).unwrap();
    std::fs::write(env.root.join(".teff/sot.toml"), SOT).unwrap();
    std::fs::write(env.root.join("src/a.rs"), "// [SOT:AUTH]\nfn a() {}\n").unwrap();
    std::fs::write(env.root.join("docs/x.md"), "# X [SOT:AUTH]\ntext [SOT:AUTH]\n").unwrap();
    std::fs::write(env.root.join("src/b.rs"), "fn b() {}\n").unwrap();
    env
}

async fn open(env: &Env, script: ScriptedProvider) -> (FrontEnd, SessionHandle, SessionId) {
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |_| {});
    let (session, _) = start(&mut front).await;
    (front, handle, session)
}

fn menu<'a>(events: &'a [Event], id: &str) -> &'a Event {
    menu_event(events, id).unwrap_or_else(|| panic!("no {id} menu in {events:?}"))
}

fn footer(e: &Event) -> String {
    match e {
        Event::Menu { footer, .. } => footer.clone().unwrap_or_default(),
        _ => unreachable!(),
    }
}

fn title(e: &Event) -> String {
    match e {
        Event::Menu { title, .. } => title.clone(),
        _ => unreachable!(),
    }
}

fn selected(e: &Event) -> Option<String> {
    match e {
        Event::Menu { selected, .. } => selected.clone(),
        _ => unreachable!(),
    }
}

fn vocab(env: &Env) -> Vocabulary {
    Vocabulary::load(&env.root).unwrap()
}

#[tokio::test]
async fn the_table_shows_keywords_state_and_the_selected_rows_counts() {
    let env = setup();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    let events = command(&mut front, "sot", "").await;
    let m = menu(&events, SOT_MENU);
    match m {
        Event::Menu { columns, keys, .. } => {
            assert_eq!(columns, &["KEYWORD", "DESCRIPTION", "STATE"]);
            let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
            assert_eq!(names, ["n", "e", "space", "r", "d", "p", "u", "enter", "esc"]);
        }
        _ => unreachable!(),
    }
    assert_eq!(
        menu_rows(m),
        [
            ("AUTH".to_string(), vec!["AUTH".to_string(), "Login and sessions".into(), "active".into()]),
            ("LEGACY".to_string(), vec!["LEGACY".to_string(), "Old code".into(), "inactive".into()]),
        ]
    );
    assert_eq!(selected(m).as_deref(), Some("AUTH"));
    assert_eq!(footer(m), "2 files, 0 decisions, 0 memories use AUTH; paths: src/auth/**");

    let events = menu_action(&mut front, SOT_MENU, Some("LEGACY"), "enter", None).await;
    assert_eq!(footer(menu(&events, SOT_MENU)), "0 files, 0 decisions, 0 memories use LEGACY");
    finish(front, handle).await;
}

#[tokio::test]
async fn keys_n_e_space_and_p_edit_and_save() {
    let env = setup();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    command(&mut front, "sot", "").await;

    let events = menu_action(&mut front, SOT_MENU, Some("AUTH"), "n", Some("BILLING: Invoices and payments")).await;
    assert!(findings(&events).contains(&"Saved the keyword vocabulary (takes effect in the next session)".to_string()), "{events:?}");
    assert_eq!(selected(menu(&events, SOT_MENU)).as_deref(), Some("BILLING"));
    let events = menu_action(&mut front, SOT_MENU, Some("AUTH"), "n", Some("lower: nope")).await;
    assert!(errors(&events)[0].contains("not a keyword name"));

    menu_action(&mut front, SOT_MENU, Some("AUTH"), "e", Some("Sign-in and sessions")).await;
    menu_action(&mut front, SOT_MENU, Some("LEGACY"), "space", None).await;
    menu_action(&mut front, SOT_MENU, Some("BILLING"), "p", Some("src/billing/**, lib/pay/*")).await;
    let events = menu_action(&mut front, SOT_MENU, Some("BILLING"), "p", Some("[")).await;
    assert!(errors(&events)[0].contains("bad glob"));
    finish(front, handle).await;

    let v = vocab(&env);
    assert_eq!(v.get("BILLING").unwrap().description, "Invoices and payments");
    assert_eq!(v.get("AUTH").unwrap().description, "Sign-in and sessions");
    assert!(v.is_active("LEGACY"));
    assert_eq!(v.get("BILLING").unwrap().paths, ["src/billing/**", "lib/pay/*"]);
    let text = std::fs::read_to_string(env.root.join(".teff/sot.toml")).unwrap();
    assert!(text.starts_with("# the vocabulary\n"), "{text}");
}

fn summary_tags(env: &Env, session: &SessionId) -> String {
    let id = session.0.clone();
    env.db()
        .read(move |c| {
            Ok(c.query_row(
                "SELECT sot_tags FROM turn_summaries WHERE session_id = ?1 AND turn = 1",
                (id,),
                |r| r.get::<_, String>(0),
            )?)
        })
        .unwrap()
}

#[tokio::test]
async fn rename_rewrites_files_the_list_and_stored_tags_after_a_yes() {
    let env = setup();
    let (mut front, handle, session) = open(&env, ScriptedProvider::new(vec![])).await;
    let id = session.0.clone();
    env.db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO turn_summaries (session_id, turn, status, summary, sot_tags, created_at) \
                 VALUES (?1, 1, 'INFO', 's', '[\"AUTH\",\"X\"]', 0)",
                (id,),
            )?;
            Ok(())
        })
        .unwrap();
    command(&mut front, "sot", "").await;

    // A no changes nothing.
    let events = menu_action(&mut front, SOT_MENU, Some("AUTH"), "r", Some("IDENTITY")).await;
    let confirm = menu(&events, RENAME_MENU);
    assert_eq!(title(confirm), "rename AUTH to IDENTITY in 2 files?");
    let files: Vec<String> = menu_rows(confirm).into_iter().map(|(k, _)| k).collect();
    assert_eq!(files, ["docs/x.md", "src/a.rs"]);
    menu_action(&mut front, RENAME_MENU, None, "n", None).await;
    assert!(vocab(&env).get("AUTH").is_some());
    assert!(std::fs::read_to_string(env.root.join("src/a.rs")).unwrap().contains("[SOT:AUTH]"));

    // A yes renames everywhere and the footer counts move.
    menu_action(&mut front, SOT_MENU, Some("AUTH"), "r", Some("IDENTITY")).await;
    let events = menu_action(&mut front, RENAME_MENU, None, "y", None).await;
    assert!(findings(&events).contains(&"renamed AUTH to IDENTITY in 2 files".to_string()), "{events:?}");
    let table = menu(&events, SOT_MENU);
    assert_eq!(selected(table).as_deref(), Some("IDENTITY"));
    assert!(footer(table).starts_with("2 files, 0 decisions, 0 memories use IDENTITY"));
    finish(front, handle).await;

    assert_eq!(std::fs::read_to_string(env.root.join("src/a.rs")).unwrap(), "// [SOT:IDENTITY]\nfn a() {}\n");
    assert_eq!(
        std::fs::read_to_string(env.root.join("docs/x.md")).unwrap(),
        "# X [SOT:IDENTITY]\ntext [SOT:IDENTITY]\n"
    );
    let v = vocab(&env);
    assert!(v.get("AUTH").is_none());
    assert_eq!(v.get("IDENTITY").unwrap().paths, ["src/auth/**"]);
    assert_eq!(summary_tags(&env, &session), "[\"IDENTITY\",\"X\"]");
}

#[tokio::test]
async fn rename_is_refused_when_the_rewritten_files_would_fail_the_check() {
    let env = setup();
    std::fs::write(env.root.join("src/c.rs"), "// [SOT:AUTH] [SOT:NOPE]\n").unwrap();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    command(&mut front, "sot", "").await;
    let events = menu_action(&mut front, SOT_MENU, Some("AUTH"), "r", Some("IDENTITY")).await;
    assert!(menu_event(&events, RENAME_MENU).is_none());
    assert!(errors(&events)[0].starts_with("rename refused: sot: src/c.rs:1 unknown keyword [SOT:NOPE]"), "{events:?}");
    let events = menu_action(&mut front, SOT_MENU, Some("AUTH"), "r", Some("LEGACY")).await;
    assert!(errors(&events)[0].contains("already a keyword"));
    finish(front, handle).await;
    assert!(vocab(&env).get("AUTH").is_some());
    assert!(std::fs::read_to_string(env.root.join("src/a.rs")).unwrap().contains("[SOT:AUTH]"));
}

#[tokio::test]
async fn delete_is_refused_while_in_use_and_offers_inactive() {
    let env = setup();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    command(&mut front, "sot", "").await;
    let events = menu_action(&mut front, SOT_MENU, Some("AUTH"), "d", None).await;
    let offer = menu(&events, "sot.delete");
    assert_eq!(
        title(offer),
        "AUTH is used by 2 files, 0 decisions, 0 memories; make it inactive instead?"
    );
    menu_action(&mut front, "sot.delete", Some("AUTH"), "y", None).await;
    assert!(!vocab(&env).is_active("AUTH"));
    assert!(vocab(&env).get("AUTH").is_some());

    let events = menu_action(&mut front, SOT_MENU, Some("LEGACY"), "d", None).await;
    assert!(findings(&events).contains(&"deleted LEGACY".to_string()));
    finish(front, handle).await;
    assert!(vocab(&env).get("LEGACY").is_none());
}

#[tokio::test]
async fn untagged_items_show_below_the_keywords_and_u_lists_them() {
    let env = setup();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    env.db()
        .write(|tx| {
            tx.execute(
                "INSERT INTO sot_untagged (kind, ref, created_at) VALUES ('file', 'src/b.rs', 0), ('decision', 'd1', 0)",
                (),
            )?;
            Ok(())
        })
        .unwrap();
    let events = command(&mut front, "sot", "").await;
    let rows = menu_rows(menu(&events, SOT_MENU));
    assert_eq!(
        rows.last().unwrap(),
        &("untagged".to_string(), vec!["untagged:".into(), "1 files, 1 decisions, 0 memories".into(), String::new()])
    );
    let events = menu_action(&mut front, SOT_MENU, Some("untagged"), "u", None).await;
    assert_eq!(said_lines(&events), ["untagged decision: d1", "untagged file: src/b.rs"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn text_forms_list_add_on_off() {
    let env = setup();
    let (mut front, handle, _) = open(&env, ScriptedProvider::new(vec![])).await;
    let listed = said_lines(&command(&mut front, "sot", "list").await);
    assert_eq!(listed, ["AUTH    active    Login and sessions", "LEGACY  inactive  Old code"]);
    let added = findings(&command(&mut front, "sot", "add BILLING Invoices and payments").await);
    assert_eq!(added[0], "added BILLING");
    command(&mut front, "sot", "off AUTH").await;
    command(&mut front, "sot", "on LEGACY").await;
    let bad = command(&mut front, "sot", "add billing x").await;
    assert!(errors(&bad)[0].contains("not a keyword name"));
    let usage = command(&mut front, "sot", "frobnicate").await;
    assert_eq!(errors(&usage), ["/sot does not take \"frobnicate\". It takes: init, list, add, on, off."]);
    finish(front, handle).await;
    let v = vocab(&env);
    assert_eq!(v.get("BILLING").unwrap().description, "Invoices and payments");
    assert!(!v.is_active("AUTH"));
    assert!(v.is_active("LEGACY"));
}

const PROPOSAL: &str = "```json\n[{\"name\": \"AUTH\", \"description\": \"dup\"}, \
{\"name\": \"CORE\", \"description\": \"The engine\", \"paths\": [\"src/**\"]}, \
{\"name\": \"DOCS\", \"description\": \"Documentation\"}]\n```";

#[tokio::test]
async fn init_shows_a_proposal_and_saves_only_on_accept() {
    let env = setup();
    let script = ScriptedProvider::new(vec![text_reply(PROPOSAL), text_reply(PROPOSAL)]);
    let (mut front, handle, _) = open(&env, script.clone()).await;

    let events = command(&mut front, "sot", "init").await;
    let proposal = menu(&events, INIT_MENU);
    assert_eq!(
        menu_rows(proposal),
        [
            ("CORE".to_string(), vec!["CORE".to_string(), "The engine".into(), "proposed".into()]),
            ("DOCS".to_string(), vec!["DOCS".to_string(), "Documentation".into(), "proposed".into()]),
        ],
        "known names are left out"
    );
    let asked = match &script.requests()[0].messages[0].parts[0] {
        teff_provider::Part::Text(t) => t.clone(),
        _ => unreachable!(),
    };
    assert!(asked.contains("\nsrc/ 2\n") && asked.contains("\ndocs/ 1\n"), "{asked}");
    assert!(asked.contains("[SOT:AUTH] 2"), "{asked}");
    assert!(script.requests()[0].tools.is_empty());

    menu_action(&mut front, INIT_MENU, None, "esc", None).await;
    assert!(vocab(&env).get("CORE").is_none(), "nothing is saved before a");

    command(&mut front, "sot", "init").await;
    let events = menu_action(&mut front, INIT_MENU, None, "a", None).await;
    assert!(findings(&events).contains(&"added 2 keywords".to_string()));
    assert!(menu_event(&events, SOT_MENU).is_some());
    finish(front, handle).await;
    let v = vocab(&env);
    assert_eq!(v.get("CORE").unwrap().paths, ["src/**"]);
    assert!(v.get("DOCS").is_some());
    assert_eq!(v.get("AUTH").unwrap().description, "Login and sessions");
}
