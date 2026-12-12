//! Discovery from both folders, project over global, malformed frontmatter skipped with a
//! warning, the YAML-subset constructs, hook cutting, the content hash and disabled names.

use crate::skills_support as support;

use sha2::{Digest, Sha256};
use support::*;
use teff_core::skills::{Invocation, Scope, Skills, folder_hash_runs};
use teff_store::{Library, ProjectRef, TeffHome};

fn home(tmp: &tempfile::TempDir) -> TeffHome {
    TeffHome::at(tmp.path().join("teff-home"))
}

#[test]
fn both_folders_are_read_and_the_project_wins() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    write_skill(&home.skills(), "alpha", "alpha", "global alpha", "", "g body");
    write_skill(&home.skills(), "beta", "beta", "global beta", "", "b body");
    write_skill(&root.join(".teff").join("skills"), "alpha", "alpha", "project alpha", "", "p body");
    let (skills, warnings) = Skills::load(&home, &root, &[]);
    assert!(warnings.is_empty(), "{warnings:?}");
    let names: Vec<_> = skills.enabled().filter(|s| s.name != "workflow-reference").map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["alpha", "beta"]);
    let alpha = skills.get("alpha").unwrap();
    assert_eq!(
        (alpha.scope, alpha.description.as_str(), alpha.body.as_str()),
        (Scope::Project, "project alpha", "p body")
    );
    assert_eq!(skills.get("beta").unwrap().scope, Scope::Global);
}

#[test]
fn the_two_teff_folders_follow_precedence_as_the_winner_is_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let user_home = tmp.path().join("user-home");
    let home = TeffHome::at_with_user_home(tmp.path().join("override"), &user_home);
    let root = tmp.path().join("project");
    assert_eq!(home.user_home(), Some(user_home.as_path()));
    let folders = [(home.skills(), Scope::Global), (root.join(".teff/skills"), Scope::Project)];
    for (i, (folder, _)) in folders.iter().enumerate() {
        write_skill(folder, "same", "same", &format!("source {i}"), "", &format!("body {i}"));
        std::fs::write(folder.join("archive.zip"), "not a directory").unwrap();
        std::fs::create_dir(folder.join("empty")).unwrap();
    }
    for i in (0..folders.len()).rev() {
        let (skills, warnings) = Skills::load(&home, &root, &[]);
        assert!(warnings.is_empty(), "source {i}: {warnings:?}");
        assert_eq!(skills.all().filter(|s| s.name != "workflow-reference").count(), 1);
        let skill = skills.get("same").unwrap();
        assert_eq!(skill.scope, folders[i].1);
        assert_eq!(skill.dir, folders[i].0.join("same"));
        assert_eq!(skill.description, format!("source {i}"));
        assert_eq!(skill.body, format!("body {i}"));
        std::fs::remove_dir_all(&folders[i].0).unwrap();
    }
    let (skills, warnings) = Skills::load(&home, &root, &[]);
    assert_eq!(skills.all().filter(|s| s.name != "workflow-reference").count(), 0);
    assert!(warnings.is_empty(), "missing folders: {warnings:?}");
}

#[test]
fn skills_load_from_teff_folders_and_not_from_other_tools_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let user_home = tmp.path().join("user-home");
    let home = TeffHome::at_with_user_home(user_home.join(".teff"), &user_home);
    let root = tmp.path().join("project");
    let loaded = [(home.skills(), Scope::Global), (root.join(".teff/skills"), Scope::Project)];
    let ignored = [
        user_home.join(".agents-extra/skills"),
        user_home.join(".agents/skills"),
        root.join(".agents-extra/skills"),
        root.join(".agents/skills"),
    ];
    for (i, folder) in loaded.iter().map(|(f, _)| f).chain(&ignored).enumerate() {
        let name = format!("skill-{i}");
        write_skill(folder, &name, &name, "A distinct skill.", "", "body");
    }
    let (skills, warnings) = Skills::load(&home, &root, &[]);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(skills.all().filter(|s| s.name != "workflow-reference").count(), loaded.len());
    for (i, (folder, scope)) in loaded.iter().enumerate() {
        let skill = skills.get(&format!("skill-{i}")).unwrap();
        assert_eq!(skill.scope, *scope);
        assert_eq!(skill.dir, folder.join(format!("skill-{i}")));
    }
    for i in loaded.len()..loaded.len() + ignored.len() {
        assert!(skills.get(&format!("skill-{i}")).is_none(), "skill-{i} came from a folder that is no longer read");
    }
}

