//! 49-01f: the old `[local]` table, its old judge value and `[agents.name]` tables are refused with the replacement and rewritten by `renamed::rewrite`.

#[path = "suite/config_common/mod.rs"]
mod config_common;

use config_common::Env;
use teff_core::agents::{self, ReturnShape};

#[test]
fn agent_files_still_resolve() {
    let env = Env::new();
    env.write_home("agents/worker.fresh.toml", "description = \"from the file\"\nslash = true\nreturns = \"text\"\n");
    let (settings, _) = env.load();
    let fresh = agents::resolve("fresh", &settings).unwrap();
    assert_eq!(fresh.description, "from the file");
    assert!(fresh.slash, "the file-only keys reach resolve");
    assert_eq!(fresh.returns, ReturnShape::Text);
}

