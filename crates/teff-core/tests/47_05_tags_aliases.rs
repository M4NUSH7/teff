//! Tag aliases in `sot.toml` and the tagging functions built on them (47-05).

use std::sync::{Arc, Mutex};

use teff_core::memory::tagging::{globs_for, pick_tags, resolve_phrase, tags_by_path, tags_for_span};
use teff_core::sot::{Keyword, SotError, Vocabulary};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

const BASE: &str = "[[keyword]]\nname = \"BILLING\"\ndescription = \"invoices and payments\"\n\n";

/// One request the scripted asker saw: the use, the card text and the question texts.
type Seen = Arc<Mutex<Vec<(Use, String, Vec<Question>)>>>;

fn kw(name: &str, active: bool, paths: &[&str]) -> Keyword {
    Keyword {
        name: name.into(),
        description: format!("about {name}"),
        active,
        paths: paths.iter().map(|p| (*p).to_string()).collect(),
    }
}

fn vocab(keywords: &[Keyword]) -> Vocabulary {
    let mut v = Vocabulary::default();
    for k in keywords {
        v.add(k.clone()).unwrap();
    }
    v
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn answer(p: Option<f32>) -> Answer {
    match p {
        Some(p) => Answer { probabilities: vec![p], decoded: Decoded::Noul(p >= 0.5), checkpoint: "test".into(), cached: false },
        None => Answer { probabilities: vec![], decoded: Decoded::Unknown, checkpoint: "none".into(), cached: false },
    }
}

/// An asker that records every request and answers question `i` with `probabilities[i]`.
fn scripted(probabilities: Vec<Option<f32>>) -> (Arc<Asker>, Seen) {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let asker = Asker::scripted(Arc::new(move |use_, card: &Card, qs: &[Question]| {
        log.lock().unwrap().push((use_, card.text.clone(), qs.to_vec()));
        (0..qs.len()).map(|i| answer(probabilities.get(i).copied().flatten())).collect()
    }));
    (Arc::new(asker), seen)
}

fn decision_layer() -> Vocabulary {
    Vocabulary::parse(
        "[[keyword]]\nname = \"DECISIONS\"\ndescription = \"the decision layer\"\naliases = [\"decision layer\", \"decisions record\"]\npaths = [\"src/decisions/**\"]\n\n\
         [[keyword]]\nname = \"AUTH\"\ndescription = \"login and sessions\"\npaths = [\"src/auth/**\"]\n\n\
         [[keyword]]\nname = \"LEGACY\"\ndescription = \"old code\"\nstate = \"inactive\"\naliases = [\"old stuff\"]\n",
    )
    .unwrap()
}

fn rejected(extra: &str) -> (u32, u32, String) {
    match Vocabulary::parse(&format!(
        "{BASE}[[keyword]]\nname = \"DECISIONS\"\ndescription = \"the decision layer\"\n{extra}\n"
    )) {
        Err(SotError::File { line, column, message }) => (line, column, message),
        Err(other) => panic!("not a positioned error: {other}"),
        Ok(_) => panic!("accepted: {extra}"),
    }
}

#[test]
fn aliases_parse_and_are_validated() {
    let v = Vocabulary::parse(&format!(
        "{BASE}[[keyword]]\nname = \"DECISIONS\"\ndescription = \"the decision layer\"\naliases = [\"decision layer\", \"decisions-layer\"]\n"
    ))
    .unwrap();
    assert_eq!(v.aliases("DECISIONS"), ["decision layer", "decisions-layer"]);
    assert!(v.aliases("BILLING").is_empty(), "a missing key is no alias");
    assert!(v.aliases("NOPE").is_empty());

    let alias_line = 8;
    let twelve: Vec<String> = (0..12).map(|i| format!("\"alias {i}\"")).collect();
    let thirteen: Vec<String> = (0..13).map(|i| format!("\"alias {i}\"")).collect();
    let cases = [
        ("aliases = [\"billing\"]".to_string(), Some("billing")),
        ("aliases = [\"nightly\", \"nightly\"]".to_string(), Some("nightly")),
        ("aliases = [\"q\"]".to_string(), None),
        (format!("aliases = [\"{}\"]", "z".repeat(41)), None),
        (format!("aliases = [{}]", thirteen.join(", ")), None),
        ("aliases = [1]".to_string(), None),
        ("aliases = \"not a list\"".to_string(), None),
    ];
    for (extra, named) in cases {
        let (line, column, message) = rejected(&extra);
        assert_eq!((line, column > 0), (alias_line, true), "{extra}: {message}");
        if let Some(alias) = named {
            assert!(message.contains(alias), "{message}");
        }
    }
    assert!(Vocabulary::parse(&format!(
        "{BASE}[[keyword]]\nname = \"DECISIONS\"\ndescription = \"the decision layer\"\naliases = [{}]\n",
        twelve.join(", ")
    ))
    .is_ok());
    let clash = Vocabulary::parse(&format!(
        "{BASE}[[keyword]]\nname = \"A\"\ndescription = \"a\"\naliases = [\"shared\"]\n\n[[keyword]]\nname = \"B\"\ndescription = \"b\"\naliases = [\"shared\"]\n"
    ));
    assert!(matches!(clash, Err(SotError::File { .. })), "an alias of another keyword is refused");
}

#[test]
fn aliases_survive_save() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join(".teff")).unwrap();
    std::fs::write(
        root.join(".teff/sot.toml"),
        "# keep this comment\n[[keyword]]\nname = \"DECISIONS\"\ndescription = \"the decision layer\"\naliases = [\"decision layer\"]\n",
    )
    .unwrap();
    let mut v = Vocabulary::load(root).unwrap();
    v.add(kw("NEWONE", true, &["src/new/**"])).unwrap();
    v.save(root).unwrap();
    let text = std::fs::read_to_string(root.join(".teff/sot.toml")).unwrap();
    assert!(text.contains("# keep this comment"), "{text}");
    assert!(text.contains("aliases = [\"decision layer\"]"), "{text}");
    let again = Vocabulary::load(root).unwrap();
    assert_eq!(again.aliases("DECISIONS"), ["decision layer"]);
    assert!(again.aliases("NEWONE").is_empty());
}