#[test]
fn an_explicit_home_does_not_infer_user_folders_from_its_parent() {
    let tmp = tempfile::tempdir().unwrap();
    let user_home = tmp.path().join("user-home");
    let home = TeffHome::at(user_home.join(".teff"));
    let root = tmp.path().join("project");
    assert_eq!(home.user_home(), None);
    for folder in [user_home.join(".agents-extra/skills"), user_home.join(".agents/skills")] {
        write_skill(&folder, "outside", "outside", "Must not load.", "", "outside");
    }
    write_skill(&home.skills(), "inside", "inside", "Explicit global folder.", "", "inside");
    let (skills, warnings) = Skills::load(&home, &root, &[]);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(skills.all().filter(|s| s.name != "workflow-reference").count(), 1);
    assert!(skills.get("outside").is_none());
    assert_eq!(skills.get("inside").unwrap().scope, Scope::Global);
}

#[test]
fn a_project_folder_that_is_the_global_folder_is_read_once_and_stays_global() {
    let tmp = tempfile::tempdir().unwrap();
    let user_home = tmp.path().join("user-home");
    let home = TeffHome::at_with_user_home(user_home.join(".teff"), &user_home);
    write_skill(&user_home.join(".agents-extra/skills"), "mine", "mine", "Not read.", "", "other");
    write_skill(&home.skills(), "teff", "teff", "A user skill.", "", "teff");
    std::fs::create_dir_all(user_home.join("sub")).unwrap();
    for root in [user_home.clone(), user_home.join("sub").join("..")] {
        let (skills, warnings) = Skills::load(&home, &root, &[]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(skills.all().filter(|s| s.name != "workflow-reference").count(), 1);
        assert_eq!(skills.get("teff").unwrap().scope, Scope::Global);
        assert!(skills.get("mine").is_none());
    }
}

#[test]
fn a_malformed_skill_is_skipped_with_a_warning_and_the_rest_load() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    install_valid(&home);
    copy_dir(&fixtures().join("malformed"), &home.skills());
    write_skill(
        &home.skills(),
        "nested-map",
        "nested-map",
        "Malformed known field.",
        "hook: {nested: map}\n",
        "body",
    );
    write_skill(
        &home.skills(),
        "block-list",
        "block-list",
        "Malformed known field.",
        "hook:\n  - nested\n",
        "body",
    );
    let (skills, warnings) = Skills::load(&home, &root, &[]);
    assert_eq!(skills.all().filter(|s| s.name != "workflow-reference").count(), 27);
    assert_eq!(warnings.len(), 7, "{warnings:?}");
    for bad in [
        "nested-map",
        "no-name",
        "bad-name",
        "no-description",
        "bad-invocation",
        "unclosed",
        "block-list",
    ] {
        assert!(warnings.iter().any(|w| w.contains(bad) && w.contains("skipped")), "{bad}: {warnings:?}");
        assert!(skills.get(bad).is_none(), "{bad}");
    }
}

