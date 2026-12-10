//! Shared setup for the `skills_*` tests: the fixture skills copied into a home, skills written
//! inline, and scripted judge answers. Included with `#[path]`.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use teff_gate::ask::Asker;
use teff_gate::protocol::{Answer, Card, Decoded, Question};
use teff_store::TeffHome;

pub fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("skills")
}

pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The 27 valid fixture skills in `home`'s skills folder.
pub fn install_valid(home: &TeffHome) {
    copy_dir(&fixtures().join("valid"), &home.skills());
}

/// `<folder>/<dir>/SKILL.md` with `extra` lines in the frontmatter after the description.
pub fn write_skill(folder: &Path, dir: &str, name: &str, description: &str, extra: &str, body: &str) -> PathBuf {
    let path = folder.join(dir);
    std::fs::create_dir_all(&path).unwrap();
    let text = format!("---\nname: {name}\ndescription: {description}\n{extra}---\n{body}\n");
    std::fs::write(path.join("SKILL.md"), text).unwrap();
    path
}

pub fn choice(i: usize) -> Answer {
    Answer { probabilities: vec![0.9], decoded: Decoded::Choice(i), checkpoint: "test".into(), cached: false }
}

pub fn unknown() -> Answer {
    Answer { probabilities: vec![0.5], decoded: Decoded::Unknown, checkpoint: "test".into(), cached: false }
}

/// An asker whose answer to the one question comes from `f(card text)`.
pub fn asker(f: impl Fn(&str) -> Answer + Send + Sync + 'static) -> Arc<Asker> {
    Arc::new(Asker::scripted(Arc::new(move |_use, card: &Card, qs: &[Question]| qs.iter().map(|_| f(&card.text)).collect())))
}