#[test]
fn tags_by_path_is_sorted_union_of_active_keywords() {
    let v = vocab(&[
        kw("BILLING", true, &["src/billing/**"]),
        kw("AUTH", true, &["src/auth/**"]),
        kw("LEGACY", false, &["src/auth/**"]),
    ]);
    assert_eq!(
        tags_by_path(&v, &strings(&["src/billing/x.rs", "src/auth/y.rs", "src/auth/z.rs"])),
        ["AUTH", "BILLING"]
    );
    assert!(tags_by_path(&v, &strings(&["README.md"])).is_empty());
    assert!(tags_by_path(&v, &[]).is_empty());
}

#[test]
fn resolve_phrase_matches_names_and_aliases() {
    let v = decision_layer();
    assert_eq!(resolve_phrase(&v, "the Decision Layer work"), ["DECISIONS"]);
    assert_eq!(resolve_phrase(&v, "the decision-layer work"), ["DECISIONS"], "- and space are alike");
    assert_eq!(resolve_phrase(&v, "why did AUTH change"), ["AUTH"]);
    assert_eq!(resolve_phrase(&v, "auth and the decision layer"), ["AUTH", "DECISIONS"], "sorted");
    assert_eq!(resolve_phrase(&v, "decision layer, decisions record and decision layer"), ["DECISIONS"], "deduplicated");
    assert!(resolve_phrase(&v, "the decision layers work").is_empty(), "no partial-word hit");
    assert!(resolve_phrase(&v, "the author of the redecision layer").is_empty());
    assert!(resolve_phrase(&v, "old stuff and LEGACY").is_empty(), "an inactive keyword is left out");
}

