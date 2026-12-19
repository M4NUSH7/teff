//! The decision-provider list, and the latest model of a supported family.

use serde_json::Value;
use teff_provider::catalogue;
use teff_provider::decision_family::{ListEntry, Release, pick, stem};
use teff_provider::decisions::{DecisionProviders, DecisionWire, Family};

const OPENCODE_GO: &str = include_str!("fixtures/decision_lists/opencode-go.json");
const OPENROUTER: &str = include_str!("fixtures/decision_lists/openrouter.json");
const ALIAS_ONLY: &str = include_str!("fixtures/decision_lists/alias-only.json");
const VERSION_ONE_ONLY: &str = include_str!("fixtures/decision_lists/version-one-only.json");
const DATA: &str = include_str!("../catalogue/decisions.json");

fn list(raw: &str) -> Vec<ListEntry> {
    let value: Value = serde_json::from_str(raw).unwrap();
    let text = |row: &Value, key: &str| row[key].as_str().map(str::to_owned);
    value["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| ListEntry { id: text(row, "id").unwrap(), kind: text(row, "type"), family: text(row, "family") })
        .collect()
}

fn ids(names: &[&str]) -> Vec<ListEntry> {
    names.iter().map(|id| ListEntry { id: (*id).to_owned(), ..ListEntry::default() }).collect()
}

fn marked(id: &str, kind: &str, family: &str) -> ListEntry {
    ListEntry { id: id.into(), kind: Some(kind.into()), family: Some(family.into()) }
}

fn picked(family: Family, entries: &[ListEntry]) -> Option<String> {
    pick(family, entries).map(|p| p.id)
}

fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => out.push(s.clone()),
        Value::Array(rows) => rows.iter().for_each(|v| strings(v, out)),
        Value::Object(map) => map.iter().for_each(|(k, v)| {
            out.push(k.clone());
            strings(v, out);
        }),
        _ => {}
    }
}

#[test]
fn the_list_has_the_seven_providers() {
    use Family::{GeminiDecision as Gemini, Jev};
    let want: [(&str, &[Family]); 8] = [
        ("vercel", &[Gemini, Jev]),
        ("cloudflare-ai-gateway", &[]),
        ("tokenrouter", &[]),
        ("openrouter", &[Gemini, Jev]),
        ("google", &[Gemini]),
        ("typesafe", &[Jev]),
        ("opencode-go", &[Gemini, Jev]),
        ("opencode", &[Gemini, Jev]),
    ];
    let data = DecisionProviders::default();
    let got: Vec<&str> = data.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(got, want.map(|(id, _)| id));
    for (id, families) in want {
        let known = catalogue::embedded().provider(id).is_some() || catalogue::added().iter().any(|p| p.id == id);
        assert!(known, "{id} is not in the catalogue");
        let served: Vec<Family> = data.provider(id).unwrap().paths.keys().copied().collect();
        assert_eq!(served, families, "{id}");
    }
    let family = |f| data.families.get(&f).map(|d| (d.wire, d.direct.as_str()));
    assert_eq!(family(Gemini), Some((DecisionWire::Gemini, "google")));
    assert_eq!(family(Jev), Some((DecisionWire::Typed, "typesafe")));
}

#[test]
fn no_model_id_is_pinned() {
    let mut found = Vec::new();
    strings(&serde_json::from_str(DATA).unwrap(), &mut found);
    let models: Vec<String> = [OPENCODE_GO, OPENROUTER].iter().flat_map(|raw| list(raw)).map(|e| e.id).collect();
    for text in found {
        assert!(!models.contains(&text), "a model id is pinned: {text}");
    }
}

