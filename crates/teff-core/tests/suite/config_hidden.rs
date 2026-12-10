//! Hidden keys: left out of `/config` and bare `teff config`, still reachable by name and in the schema.

use crate::config_common;

use config_common::Env;
use teff_core::config::schema::Registry;
use teff_core::config::{Target, set, show, visible_leaves};

const HIDDEN: [&str; 6] = [
    "providers.x.base_url",
    "providers.x.format",
    "permissions.mode",
    "permissions.deny",
    "permissions.ask",
    "permissions.allow",
];

fn env_with_provider() -> Env {
    let env = Env::new();
    env.write_home(
        "config.toml",
        "[providers.x]\nbase_url = \"https://x.example/v1\"\nformat = \"messages\"\nkey_env = \"X_API_KEY\"\n",
    );
    env
}

#[test]
fn visible_leaves_omit_the_six_keys_and_keep_a_sibling() {
    let env = env_with_provider();
    let (settings, sources) = env.load();
    let keys: Vec<String> = visible_leaves(&settings, &sources).into_iter().map(|l| l.key).collect();
    for hidden in HIDDEN {
        assert!(!keys.iter().any(|k| k == hidden), "{hidden} is shown");
    }
    assert!(keys.iter().any(|k| k == "providers.x.key_env"), "a sibling stays: {keys:?}");
    assert!(keys.iter().any(|k| k == "general.output_style"));
    let all = teff_core::config::leaves(&settings, &sources);
    assert!(HIDDEN.iter().all(|h| all.iter().any(|l| l.key == *h)), "leaves() still has every key");
}

#[test]
fn bare_config_omits_them_and_a_named_key_still_prints() {
    let env = env_with_provider();
    let (settings, sources) = env.load();
    let bare = show(&settings, &sources, None).unwrap();
    for hidden in HIDDEN {
        assert!(!bare.iter().any(|l| l.starts_with(&format!("{hidden} "))), "{hidden} is printed");
    }
    assert!(bare.iter().any(|l| l.starts_with("providers.x.key_env = ")));
    let named = show(&settings, &sources, Some("permissions.mode")).unwrap();
    assert_eq!(named.len(), 1);
    assert!(named[0].starts_with("permissions.mode = \"manual\""), "{named:?}");
    assert!(show(&settings, &sources, Some("providers.x.base_url")).unwrap()[0].contains("https://x.example/v1"));
    let table = show(&settings, &sources, Some("permissions")).unwrap();
    for key in ["mode", "deny", "ask", "allow"] {
        assert!(table.iter().any(|l| l.starts_with(&format!("permissions.{key} = "))), "{key}: {table:?}");
    }
}

#[test]
fn the_schema_keeps_every_row_and_marks_them_hidden() {
    let registry = Registry::shared();
    for pattern in ["providers.*.base_url", "providers.*.format", "permissions.mode", "permissions.deny", "permissions.ask", "permissions.allow"] {
        let row = registry.all().iter().find(|k| k.path == pattern).unwrap_or_else(|| panic!("no row {pattern}"));
        assert!(row.hidden, "{pattern}");
    }
    assert!(!registry.get("providers.x.key_env").unwrap().hidden);
    let schema = registry.render(false);
    for hidden in ["providers.*.base_url", "providers.*.format", "permissions.mode", "permissions.allow"] {
        assert!(schema.contains(hidden), "the schema lists {hidden}");
    }
}

#[test]
fn a_hidden_key_can_still_be_written() {
    let env = Env::new();
    set(&env.home, &env.project, "permissions.mode", "auto", Target::Global).unwrap();
    let (settings, sources) = env.load();
    let named = show(&settings, &sources, Some("permissions.mode")).unwrap();
    assert!(named[0].starts_with("permissions.mode = \"auto\""), "{named:?}");
}
