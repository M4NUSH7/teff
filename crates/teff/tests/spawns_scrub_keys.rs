use std::ffi::OsStr;
use std::path::Path;

#[test]
fn every_spawn_of_the_binary_scrubs_keys() {
    let spawn = "Command::new(env!(\"CARGO_BIN_EXE_teff\"))";
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .expect("read the tests folder")
        .map(|entry| entry.expect("read a tests entry").path())
        .filter(|path| path.extension() == Some(OsStr::new("rs")))
        .filter(|path| path.file_name() != Some(OsStr::new("spawns_scrub_keys.rs")))
        .collect();
    paths.sort();

    let mut unguarded = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).expect("read a test file");
        let spawns = text.matches(spawn).count();
        let guards = text.matches("scrub_keys(&mut").count() + text.matches(".env_clear()").count();
        if spawns > guards {
            let name = path.file_name().expect("a file name").to_string_lossy();
            unguarded.push(format!("{name}: {spawns} spawn(s), {guards} guard(s)"));
        }
    }
    assert!(unguarded.is_empty(), "spawns without a key scrub:\n{}", unguarded.join("\n"));
}
