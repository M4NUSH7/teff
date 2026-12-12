//! 49-01b: the scripted tier is stored as `scripted`, `laya` is not a tier, and the crate source holds no `laya`.

use std::path::Path;
use std::sync::Arc;

use teff_gate::ask::{Asker, Use, judge_cascade_counts, judge_tier_counts, reset_scripted_counts, scripted_counts, scripted_use_counts, unknown};
use teff_gate::judge::Tier;
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

#[test]
fn scripted_serializes_as_scripted() {
    assert_eq!(serde_json::to_string(&Tier::Scripted).unwrap(), "\"scripted\"");
    assert_eq!(serde_json::from_str::<Tier>("\"scripted\"").unwrap(), Tier::Scripted);
}

#[test]
fn laya_is_not_a_tier() {
    assert!(serde_json::from_str::<Tier>("\"laya\"").is_err(), "`laya` still deserializes into a Tier");
}

#[test]
fn as_str_is_scripted() {
    assert_eq!(Tier::Scripted.as_str(), "scripted");
    assert_eq!(Tier::Remote.as_str(), "remote");
    assert_eq!(Tier::Fallback.as_str(), "fallback");
}

#[test]
fn helpers_are_renamed() {
    reset_scripted_counts();
    let ask = Asker::scripted(Arc::new(|_, _, qs| {
        qs.iter()
            .enumerate()
            .map(|(i, _)| if i == 0 { Answer { decoded: Decoded::Noul(true), probabilities: vec![0.9], checkpoint: "fixture".into(), cached: false } } else { unknown(0) })
            .collect()
    }));
    let card = Card { text: "small task".into() };
    let q = Question { kind: Kind::Noul, text: "needs a plan?".into(), options: vec![] };
    ask.ask(Use::NeedsPlan, &card, &[q.clone(), q]);
    assert_eq!(scripted_counts(), (2, 1), "the fixture run left no count to reset");
    reset_scripted_counts();
    assert_eq!(scripted_counts(), (0, 0));
    assert!(scripted_use_counts().is_empty());
    assert!(judge_tier_counts().is_empty());
    assert!(judge_cascade_counts().is_empty());
}

fn walk(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(&path, found);
        } else {
            found.push(path);
        }
    }
}

#[test]
fn source_has_no_laya() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    walk(&root.join("src"), &mut files);
    assert!(files.len() > 5, "the scan found only {} files", files.len());
    let mut hits = Vec::new();
    for path in files {
        let shown = path.strip_prefix(root).unwrap().display().to_string().replace('\\', "/");
        if shown.to_lowercase().contains("laya") {
            hits.push(format!("{shown}: the file name says laya"));
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        for (n, line) in text.lines().enumerate() {
            if line.to_lowercase().contains("laya") {
                hits.push(format!("{shown}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    assert!(hits.is_empty(), "{} laya hits, first:\n{}", hits.len(), hits[..hits.len().min(12)].join("\n"));
}
