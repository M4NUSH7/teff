//! One hex encoder and one short form of an id in `teff-core`.

use std::fs;
use std::path::Path;

use teff_core::hexid::{SHORT_LEN, hex, short};

fn source(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn hex_of_bytes_is_lowercase_pairs() {
    assert_eq!(hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
}

#[test]
fn hex_of_empty_is_empty() {
    assert_eq!(hex(&[]), "");
}

#[test]
fn short_len_is_eight() {
    assert_eq!(SHORT_LEN, 8);
}

#[test]
fn short_keeps_the_first_eight_characters() {
    assert_eq!(short("0123456789abcdef"), "01234567");
}

#[test]
fn short_of_a_shorter_id_is_the_whole_id() {
    assert_eq!(short("abc"), "abc");
    assert_eq!(short(""), "");
    assert_eq!(short("01234567"), "01234567");
}

#[test]
fn short_never_splits_a_character() {
    let nine = "é".repeat(9);
    assert_eq!(short(&nine), "é".repeat(8));
    let wide = "\u{20ac}".repeat(8);
    assert_eq!(short(&wide), wide);
}

#[test]
fn archive_and_trace_state_define_no_hex_function() {
    for file in ["memory/archive/mod.rs", "trace/state.rs"] {
        assert!(!source(file).contains("fn hex("), "{file} still defines hex");
    }
}

#[test]
fn session_ids_are_cut_with_the_helper() {
    for file in ["commands/resume.rs", "git/branches.rs", "trace/render.rs"] {
        let text = source(file);
        assert!(!text.contains(".chars().take(8)"), "{file} still cuts an id by hand");
        assert!(text.contains("hexid::short("), "{file} does not call hexid::short");
    }
}