#[test]
fn stems_drop_prefix_mark_and_variant() {
    let read = |id| stem(id).map(|s| (s.family, s.release));
    let number = |parts: &[u32]| Release::Number(parts.to_vec());
    assert_eq!(read("typesafe/jev-1.16"), Some((Family::Jev, number(&[1, 16]))));
    assert_eq!(read("x/jev-1.16:free"), Some((Family::Jev, number(&[1, 16]))));
    assert_eq!(read("Typesafe/JEV-1.16"), Some((Family::Jev, number(&[1, 16]))));
    assert_eq!(read("gemini-decision-2"), Some((Family::GeminiDecision, number(&[2]))));
    assert_eq!(read("~typesafe/jev-latest"), Some((Family::Jev, Release::Alias)));
    assert_eq!(read("typesafe-ai/jev"), Some((Family::Jev, Release::Alias)));
    assert_eq!(read("typesafe/jev-router"), Some((Family::Jev, Release::Router)));
}

#[test]
fn other_families_do_not_match() {
    let others: Vec<String> = [OPENCODE_GO, OPENROUTER]
        .iter()
        .flat_map(|raw| list(raw))
        .map(|e| e.id)
        .filter(|id| (id.contains("decision") || id.contains("decider")) && !id.contains("gemini-decision-"))
        .collect();
    assert!(others.len() > 10, "the recorded lists hold other decision models");
    for id in others {
        assert_eq!(stem(&id), None, "{id}");
    }
}

#[test]
fn the_type_field_decides_when_present() {
    let other = [marked("gpt-6-luna-decision", "decision", "gpt-luna")];
    assert_eq!((picked(Family::Jev, &other), picked(Family::GeminiDecision, &other)), (None, None));
    let mixed = [
        marked("jev-3", "chat", "jev"),
        marked("jev-2", "decision", "gpt-luna"),
        marked("jev-1.16", "decision", "jev"),
    ];
    assert_eq!(picked(Family::Jev, &mixed).as_deref(), Some("jev-1.16"));
}

#[test]
fn the_highest_version_wins() {
    let jev = |names: &[&str]| picked(Family::Jev, &ids(names));
    assert_eq!(jev(&["jev-1.14", "jev-1.16", "jev-1.9", "jev-1.13"]).as_deref(), Some("jev-1.16"));
    let gemini = ids(&["gemini-decision-1", "gemini-decision-2"]);
    let best = pick(Family::GeminiDecision, &gemini).unwrap();
    assert_eq!((best.id.as_str(), best.version.as_str(), best.alias), ("gemini-decision-2", "2", false));
    assert_eq!(best.family, Family::GeminiDecision);
    assert_eq!(jev(&["jev-1.16:free", "jev-1.16.0"]).as_deref(), Some("jev-1.16.0"), "equal versions: the plain id");
    assert_eq!(jev(&["jev-1.14", "jev-1.16:free"]).as_deref(), Some("jev-1.16:free"), "only the variant is listed");
}

#[test]
fn a_router_never_an_alias_only_alone() {
    let alias = pick(Family::Jev, &list(ALIAS_ONLY)).unwrap();
    assert_eq!((alias.id.as_str(), alias.version.as_str(), alias.alias), ("~typesafe/jev-latest", "", true));
    let numbered = ids(&["~typesafe/jev-latest", "typesafe/jev-router", "typesafe/jev-1.13"]);
    assert_eq!(picked(Family::Jev, &numbered).as_deref(), Some("typesafe/jev-1.13"));
    assert_eq!(picked(Family::Jev, &ids(&["typesafe/jev-router"])), None);
}

#[test]
fn recorded_lists_give_the_expected_ids() {
    let go = list(OPENCODE_GO);
    assert_eq!(picked(Family::GeminiDecision, &go).as_deref(), Some("gemini-decision-2"));
    assert_eq!(picked(Family::Jev, &go).as_deref(), Some("jev-1.16"));
    let router = list(OPENROUTER);
    assert_eq!(picked(Family::GeminiDecision, &router).as_deref(), Some("google/gemini-decision-2"));
    assert_eq!(picked(Family::Jev, &router).as_deref(), Some("typesafe/jev-1.16"));
    let one = list(VERSION_ONE_ONLY);
    assert_eq!(picked(Family::GeminiDecision, &one).as_deref(), Some("google/gemini-decision-1"));
}
