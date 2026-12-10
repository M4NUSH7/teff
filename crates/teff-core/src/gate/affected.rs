// [SOT:gate:affected] W16 seam S2: affected packages for a file list; 19/09 fills it
// [SOT:gate:tests] the test command after a plan's last task, scoped to the affected packages
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The packages a file list touches, with the ones that depend on them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Affected {
    pub packages: Vec<String>,
    /// A change no package scope covers (lockfile, workspace manifest, toolchain): run everything.
    pub whole: bool,
}

struct Package {
    dir: String,
    deps: BTreeSet<String>,
}

fn rel(path: &str, root: &Path) -> String {
    let norm = path.replace('\\', "/");
    let root = root.to_string_lossy().replace('\\', "/");
    let stripped = norm.strip_prefix(root.trim_end_matches('/')).map(|s| s.trim_start_matches('/'));
    stripped.unwrap_or(&norm).trim_start_matches("./").to_string()
}

fn dep_names(manifest: &toml::Table) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut tables = Vec::new();
    for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
        tables.extend(manifest.get(key).and_then(|v| v.as_table()));
    }
    if let Some(targets) = manifest.get("target").and_then(|v| v.as_table()) {
        for cfg in targets.values().filter_map(|v| v.as_table()) {
            for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                tables.extend(cfg.get(key).and_then(|v| v.as_table()));
            }
        }
    }
    for table in tables {
        for (name, spec) in table {
            let renamed = spec.get("package").and_then(|p| p.as_str());
            names.insert(renamed.unwrap_or(name).to_string());
        }
    }
    names
}

fn globs(manifest: &toml::Table, key: &str) -> GlobSet {
    let mut set = GlobSetBuilder::new();
    let list = manifest.get("workspace").and_then(|w| w.get(key)).and_then(|v| v.as_array());
    for pattern in list.into_iter().flatten().filter_map(|v| v.as_str()) {
        let pattern = pattern.replace('\\', "/");
        let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
        if let Ok(glob) = GlobBuilder::new(pattern).literal_separator(true).build() {
            set.add(glob);
        }
    }
    set.build().unwrap_or_else(|_| GlobSet::empty())
}

/// Every workspace member under `root` by name, found from the `Cargo.toml` files git does not ignore.
fn packages(root: &Path) -> BTreeMap<String, Package> {
    let mut found = BTreeMap::new();
    // [SOT:gate:tests] only `[workspace] members` (minus `exclude`) and the root package are `-p` targets
    let root_manifest = std::fs::read_to_string(root.join("Cargo.toml")).ok().and_then(|t| toml::from_str::<toml::Table>(&t).ok());
    let scope = root_manifest.as_ref().map(|m| (m.contains_key("workspace"), globs(m, "members"), globs(m, "exclude")));
    for entry in WalkBuilder::new(root).max_depth(Some(6)).build().flatten() {
        if entry.file_name() != "Cargo.toml" {
            continue;
        }
        let Some(manifest) = std::fs::read_to_string(entry.path()).ok().and_then(|t| toml::from_str::<toml::Table>(&t).ok()) else {
            continue;
        };
        let Some(name) = manifest.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str()) else { continue };
        let dir = entry.path().parent().map(|d| rel(&d.to_string_lossy(), root)).unwrap_or_default();
        if let Some((is_workspace, members, exclude)) = &scope {
            let member = dir.is_empty() || (*is_workspace && members.is_match(&dir) && !exclude.is_match(&dir));
            if !member {
                continue;
            }
        }
        found.insert(name.to_string(), Package { dir, deps: dep_names(&manifest) });
    }
    found
}

fn whole_file(path: &str) -> bool {
    matches!(path, "Cargo.lock" | "Cargo.toml" | "rust-toolchain" | "rust-toolchain.toml") || path.starts_with(".cargo/")
}

/// The packages that own the changed files, plus every package that depends on one of them.
pub fn affected_packages(root: &Path, changed: &[String]) -> Affected {
    let all = packages(root);
    let mut out = Affected::default();
    let mut hit: BTreeSet<String> = BTreeSet::new();
    for file in changed {
        let file = rel(file, root);
        if whole_file(&file) {
            out.whole = true;
            continue;
        }
        // The deepest package directory that holds the file owns it.
        let owner = all
            .iter()
            .filter(|(_, p)| p.dir.is_empty() || file.starts_with(&format!("{}/", p.dir)))
            .max_by_key(|(_, p)| p.dir.len());
        if let Some((name, _)) = owner {
            hit.insert(name.clone());
        }
    }
    loop {
        let before = hit.len();
        let more: Vec<String> = all.iter().filter(|(n, p)| !hit.contains(*n) && p.deps.iter().any(|d| hit.contains(d))).map(|(n, _)| n.clone()).collect();
        hit.extend(more);
        if hit.len() == before {
            break;
        }
    }
    out.packages = hit.into_iter().collect();
    out
}

/// `command` scoped to the affected packages when it is a `cargo test`; any other command is unchanged.
pub fn scoped_test_command(command: &str, affected: &Affected, scope: bool) -> String {
    let Some(rest) = command.trim().strip_prefix("cargo test") else { return command.to_string() };
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return command.to_string();
    }
    let mut flags = String::new();
    if scope && !affected.whole {
        for package in &affected.packages {
            flags.push_str(&format!(" -p {package}"));
        }
    }
    let has = |flag: &str| rest.split_whitespace().take_while(|w| *w != "--").any(|w| w == flag);
    if !has("--no-fail-fast") {
        flags.push_str(" --no-fail-fast");
    }
    format!("cargo test{flags}{rest}")
}