#[test]
fn globs_for_unions_in_file_order() {
    let v = vocab(&[
        kw("ALPHA", true, &["src/a/**", "shared/**"]),
        kw("BETA", true, &["src/b/**", "shared/**"]),
        kw("GAMMA", false, &["src/c/**"]),
    ]);
    assert_eq!(
        globs_for(&v, &strings(&["BETA", "ALPHA", "NOPE", "GAMMA"])),
        ["src/a/**", "shared/**", "src/b/**"]
    );
    assert!(globs_for(&v, &strings(&["NOPE"])).is_empty());
    assert!(globs_for(&v, &[]).is_empty());
}

#[test]
fn pick_tags_makes_one_request_with_a_question_per_keyword() {
    let v = decision_layer();
    let (asker, seen) = scripted(vec![Some(0.9), Some(0.1)]);
    let _ = pick_tags(&asker, &v, "we reworked the decision layer today");
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "one request");
        let (use_, card, questions) = &seen[0];
        assert_eq!(*use_, Use::SotKeyword);
        assert!(card.contains("we reworked the decision layer today"), "{card}");
        assert_eq!(questions.len(), 2, "one question per active keyword");
        assert!(questions.iter().all(|q| q.kind == Kind::Noul));
        let first = &questions[0].text;
        assert!(first.starts_with("topic:"), "{first}");
        assert!(first.contains("DECISIONS") && first.contains("the decision layer"), "{first}");
        assert!(first.contains("decision layer") && first.contains("decisions record"), "{first}");
        assert!(questions[1].text.contains("AUTH") && questions[1].text.contains("login and sessions"));
        assert!(!questions[1].text.contains("Also called"), "no aliases, no sentence");
    }

    let many: Vec<Keyword> = (0..13).map(|i| kw(&format!("K{i}"), true, &[])).collect();
    let (asker, seen) = scripted(vec![]);
    let _ = pick_tags(&asker, &vocab(&many), "any text");
    let sizes: Vec<usize> = seen.lock().unwrap().iter().map(|s| s.2.len()).collect();
    assert_eq!(sizes, [12, 1], "items of 12 questions per card");
}

#[test]
fn pick_tags_keeps_probability_at_or_above_point_three() {
    let v = vocab(&[kw("ALPHA", true, &[]), kw("BETA", true, &[]), kw("GAMMA", true, &[]), kw("DELTA", true, &[])]);
    let (asker, _) = scripted(vec![Some(0.29), Some(0.30), None, Some(0.95)]);
    assert_eq!(pick_tags(&asker, &v, "some text"), ["BETA", "DELTA"]);
}

#[test]
fn pick_tags_falls_back_to_phrase_resolution_without_a_model() {
    let v = decision_layer();
    let asker = Asker::new(Arc::new(|s| s.split_whitespace().count()), None);
    assert!(!asker.has_model_tier());
    let text = "notes on the decision layer";
    assert_eq!(pick_tags(&asker, &v, text), ["DECISIONS"]);
    assert_eq!(pick_tags(&asker, &v, text), resolve_phrase(&v, text));
    let (all_unknown, _) = asker_unknown();
    assert_eq!(pick_tags(&all_unknown, &v, text), ["DECISIONS"], "every answer unknown also falls back");
}

fn asker_unknown() -> (Arc<Asker>, Seen) {
    scripted(vec![None, None, None])
}

#[test]
fn tags_for_span_asks_only_when_the_path_rule_finds_nothing() {
    let v = decision_layer();
    let (asker, seen) = scripted(vec![Some(0.1), Some(0.9)]);
    let tagged = tags_for_span(Some(&asker), &v, &strings(&["src/decisions/mod.rs"]), "a span about login");
    assert_eq!(tagged, ["DECISIONS"], "the path rule wins");
    assert_eq!(seen.lock().unwrap().len(), 0, "a path-tagged span makes no request");
    let untagged = tags_for_span(Some(&asker), &v, &strings(&["README.md"]), "a span about login");
    assert_eq!(untagged, ["AUTH"]);
    assert_eq!(seen.lock().unwrap().len(), 1, "an untagged span makes one request");
    let no_asker = tags_for_span(None, &v, &strings(&["README.md"]), "the decision layer again");
    assert_eq!(no_asker, ["DECISIONS"]);
    assert_eq!(seen.lock().unwrap().len(), 1);
}