#[test]
fn the_yaml_subset_constructs_are_read() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    install_valid(&home);
    let (skills, warnings) = Skills::load(&home, &root, &[]);
    assert!(warnings.is_empty(), "{warnings:?}");
    let docker = skills.get("docker-compose").unwrap();
    assert_eq!(docker.hook, "Run and debug multi-container setups from compose files", "a quoted scalar");
    assert_eq!((docker.invocation, docker.command), (Invocation::Auto, true), "the defaults");
    assert!(
        docker
            .description
            .starts_with("Use this skill when the work involves container, compose or dockerfile."),
        "a > block"
    );
    assert_eq!(skills.get("terraform-plan").unwrap().invocation, Invocation::User);
    assert!(!skills.get("git-rebase").unwrap().command);
    assert!(
        skills.get("postgres-migrations").unwrap().description.contains('\n'),
        "a | block keeps its line breaks"
    );
    assert!(
        skills.get("kubernetes-rollout").is_some(),
        "unknown keys, a list and a quoted value are ignored"
    );
    assert_eq!(
        skills.get("redis-caching").unwrap().hook,
        "Use this skill when the work involves redis, cache-aside or ttl",
        "no hook: the first sentence of the description"
    );
}

#[test]
fn a_hook_is_cut_to_fifteen_words() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    let long = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen";
    write_skill(&home.skills(), "wordy", "wordy", "A description.", &format!("hook: {long}\n"), "body");
    let (skills, _) = Skills::load(&home, &root, &[]);
    assert_eq!(
        skills.get("wordy").unwrap().hook,
        "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen"
    );
}

#[test]
fn the_hash_is_the_sha256_of_skill_md_and_follows_its_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    let dir = write_skill(&home.skills(), "hashed", "hashed", "Hash me.", "", "first");
    let (skills, _) = Skills::load(&home, &root, &[]);
    let expected: String = Sha256::digest(std::fs::read(dir.join("SKILL.md")).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(skills.get("hashed").unwrap().hash, expected);
    write_skill(&home.skills(), "hashed", "hashed", "Hash me.", "", "second");
    let (again, _) = Skills::load(&home, &root, &[]);
    assert_ne!(again.get("hashed").unwrap().hash, expected);
}

#[test]
fn disabled_names_stay_discovered_but_are_not_enabled() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    install_valid(&home);
    let off = ["git-rebase".to_string(), "not-a-skill".to_string()];
    let (skills, _) = Skills::load(&home, &root, &off);
    assert_eq!(skills.all().filter(|s| s.name != "workflow-reference").count(), 27);
    assert_eq!(skills.enabled().filter(|s| s.name != "workflow-reference").count(), 26);
    assert!(skills.get("git-rebase").is_none() && !skills.is_enabled("git-rebase"));
    assert!(skills.index().lines().all(|l| !l.starts_with("git-rebase:")));
    assert!(
        skills.candidates("rebase fixup squash reflog", 3).is_empty(),
        "a disabled skill is never a candidate"
    );
}

#[test]
fn two_skills_with_one_name_in_one_folder_warn_and_the_first_folder_wins() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    write_skill(&home.skills(), "a-dir", "same", "first", "", "one");
    write_skill(&home.skills(), "b-dir", "same", "second", "", "two");
    let (skills, warnings) = Skills::load(&home, &root, &[]);
    assert_eq!(skills.get("same").unwrap().description, "first");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("b-dir") && warnings[0].contains("already defined"), "{warnings:?}");
}

const PROJECT_ID: &str = "p1";

/// The library with the project registered, as a launch leaves it.
fn open_library(home: &TeffHome, root: &std::path::Path) -> Library {
    let library = Library::open(home).unwrap();
    let project = ProjectRef { id: PROJECT_ID.into(), name: "proj".into(), root: root.to_path_buf(), is_git: false };
    library.touch(&project).unwrap();
    library
}

fn load_pinned(home: &TeffHome, library: &Library, root: &std::path::Path) -> Skills {
    Skills::load_pinned(home, root, &[], library, PROJECT_ID).0
}

