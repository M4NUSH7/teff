//! One hex encoder and one short form of an id in `teff-core`.

use teff_core::hexid::{hex, short};

#[test]
fn hex_of_bytes_is_lowercase_pairs() {
    assert_eq!(hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
}

#[test]
fn hex_of_empty_is_empty() {
    assert_eq!(hex(&[]), "");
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

