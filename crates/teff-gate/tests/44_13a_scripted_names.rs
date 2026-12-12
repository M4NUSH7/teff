//! 44-13a: the scripted names replace the old ones and the crate holds no `laya` identifier.

use std::path::Path;
use std::sync::Arc;

use teff_gate::ask::{Asker, ScriptedUseCount, TierCount, Use, reset_scripted_counts, scripted_counts, scripted_use_counts, unknown};
use teff_gate::judge::{JudgeMode, Tier};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

const THIS_FILE: &str = "44_13a_scripted_names.rs";

#[test]
fn new_names_exist_and_count() {
    reset_scripted_counts();
    let ask = Asker::scripted(Arc::new(|_, _, qs| {
        qs.iter().enumerate().map(|(i, _)| if i == 0 {
            Answer { decoded: Decoded::Noul(true), probabilities: vec![0.9], checkpoint: "fixture".into(), cached: false }
        } else { unknown(0) }).collect()
    }));
    let card = Card { text: "small task".into() };
    let q = Question { kind: Kind::Noul, text: "needs a plan?".into(), options: vec![] };
    let answers = ask.ask(Use::NeedsPlan, &card, &[q.clone(), q]);
    assert_eq!(answers[0].decoded, Decoded::Noul(true));
    assert_eq!(answers[1].decoded, Decoded::Unknown);
    assert_eq!(scripted_counts(), (2, 1));
    assert_eq!(scripted_use_counts(), vec![(Use::NeedsPlan, ScriptedUseCount { questions: 2, unknown: 1, skipped: 0 })]);
    reset_scripted_counts();
    assert_eq!(scripted_counts(), (0, 0));
    assert!(scripted_use_counts().is_empty());
    let mut total = tier([1, 2, 3, 4, 5]);
    total += tier([10, 20, 30, 40, 50]);
    assert_eq!(total, tier([11, 22, 33, 44, 55]));
}

// Built field by field so the literal compiles both beside and after the old fields.
fn tier(values: [u64; 5]) -> TierCount {
    let mut count = TierCount::default();
    set_tier(&mut count, values);
    count
}

fn set_tier(count: &mut TierCount, [remote, scripted, fallback, remote_unknown, scripted_unknown]: [u64; 5]) {
    count.remote = remote;
    count.scripted = scripted;
    count.fallback = fallback;
    count.remote_unknown = remote_unknown;
    count.scripted_unknown = scripted_unknown;
}

#[test]
fn stored_value_is_unchanged() {
    assert_eq!(Tier::Scripted.as_str(), "scripted");
    assert_eq!(serde_json::to_string(&Tier::Scripted).unwrap(), "\"scripted\"");
    assert_eq!(serde_json::from_str::<Tier>("\"scripted\"").unwrap(), Tier::Scripted);
}

#[test]
fn judge_mode_refuses_laya() {
    assert!(serde_json::from_str::<JudgeMode>("\"laya\"").is_err());
    for (text, mode) in [("auto", JudgeMode::Auto), ("remote", JudgeMode::Remote), ("off", JudgeMode::Off)] {
        assert_eq!(serde_json::from_str::<JudgeMode>(&format!("\"{text}\"")).unwrap(), mode);
    }
}

fn walk(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        found.push(path.clone());
        if path.is_dir() {
            walk(&path, found);
        }
    }
}

#[test]
fn crate_has_no_laya_identifier() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut paths = Vec::new();
    for dir in ["src", "tests"] {
        walk(&root.join(dir), &mut paths);
    }
    let mut hits = Vec::new();
    let mut scanned = 0;
    for path in paths {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        // The 49 frozen tests name the old tier on purpose.
        if name == THIS_FILE || name.starts_with("49_") {
            continue;
        }
        let shown = path.strip_prefix(root).unwrap().display().to_string().replace('\\', "/");
        if name.to_lowercase().contains("laya") {
            hits.push(format!("{shown}: the file name says laya"));
        }
        if !path.is_file() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        scanned += 1;
        for (n, line) in text.lines().enumerate() {
            if line.to_lowercase().contains("laya") && !line.contains("\"laya\"") && !line.contains("'laya'") {
                hits.push(format!("{shown}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    assert!(scanned > 10, "the scan found only {scanned} files");
    assert!(hits.is_empty(), "{} laya hits, first:\n{}", hits.len(), hits[..hits.len().min(12)].join("\n"));
}
