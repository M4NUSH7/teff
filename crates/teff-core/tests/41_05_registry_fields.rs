use teff_core::config::rules::ValueKind;
use teff_core::config::schema::{Key, Missing, Registry, Tier, apply_tiers};

fn key(path: &'static str) -> Key {
    Key::config(path, ValueKind::Bool, "doc")
}

fn complete(path: &'static str) -> Key {
    let mut k = key(path);
    k.tier = Some(Tier::Everyday);
    k.help = "help".into();
    k.why = "why".into();
    k.example = "example".into();
    k
}

fn entry(path: &str, tier: &str) -> String {
    format!("[[key]]\npath = \"{path}\"\ntier = \"{tier}\"\nhelp = \"h {path}\"\nwhy = \"w {path}\"\nexample = \"e {path}\"\n\n")
}

fn miss(path: &str, field: &'static str) -> Missing {
    Missing { path: path.into(), field }
}

fn error_of(keys: Vec<Key>, text: &str) -> String {
    match apply_tiers(keys, text) {
        Ok(_) => panic!("expected an error for:\n{text}"),
        Err(message) => message,
    }
}

#[test]
fn tier_words_round_trip() {
    for (word, tier) in [("everyday", Tier::Everyday), ("advanced", Tier::Advanced), ("file", Tier::File)] {
        assert_eq!(Tier::parse(word), Some(tier));
        assert_eq!(tier.as_str(), word);
    }
    assert_eq!(Tier::parse("Everyday"), None);
    assert_eq!(Tier::parse("hidden"), None);
    assert_eq!(Tier::parse(""), None);
}

#[test]
fn about_sets_the_four_fields() {
    let fresh = key("a.one");
    assert_eq!((fresh.tier, fresh.help.as_str(), fresh.why.as_str(), fresh.example.as_str()), (None, "", "", ""));
    let k = Key::config("a.one", ValueKind::Bool, "doc").about(Tier::File, "h", "w", "e");
    assert_eq!(k.tier, Some(Tier::File));
    assert_eq!((k.help.as_str(), k.why.as_str(), k.example.as_str()), ("h", "w", "e"));
    assert_eq!(k.path, "a.one");
}

#[test]
fn a_complete_key_is_not_missing() {
    let registry = Registry::from_keys(vec![complete("a.one")]);
    assert!(registry.missing().is_empty());
}

#[test]
fn a_key_without_a_tier_is_reported() {
    let mut k = complete("a.one");
    k.tier = None;
    let registry = Registry::from_keys(vec![complete("a.two"), k]);
    assert_eq!(registry.missing(), vec![miss("a.one", "tier")]);
}

#[test]
fn blank_fields_are_reported_in_order() {
    let mut k = complete("a.one");
    k.help = "  ".into();
    k.example = String::new();
    let registry = Registry::from_keys(vec![k, key("a.two")]);
    let missing = registry.missing();
    assert_eq!(&missing[..2], &[miss("a.one", "help"), miss("a.one", "example")]);
    assert_eq!(&missing[2..], &[miss("a.two", "tier"), miss("a.two", "help"), miss("a.two", "why"), miss("a.two", "example")]);
}

#[test]
fn apply_sets_fields_by_path_and_keeps_others() {
    let own = key("a.own").about(Tier::File, "own help", "own why", "own example");
    let keys = vec![key("a.one"), key("a.two"), key("a.*.size"), own.clone(), key("a.over").about(Tier::File, "x", "y", "z")];
    let text = format!("# header\n{}{}{}", entry("a.two", "advanced"), entry("a.*.size", "everyday"), entry("a.over", "everyday"));
    let out = apply_tiers(keys, &text).expect("valid data");
    assert_eq!(out.len(), 5);
    let by = |path: &str| out.iter().find(|k| k.path == path).unwrap_or_else(|| panic!("no key {path}"));
    assert_eq!(by("a.two").tier, Some(Tier::Advanced));
    assert_eq!(by("a.two").help, "h a.two");
    assert_eq!(by("a.two").why, "w a.two");
    assert_eq!(by("a.two").example, "e a.two");
    assert_eq!(by("a.*.size").tier, Some(Tier::Everyday));
    assert_eq!(by("a.over").tier, Some(Tier::Everyday));
    assert_eq!(by("a.over").help, "h a.over");
    assert_eq!(by("a.own"), &own);
    assert_eq!(by("a.one").tier, None);
    assert!(by("a.one").help.is_empty() && by("a.one").why.is_empty() && by("a.one").example.is_empty());
    let missing = Registry::from_keys(out.clone()).missing();
    assert_eq!(missing.len(), 4);
    assert!(missing.iter().all(|m| m.path == "a.one"));
}

#[test]
fn apply_rejects_bad_data_with_a_named_error() {
    let keys = || vec![key("a.one"), key("a.two")];
    let unknown = error_of(keys(), &entry("a.nope", "file"));
    assert!(unknown.contains("a.nope"), "{unknown}");
    let twice = error_of(keys(), &format!("{}{}", entry("a.one", "file"), entry("a.one", "advanced")));
    assert!(twice.contains("a.one") || twice.contains("duplicate"), "{twice}");
    let bad_tier = error_of(keys(), &entry("a.one", "hidden"));
    assert!(bad_tier.contains("hidden") || bad_tier.contains("a.one"), "{bad_tier}");
    let no_why = error_of(keys(), "[[key]]\npath = \"a.one\"\ntier = \"file\"\nhelp = \"h\"\nexample = \"e\"\n");
    assert!(no_why.contains("why") || no_why.contains("a.one"), "{no_why}");
    let broken = error_of(keys(), "[[key]\npath = ");
    assert!(!broken.is_empty());
    let not_text = error_of(keys(), "[[key]]\npath = \"a.one\"\ntier = \"file\"\nhelp = 3\nwhy = \"w\"\nexample = \"e\"\n");
    assert!(not_text.contains("help") || not_text.contains("a.one"), "{not_text}");
}

#[test]
fn the_built_in_registry_still_builds_and_renders() {
    let registry = Registry::builtin();
    assert!(!registry.all().is_empty());
    let fields: Vec<&str> = registry.missing().iter().map(|m| m.field).collect();
    assert!(fields.iter().all(|f| ["tier", "help", "why", "example"].contains(f)));
    let table = registry.render(true);
    let mut lines = table.lines();
    let header = lines.next().expect("header row");
    assert_eq!(header.matches(" | ").count(), 7, "{header}");
    assert_eq!(lines.next(), Some("|---|---|---|---|---|---|---|---|"));
}
