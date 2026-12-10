//! One SHA-256 hex function in `teff-core`, and no `DefaultHasher` in its sources.

use std::fs;
use std::path::{Path, PathBuf};

use teff_core::sha::sha256_hex;

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn src_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
    out.sort();
    out
}

#[test]
fn sha256_hex_of_abc_is_the_known_digest() {
    assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

#[test]
fn sha256_hex_of_empty_input_is_the_known_digest() {
    assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
}

#[test]
fn sha256_hex_is_64_lowercase_hex_for_any_input() {
    let long = vec![0xffu8; 1000];
    for input in [&b"teff"[..], &[0u8, 1, 2, 255][..], &long[..]] {
        let digest = sha256_hex(input);
        assert_eq!(digest.len(), 64);
        assert!(digest.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')), "{digest}");
    }
}

#[test]
fn default_hasher_is_not_used_in_teff_core_src() {
    let hits: Vec<String> = src_files()
        .into_iter()
        .filter(|p| fs::read_to_string(p).expect("read").contains("DefaultHasher"))
        .map(|p| p.display().to_string())
        .collect();
    assert!(hits.is_empty(), "DefaultHasher is still used in: {hits:?}");
}

#[test]
fn exactly_one_sha256_hex_function_is_defined() {
    let defs: Vec<String> = src_files()
        .into_iter()
        .flat_map(|p| {
            let n = fs::read_to_string(&p).expect("read").matches("fn sha256_hex(").count();
            vec![p.display().to_string(); n]
        })
        .collect();
    assert_eq!(defs.len(), 1, "definitions found: {defs:?}");
    assert!(defs[0].replace('\\', "/").ends_with("src/sha.rs"), "the definition is in {}", defs[0]);
}