#[test]
fn a_second_load_does_not_hash_an_unchanged_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    let dir = write_skill(&home.skills(), "cached", "cached", "Hash once.", "", "body");
    std::fs::write(dir.join("notes.txt"), "extra file").unwrap();
    let library = open_library(&home, &root);
    let first = load_pinned(&home, &library, &root);
    assert_eq!(folder_hash_runs(&dir), 1);
    for _ in 0..2 {
        let again = load_pinned(&home, &library, &root);
        assert_eq!(again.get("cached").unwrap().hash, first.get("cached").unwrap().hash);
    }
    assert_eq!(folder_hash_runs(&dir), 1, "an unchanged folder was hashed again");
}

#[test]
fn a_later_launch_reads_the_stored_record_and_a_changed_file_is_hashed_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    let dir = write_skill(&home.skills(), "cached", "cached", "Hash once.", "", "body");
    let extra = dir.join("notes.txt");
    std::fs::write(&extra, "aaaa").unwrap();
    let hash = load_pinned(&home, &open_library(&home, &root), &root).get("cached").unwrap().hash.clone();
    let runs = folder_hash_runs(&dir);
    // A new launch opens the library again and finds the record the first one stored.
    let library = open_library(&home, &root);
    assert_eq!(load_pinned(&home, &library, &root).get("cached").unwrap().hash, hash);
    assert_eq!(folder_hash_runs(&dir), runs);
    // Same size, new content, new modification time: the hash runs and differs.
    std::fs::write(&extra, "bbbb").unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options().write(true).open(&extra).unwrap().set_modified(later).unwrap();
    let changed = load_pinned(&home, &library, &root).get("cached").unwrap().hash.clone();
    assert_eq!(folder_hash_runs(&dir), runs + 1);
    assert_ne!(changed, hash);
    // A size change alone is caught too.
    std::fs::write(&extra, "longer content").unwrap();
    let grown = load_pinned(&home, &library, &root).get("cached").unwrap().hash.clone();
    assert_eq!(folder_hash_runs(&dir), runs + 2);
    assert_ne!(grown, changed);
}

#[test]
fn the_cached_hash_equals_the_computed_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    let dir = write_skill(&home.skills(), "same-hash", "same-hash", "Compare.", "", "body");
    std::fs::create_dir_all(dir.join("refs")).unwrap();
    std::fs::write(dir.join("refs/a.md"), "reference").unwrap();
    let (computed, _) = Skills::load(&home, &root, &[]);
    let library = open_library(&home, &root);
    load_pinned(&home, &library, &root);
    let cached = load_pinned(&home, &library, &root);
    assert_eq!(cached.get("same-hash").unwrap().hash, computed.get("same-hash").unwrap().hash);
}

#[test]
fn a_trusted_project_skill_rewritten_with_the_same_size_and_time_asks_for_trust_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    let dir = write_skill(&root.join(".teff").join("skills"), "pinned", "pinned", "Trust me.", "", "body");
    let extra = dir.join("run.sh");
    std::fs::write(&extra, "aaaa").unwrap();
    let library = open_library(&home, &root);
    let project = ProjectRef { id: PROJECT_ID.into(), name: "proj".into(), root: root.clone(), is_git: false };
    let first = load_pinned(&home, &library, &root);
    assert_eq!(first.awaiting().count(), 1);
    teff_core::skills::trust_skill(&library, &project, first.awaiting().next().unwrap()).unwrap();
    let trusted = load_pinned(&home, &library, &root);
    assert!(trusted.get("pinned").is_some(), "the pinned skill did not load");
    let stamp = std::fs::metadata(&extra).unwrap().modified().unwrap();
    std::fs::write(&extra, "bbbb").unwrap();
    std::fs::File::options().write(true).open(&extra).unwrap().set_modified(stamp).unwrap();
    let after = load_pinned(&home, &library, &root);
    assert!(after.get("pinned").is_none(), "a rewritten skill with the same size and time loaded without trust");
    assert_eq!(after.awaiting().count(), 1);
}
