//! The index in the cached prefix: one line per enabled skill, name order, hooks of at most 15
//! words, and 27 skills shaped like the measured set under 1,000 tokens.

use crate::skills_support as support;

use std::sync::Arc;

use support::*;
use teff_core::context::{PrefixPart, PrefixSlot};
use teff_core::skills::{INDEX_HEADER, IndexPart, Skills};
use teff_core::tokens;
use teff_store::TeffHome;

fn home(tmp: &tempfile::TempDir) -> TeffHome {
    TeffHome::at(tmp.path().join("teff-home"))
}

#[test]
fn one_line_per_enabled_skill_in_name_order() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    write_skill(&home.skills(), "zeta", "zeta", "Z skill. More text.", "", "z");
    write_skill(&home.skills(), "alpha", "alpha", "A skill.", "hook: Do the alpha thing\n", "a");
    write_skill(&home.skills(), "mid", "mid", "M skill.", "invocation: user\n", "m");
    let (skills, _) = Skills::load(&home, &root, &["mid".to_string(), "workflow-reference".to_string()]);
    assert_eq!(skills.index(), "skills (invoke with the skill tool):\nalpha: Do the alpha thing\nzeta: Z skill");
    assert_eq!(INDEX_HEADER, "skills (invoke with the skill tool):");
}

#[test]
fn no_enabled_skill_gives_no_index() {
    let tmp = tempfile::tempdir().unwrap();
    let (skills, _) = Skills::load(&home(&tmp), &tmp.path().join("proj"), &["workflow-reference".to_string()]);
    assert_eq!(skills.index(), "");
}

#[test]
fn twenty_seven_skills_cost_under_a_thousand_tokens_and_every_hook_fits_fifteen_words() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    install_valid(&home);
    let (skills, warnings) = Skills::load(&home, &root, &["workflow-reference".to_string()]);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(skills.enabled().count(), 27);
    for s in skills.enabled() {
        let n = tokens::count(&s.description);
        assert!((100..=400).contains(&n), "{}: {n} tokens in the description", s.name);
        assert!(s.hook.split_whitespace().count() <= 15, "{}", s.name);
    }
    let index = skills.index();
    assert_eq!(index.lines().count(), 28);
    let cost = tokens::count(&index);
    assert!(cost < 1000, "{cost} tokens");
    let names: Vec<_> = index.lines().skip(1).map(|l| l.split(':').next().unwrap().to_string()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "name order");
}

#[test]
fn the_prefix_part_is_block_three_order_ten() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    install_valid(&home);
    let (skills, _) = Skills::load(&home, &root, &[]);
    let part = IndexPart::new(Arc::new(skills));
    assert_eq!((part.slot(), part.order()), (PrefixSlot::Session, 10));
}
