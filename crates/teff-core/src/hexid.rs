//! Lower-case hex encoding and the short form of ids shown to the user.

/// Characters of an id kept by [`short`].
pub const SHORT_LEN: usize = 8;

/// Lower-case hex of `bytes`, two characters per byte.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

/// The first [`SHORT_LEN`] characters of `id`, or the whole id when it is shorter.
// [SOT:id:short] The first SHORT_LEN characters of an id, never splitting one.
pub fn short(id: &str) -> &str {
    match id.char_indices().nth(SHORT_LEN) {
        Some((i, _)) => &id[..i],
        None => id,
    }
}
