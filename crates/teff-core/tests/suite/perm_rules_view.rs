//! `/permissions` opens with a `rules` section: the mode and each pattern with the layer that set it.

use crate::commands_common;

use commands_common::*;
use teff_core::config;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};

const CHANGE: &str = "change with: teff config permissions.<key> <value>";

async fn rules_of(env: &Env) -> Vec<String> {
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;
    let groups = grouped(&command(&mut front, "permissions", "list").await);
    finish(front, handle).await;
    assert_eq!(groups[0].0, "rules", "the rules section comes first: {groups:?}");
    assert_eq!(groups[1].0, "learned approvals");
    groups[0].1.clone()
}

#[tokio::test]
async fn defaults_show_as_default_and_the_section_ends_with_the_pointer() {
    let env = Env::new();
    let lines = rules_of(&env).await;
    assert_eq!(lines[0], "mode   manual  (default)");
    assert!(lines.contains(&"deny   shell(rm -rf *)  (default)".to_string()), "{lines:?}");
    assert!(lines.contains(&"ask    shell(*)  (default)".to_string()), "{lines:?}");
    assert!(lines.contains(&"allow  read(*)  (default)".to_string()), "{lines:?}");
    assert_eq!(lines.last().unwrap(), CHANGE);
}

#[tokio::test]
async fn a_project_pattern_is_attributed_to_the_project_and_a_user_one_to_the_user() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[permissions]\nallow = [\"shell(make test)\"]\n").unwrap();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(
        env.root.join(".teff/config.toml"),
        "[permissions]\nmode = \"auto\"\nask = [\"shell(npm publish*)\"]\n",
    )
    .unwrap();
    let hash = config::trust_hash(&env.root).expect("the project has a trusted surface");
    config::approve(&env.library(), &env.project(), &hash).unwrap();

    let lines = rules_of(&env).await;
    assert_eq!(lines[0], "mode   auto  (project)");
    assert!(lines.contains(&"ask    shell(npm publish*)  (project)".to_string()), "{lines:?}");
    assert!(lines.contains(&"allow  shell(make test)  (user)".to_string()), "{lines:?}");
    assert!(lines.contains(&"deny   shell(rm -rf *)  (default)".to_string()), "{lines:?}");
    assert_eq!(lines.last().unwrap(), CHANGE);
}
